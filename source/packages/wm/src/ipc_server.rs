#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{bail, Context};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use wm_common::{
  AppCommand, AppMetadataData, BindingModesData, ClientResponseData,
  CommandData, FocusedData, MonitorsData, QueryCommand, SubscribableEvent,
  TilingDirectionData, WatchSnapshot, WindowsData, WmEvent,
  WorkspacesData,
};

use crate::{
  traits::{CommonGetters, TilingDirectionGetters, WindowGetters},
  user_config::UserConfig,
  wm::WindowManager,
};

#[cfg(windows)]
#[path = "ipc_connection.rs"]
mod connection;

pub struct Event {
  kind: SubscribableEvent,
  value: WmEvent,
  wire: OnceLock<Option<Vec<u8>>>,
}
type Events = broadcast::Receiver<Arc<Event>>;
struct Reply {
  data: ClientResponseData,
  events: Option<(Events, usize)>,
}
pub struct Request {
  // None is the authenticated Watcher snapshot transaction.
  command: Option<AppCommand>,
  reply: oneshot::Sender<anyhow::Result<Reply>>,
}

pub struct IpcServer {
  pub message_rx: mpsc::Receiver<Request>,
  event_tx: broadcast::Sender<Arc<Event>>,
  stop: watch::Sender<bool>,
  #[cfg(windows)]
  graceful: Arc<AtomicBool>,
  supervisor: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
}

impl IpcServer {
  #[cfg(windows)]
  pub fn start(bound: connection::Bound) -> Self {
    let (tx, message_rx) = mpsc::channel(16);
    let (event_tx, _) = broadcast::channel(16);
    let (stop, stop_rx) = watch::channel(false);
    let graceful = Arc::new(AtomicBool::new(false));
    let supervisor = tokio::spawn(connection::run(
      bound,
      tx,
      event_tx.clone(),
      stop_rx,
      graceful.clone(),
    ));
    Self {
      message_rx,
      event_tx,
      stop,
      graceful,
      supervisor: Some(supervisor),
    }
  }

  #[cfg(not(windows))]
  pub fn start() -> Self {
    let (tx, message_rx) = mpsc::channel(1);
    let (event_tx, _) = broadcast::channel(1);
    let (stop, mut rx) = watch::channel(false);
    let supervisor = tokio::spawn(async move {
      let _ = rx.changed().await;
      drop(tx);
      Ok(())
    });
    Self {
      message_rx,
      event_tx,
      stop,
      supervisor: Some(supervisor),
    }
  }

  #[cfg(windows)]
  pub fn reserve() -> anyhow::Result<connection::Bound> {
    connection::Bound::installed()
  }

  pub fn process_message(
    &self,
    request: Request,
    wm: &mut WindowManager,
    config: &mut UserConfig,
  ) {
    if request.reply.is_closed() {
      return;
    }
    let result = match request.command {
      Some(cmd) => Self::execute(cmd, wm, config)
        .map(|data| Reply { data, events: None }),
      None => {
        // This owner is the only consumer of event_rx. Its queued events
        // already describe mutations included in the snapshot below.
        let events = (self.event_tx.subscribe(), wm.event_rx.len());
        let windows = wm
          .state
          .windows()
          .into_iter()
          .map(|w| wm_common::WatchWindow {
            id: w.id(),
            handle: w.native().id().0 as isize,
            #[cfg(windows)]
            recovery: w.native_properties().recovery,
            #[cfg(not(windows))]
            recovery: None,
          })
          .collect();
        Ok(Reply {
          data: ClientResponseData::WatchSnapshot(WatchSnapshot {
            windows,
            subscription_id: uuid::Uuid::new_v4(),
          }),
          events: Some(events),
        })
      }
    };
    let _ = request.reply.send(result);
  }
  fn execute(
    app_command: AppCommand,
    wm: &mut WindowManager,
    config: &mut UserConfig,
  ) -> anyhow::Result<ClientResponseData> {
    Ok(match app_command {
      AppCommand::Query { command } => match command {
        QueryCommand::Windows => {
          ClientResponseData::Windows(WindowsData {
            windows: wm
              .state
              .windows()
              .into_iter()
              .map(|window| window.to_dto())
              .try_collect()?,
          })
        }
        QueryCommand::Workspaces => {
          ClientResponseData::Workspaces(WorkspacesData {
            workspaces: wm
              .state
              .workspaces()
              .into_iter()
              .map(|workspace| workspace.to_dto())
              .try_collect()?,
          })
        }
        QueryCommand::Monitors => {
          ClientResponseData::Monitors(MonitorsData {
            monitors: wm
              .state
              .monitors()
              .into_iter()
              .map(|monitor| monitor.to_dto())
              .try_collect()?,
          })
        }
        QueryCommand::BindingModes => {
          ClientResponseData::BindingModes(BindingModesData {
            binding_modes: wm.state.binding_modes.clone(),
          })
        }
        QueryCommand::Focused => {
          let focused_container = wm
            .state
            .focused_container()
            .context("No focused container.")?;

          ClientResponseData::Focused(FocusedData {
            focused: focused_container.to_dto()?,
          })
        }
        QueryCommand::AppMetadata => {
          ClientResponseData::AppMetadata(AppMetadataData {
            version: env!("VERSION_NUMBER").to_string(),
          })
        }
        QueryCommand::TilingDirection => {
          let direction_container = wm
            .state
            .focused_container()
            .and_then(|focused| focused.direction_container())
            .context("No direction container.")?;

          ClientResponseData::TilingDirection(TilingDirectionData {
            direction_container: direction_container.to_dto()?,
            tiling_direction: direction_container.tiling_direction(),
          })
        }
        QueryCommand::Paused => {
          ClientResponseData::Paused(wm.state.is_paused)
        }
      },
      AppCommand::Command {
        subject_container_id,
        command,
      } => {
        let subject_container_id = wm.process_commands(
          &vec![command],
          subject_container_id,
          config,
        )?;

        ClientResponseData::Command(CommandData {
          subject_container_id,
        })
      }
      _ => bail!("Invalid WM operation"),
    })
  }

  pub fn process_event(&self, event: WmEvent) -> anyhow::Result<()> {
    if self.event_tx.receiver_count() == 0
      || matches!(event, WmEvent::ApplicationExiting)
    {
      return Ok(());
    }
    let event_type = match event {
      WmEvent::ApplicationExiting => SubscribableEvent::ApplicationExiting,
      WmEvent::BindingModesChanged { .. } => {
        SubscribableEvent::BindingModesChanged
      }
      WmEvent::FocusChanged { .. } => SubscribableEvent::FocusChanged,
      WmEvent::FocusedContainerMoved { .. } => {
        SubscribableEvent::FocusedContainerMoved
      }
      WmEvent::MonitorAdded { .. } => SubscribableEvent::MonitorAdded,
      WmEvent::MonitorUpdated { .. } => SubscribableEvent::MonitorUpdated,
      WmEvent::MonitorRemoved { .. } => SubscribableEvent::MonitorRemoved,
      WmEvent::TilingDirectionChanged { .. } => {
        SubscribableEvent::TilingDirectionChanged
      }
      WmEvent::UserConfigChanged { .. } => {
        SubscribableEvent::UserConfigChanged
      }
      WmEvent::WindowManaged { .. } => SubscribableEvent::WindowManaged,
      WmEvent::WindowUnmanaged { .. } => {
        SubscribableEvent::WindowUnmanaged
      }
      WmEvent::WorkspaceActivated { .. } => {
        SubscribableEvent::WorkspaceActivated
      }
      WmEvent::WorkspaceDeactivated { .. } => {
        SubscribableEvent::WorkspaceDeactivated
      }
      WmEvent::WorkspaceUpdated { .. } => {
        SubscribableEvent::WorkspaceUpdated
      }
      WmEvent::PauseChanged { .. } => SubscribableEvent::PauseChanged,
    };

    let _ = self.event_tx.send(Arc::new(Event {
      kind: event_type,
      value: event,
      wire: OnceLock::new(),
    }));
    Ok(())
  }

  pub async fn abort_without_receipt(&mut self) {
    #[cfg(windows)]
    self.graceful.store(false, Ordering::Release);
    self.message_rx.close();
    self.stop.send_replace(true);
    if let Some(task) = self.supervisor.take() {
      task.abort();
      let _ = task.await;
    }
  }

  pub async fn shutdown(&mut self) -> anyhow::Result<()> {
    self.message_rx.close();
    while self.message_rx.try_recv().is_ok() {}
    #[cfg(windows)]
    self.graceful.store(true, Ordering::Release);
    self.stop.send_replace(true);
    if let Some(mut supervisor) = self.supervisor.take() {
      match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        &mut supervisor,
      )
      .await
      {
        Ok(result) => result??,
        Err(_) => {
          supervisor.abort();
          let _ = supervisor.await;
          bail!("IPC shutdown drain expired");
        }
      }
    }
    Ok(())
  }
}
impl Drop for IpcServer {
  fn drop(&mut self) {
    #[cfg(windows)]
    self.graceful.store(false, Ordering::Release);
    self.stop.send_replace(true);
    if let Some(task) = self.supervisor.take() {
      task.abort();
    }
  }
}
