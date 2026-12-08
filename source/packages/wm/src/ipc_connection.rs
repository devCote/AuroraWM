use std::{
  future::pending,
  iter,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  },
  time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use tokio::{
  io::{AsyncRead, AsyncWrite},
  net::windows::named_pipe::NamedPipeServer,
  sync::{
    broadcast, mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore,
  },
  task::JoinSet,
};
use uuid::Uuid;
use wm_common::{
  AppCommand, ClientResponseData, ClientResponseMessage, ContainerDto,
  EventSubscribeData, InvokeCommand, QueryCommand, SubscribableEvent,
  WatchEvent, WmEvent,
};
use wm_ipc_client::{
  native::{Access, Endpoint, Listener, SLOTS},
  protocol::{
    encode, read_frame, write_frame, REQUEST_LIMIT, RESPONSE_LIMIT,
  },
};

use super::{Event, Events, Reply, Request};

pub(crate) struct Bound {
  endpoint: Arc<Endpoint>,
  listeners: Vec<(Listener, NamedPipeServer)>,
}
impl Bound {
  pub(super) fn installed() -> Result<Self> {
    Self::new(Endpoint::installed()?)
  }
  fn new(endpoint: Endpoint) -> Result<Self> {
    let endpoint = Arc::new(endpoint);
    Ok(Self {
      listeners: Listener::bind(endpoint.clone())?,
      endpoint,
    })
  }
}

fn allowed(access: Access, command: &AppCommand) -> bool {
  use InvokeCommand as I;
  match command {
    AppCommand::Query { command } => {
      matches!(access, Access::Read | Access::Control)
        || (access == Access::Public
          && matches!(
            command,
            QueryCommand::AppMetadata | QueryCommand::Paused
          ))
    }
    AppCommand::Sub { events } => {
      !events.is_empty()
        && (matches!(access, Access::Control | Access::Read)
          || (access == Access::Public
            && events
              .iter()
              .all(|e| *e == SubscribableEvent::PauseChanged)))
    }
    AppCommand::Unsub { .. } => true, // connection-local ID also checked
    AppCommand::Command { command, .. } => {
      access == Access::Control
        && matches!(
          command,
          I::Focus(_)
            | I::Move(_)
            | I::MoveWorkspace { .. }
            | I::Position(_)
            | I::Size(_)
            | I::Resize(_)
            | I::SetFloating { .. }
            | I::SetFullscreen { .. }
            | I::SetMinimized
            | I::SetTiling
            | I::SetTilingDirection { .. }
            | I::ToggleFloating { .. }
            | I::ToggleFullscreen { .. }
            | I::ToggleMinimized
            | I::ToggleTiling
            | I::ToggleTilingDirection
            | I::WmCycleFocus { .. }
            | I::AdjustBorders(_)
            | I::SetTitleBarVisibility { .. }
            | I::SetTransparency(_)
        )
    }
    AppCommand::Start { .. } => false,
  }
}

struct Subscription {
  id: Uuid,
  filter: Vec<SubscribableEvent>,
  rx: Events,
  included_in_snapshot: usize,
  _permit: Option<OwnedSemaphorePermit>,
}
impl Subscription {
  async fn next(&mut self) -> Result<Arc<Event>> {
    loop {
      let event = self.rx.recv().await.context("Subscriber lost sync")?;
      if self.included_in_snapshot == 0 {
        return Ok(event);
      }
      self.included_in_snapshot -= 1;
    }
  }
  fn wants(&self, kind: &SubscribableEvent) -> bool {
    self.filter.contains(kind)
      || self.filter.contains(&SubscribableEvent::All)
  }
}

struct Connection {
  access: Access,
  sub: Option<Subscription>,
  work: mpsc::Sender<Request>,
  events: broadcast::Sender<Arc<Event>>,
  subscription_budget: Arc<Semaphore>,
}
impl Connection {
  async fn wm(&self, command: Option<AppCommand>) -> Result<Reply> {
    let (reply, rx) = oneshot::channel();
    self
      .work
      .try_send(Request { command, reply })
      .map_err(|_| anyhow::anyhow!("WM busy or stopping"))?;
    rx.await.context("WM stopped")?
  }
  async fn handle(
    &mut self,
    argv: &[String],
  ) -> Result<ClientResponseData> {
    ensure!(
      !argv.is_empty()
        && argv.len() <= 64
        && argv.iter().all(|s| s.len() <= 4096),
      "Invalid command arguments"
    );
    if argv.len() == 1 && argv[0] == "watch" {
      ensure!(
        self.access == Access::Watcher && self.sub.is_none(),
        "Permission denied"
      );
      let reply = self.wm(None).await?;
      let ClientResponseData::WatchSnapshot(ref snapshot) = reply.data
      else {
        bail!("Invalid snapshot")
      };
      let (rx, included_in_snapshot) =
        reply.events.context("No event cursor")?;
      self.sub = Some(Subscription {
        id: snapshot.subscription_id,
        filter: vec![
          SubscribableEvent::WindowManaged,
          SubscribableEvent::WindowUnmanaged,
          SubscribableEvent::ApplicationExiting,
        ],
        rx,
        included_in_snapshot,
        _permit: None, // Watcher has a dedicated slot.
      });
      return Ok(reply.data);
    }
    let cmd = AppCommand::try_parse_from(
      iter::once("").chain(argv.iter().map(String::as_str)),
    )
    .map_err(|_| anyhow::anyhow!("Unknown or invalid IPC command"))?;
    ensure!(allowed(self.access, &cmd), "Permission denied");
    match cmd {
      AppCommand::Sub { events } => {
        ensure!(self.sub.is_none(), "Already subscribed");
        let permit = self.subscription_budget.clone().try_acquire_owned()
          .context("Subscription capacity reached; leave one request slot available")?;
        let id = Uuid::new_v4();
        self.sub = Some(Subscription {
          id,
          filter: events,
          rx: self.events.subscribe(),
          included_in_snapshot: 0,
          _permit: Some(permit),
        });
        Ok(ClientResponseData::EventSubscribe(EventSubscribeData {
          subscription_id: id,
        }))
      }
      AppCommand::Unsub { subscription_id } => {
        ensure!(
          self.sub.as_ref().is_some_and(|s| s.id == subscription_id),
          "Unknown subscription for this connection"
        );
        self.sub = None;
        Ok(ClientResponseData::EventUnsubscribe)
      }
      command => Ok(self.wm(Some(command)).await?.data),
    }
  }

  async fn write_event(
    &self,
    writer: &mut (impl AsyncWrite + Unpin),
    event: &Event,
  ) -> Result<()> {
    if self.access == Access::Watcher {
      let update = match &event.value {
        WmEvent::WindowManaged {
          managed_window: ContainerDto::Window(w),
          recovery,
        } => WatchEvent::WindowManaged {
          window: wm_common::WatchWindow {
            id: w.id,
            handle: w.handle,
            recovery: recovery.clone(),
          },
        },
        WmEvent::WindowUnmanaged {
          unmanaged_handle,
          unmanaged_id,
        } => WatchEvent::WindowUnmanaged {
          handle: *unmanaged_handle,
          id: *unmanaged_id,
        },
        _ => bail!("Unexpected watcher event"),
      };
      write_frame(writer, &encode(0, &update, RESPONSE_LIMIT)?).await
    } else {
      let frame = event
        .wire
        .get_or_init(|| encode(0, &event.value, RESPONSE_LIMIT).ok())
        .as_ref()
        .context("Event exceeds limit")?;
      write_frame(writer, frame).await
    }
  }

  async fn serve(
    &mut self,
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    mut stop: watch::Receiver<bool>,
  ) -> Result<()> {
    let mut last = 0u64;
    loop {
      if *stop.borrow() {
        return Ok(());
      }
      // Unsubscribed idle peers cannot hold a general slot indefinitely.
      // Active subscriptions remain event-driven; their admission budget
      // is a separate concern (R07).
      let subscribed = self.sub.is_some();
      let incoming = async {
        if subscribed {
          read_frame(reader, REQUEST_LIMIT).await
        } else {
          tokio::time::timeout(
            Duration::from_secs(15),
            read_frame(reader, REQUEST_LIMIT),
          )
          .await
          .context("Idle IPC request slot expired")?
        }
      };
      tokio::pin!(incoming);
      let (id, body) = loop {
        let next = async {
          match &mut self.sub {
            Some(s) => s.next().await,
            None => pending().await,
          }
        };
        tokio::select! {
          _=stop.changed()=>{return Ok(())}
          frame=&mut incoming=>break frame?,
          event=next=>{
            let event=event?;
            if self.sub.as_ref().is_some_and(|s|s.wants(&event.kind)){
              self.write_event(writer,&event).await?;
            }
          }
        }
      };
      ensure!(id > last, "Invalid request sequence");
      last = id;
      let argv: Vec<String> = serde_json::from_slice(&body)?;
      let result = tokio::select! {biased; _=stop.changed()=>return Ok(()), result=self.handle(&argv)=>result};
      let mut response = ClientResponseMessage {
        client_message: argv.join(" "),
        error: result.as_ref().err().map(ToString::to_string),
        success: result.is_ok(),
        data: result.ok(),
      };
      let frame = match encode(id, &response, RESPONSE_LIMIT) {
        Ok(frame) => frame,
        Err(_) => {
          response.data = None;
          response.success = false;
          response.error = Some("Response exceeds limit".into());
          encode(id, &response, RESPONSE_LIMIT)?
        }
      };
      write_frame(writer, &frame).await?;
    }
  }
}

// Disconnect pending overlapped writes before handing the pipe to Mio's
// Drop, including on task abortion. Never reuse its buffered reader.
struct Connected(NamedPipeServer);
impl Drop for Connected {
  fn drop(&mut self) {
    let _ = self.0.disconnect();
  }
}

pub(super) async fn run(
  bound: Bound,
  work: mpsc::Sender<Request>,
  events: broadcast::Sender<Arc<Event>>,
  stop: watch::Receiver<bool>,
  graceful: Arc<AtomicBool>,
) -> Result<()> {
  let mut tasks = JoinSet::new();
  let subscription_budget = Arc::new(Semaphore::new(SLOTS - 2));
  for (listener, pipe) in bound.listeners {
    let (work, events, stop, endpoint) = (
      work.clone(),
      events.clone(),
      stop.clone(),
      bound.endpoint.clone(),
    );
    tasks.spawn(serve_slot(
      listener,
      pipe,
      endpoint,
      work,
      events,
      stop,
      subscription_budget.clone(),
      graceful.clone(),
    ));
  }
  drop(work);
  while let Some(result) = tasks.join_next().await {
    if let Err(err) = result.map_err(anyhow::Error::from).and_then(|r| r) {
      tracing::error!("IPC listener stopped: {err:#}");
    }
  }
  Ok(())
}

// Retry only on failure; healthy listeners have no polling or extra
// timers.
async fn renew_slot(
  listener: &mut Listener,
  stop: &mut watch::Receiver<bool>,
) -> Option<NamedPipeServer> {
  let mut delay = Duration::from_millis(25);
  loop {
    if *stop.borrow() {
      return None;
    }
    match listener.next_pipe() {
      Ok(pipe) => return Some(pipe),
      Err(err) => {
        tracing::warn!("IPC slot degraded; retry in {delay:?}: {err:#}")
      }
    }
    tokio::select! {
      _ = stop.changed() => return None,
      _ = tokio::time::sleep(delay) => {}
    }
    delay = (delay * 2).min(Duration::from_secs(2));
  }
}

async fn serve_slot(
  mut listener: Listener,
  mut pipe: NamedPipeServer,
  endpoint: Arc<Endpoint>,
  work: mpsc::Sender<Request>,
  events: broadcast::Sender<Arc<Event>>,
  mut stop: watch::Receiver<bool>,
  subscription_budget: Arc<Semaphore>,
  graceful: Arc<AtomicBool>,
) -> Result<()> {
  loop {
    if *stop.borrow() {
      break;
    }
    let connected = tokio::select! {
      biased;
      _ = stop.changed() => break,
      result = pipe.connect() => result,
    };
    listener.occupied();
    if let Err(err) = connected {
      drop(pipe);
      if !matches!(err.raw_os_error(), Some(109 | 232 | 233)) {
        tracing::warn!("IPC slot connect failed: {err}");
        tokio::select! {
          _ = stop.changed() => break,
          _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
      }
      let Some(next) = renew_slot(&mut listener, &mut stop).await else {
        break;
      };
      pipe = next;
      continue;
    }
    let mut connected = Connected(pipe);
    let admitted = tokio::select! {
      biased;
      _ = stop.changed() => break,
      res = endpoint.admit(&mut connected.0) => res,
    };
    if let Some((access, _peer)) =
      admitted.ok().filter(|(role, _)| listener.permits(*role))
    {
      let (mut reader, mut writer) = tokio::io::split(&mut connected.0);
      let mut session = Connection {
        access,
        sub: None,
        work: work.clone(),
        events: events.clone(),
        subscription_budget: subscription_budget.clone(),
      };
      let res =
        session.serve(&mut reader, &mut writer, stop.clone()).await;
      if *stop.borrow()
        && graceful.load(Ordering::Acquire)
        && res.is_ok()
        && session
          .sub
          .as_ref()
          .is_some_and(|s| s.wants(&SubscribableEvent::ApplicationExiting))
      {
        // Graceful termination is a distinct, acknowledged frame.
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
          write_frame(
            &mut writer,
            &encode(0, &WmEvent::ApplicationExiting, RESPONSE_LIMIT)?,
          )
          .await?;
          let (id, ack) = read_frame(&mut reader, 16).await?;
          ensure!(id == 0 && ack == b"true", "Invalid exit receipt");
          Ok::<_, anyhow::Error>(())
        })
        .await;
      }
    }
    drop(connected);
    if *stop.borrow() {
      break;
    }
    let Some(next) = renew_slot(&mut listener, &mut stop).await else {
      break;
    };
    pipe = next;
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use tokio::io::{duplex, split};
  use wm_ipc_client::protocol::DEADLINE;

  use super::*;
  fn argv(s: &str) -> Vec<String> {
    s.split_ascii_whitespace().map(String::from).collect()
  }
  fn session(access: Access) -> (Connection, mpsc::Receiver<Request>) {
    let (work, rx) = mpsc::channel(1);
    let (events, _) = broadcast::channel(2);
    (
      Connection {
        access,
        work,
        events,
        sub: None,
        subscription_budget: Arc::new(Semaphore::new(SLOTS - 2)),
      },
      rx,
    )
  }
  #[tokio::test]
  async fn f04_subscription_budget_releases_on_disconnect() -> Result<()> {
    let budget = Arc::new(Semaphore::new(SLOTS - 2));
    let mut subscribers = Vec::new();
    for _ in 0..SLOTS - 2 {
      let (mut conn, _) = session(Access::Read);
      conn.subscription_budget = budget.clone();
      conn.handle(&argv("sub -e all")).await?;
      subscribers.push(conn);
    }
    let (mut extra, _) = session(Access::Read);
    extra.subscription_budget = budget.clone();
    assert!(extra.handle(&argv("sub -e all")).await.is_err());
    drop(subscribers.pop());
    assert!(extra.handle(&argv("sub -e all")).await.is_ok());
    Ok(())
  }

  #[test]
  fn a03_read_control_sensitive_matrix() {
    for (input, grants) in [
      ("query paused", [true, false, true, true]),
      ("query windows", [false, false, true, true]),
      ("sub -e all", [false, false, true, true]),
      ("command set-tiling", [false, false, false, true]),
      ("command shell-exec fixture", [false; 4]),
      ("command wm-exit", [false; 4]),
      ("command wm-reload-config", [false; 4]),
      ("command wm-session-restore", [false; 4]),
      ("command close", [false; 4]),
    ] {
      let cmd = AppCommand::try_parse_from(
        iter::once("").chain(input.split_whitespace()),
      )
      .unwrap();
      for (access, expected) in [
        Access::Public,
        Access::Watcher,
        Access::Read,
        Access::Control,
      ]
      .into_iter()
      .zip(grants)
      {
        assert_eq!(allowed(access, &cmd), expected, "{access:?} {input}");
      }
    }
  }
  #[tokio::test]
  async fn a03_watcher_bootstrap_and_subscription_ownership() -> Result<()>
  {
    let (mut c, mut owner) = session(Access::Watcher);
    let id = Uuid::new_v4();
    let event_tx = c.events.clone();
    let args = argv("watch");
    let reply = async {
      let r = owner.recv().await.unwrap();
      assert!(r.command.is_none());
      let _ = r.reply.send(Ok(Reply {
        data: ClientResponseData::WatchSnapshot(
          wm_common::WatchSnapshot {
            windows: vec![wm_common::WatchWindow {
              id,
              handle: 42,
              recovery: None,
            }],
            subscription_id: id,
          },
        ),
        events: Some((event_tx.subscribe(), 0)),
      }));
    };
    let (result, ()) = tokio::time::timeout(DEADLINE, async {
      tokio::join!(c.handle(&args), reply)
    })
    .await?;
    assert!(matches!(result?, ClientResponseData::WatchSnapshot(_)));
    assert!(c
      .handle(&argv(&format!("unsub --id {}", Uuid::new_v4())))
      .await
      .is_err());
    assert!(c.handle(&argv(&format!("unsub --id {id}"))).await.is_ok());
    let (mut ordinary, _) = session(Access::Control);
    assert!(ordinary.handle(&args).await.is_err());
    Ok(())
  }
  #[tokio::test]
  async fn a03_watcher_skips_updates_already_in_snapshot() -> Result<()> {
    let (tx, rx) = broadcast::channel(4);
    let mut sub = Subscription {
      id: Uuid::new_v4(),
      filter: vec![SubscribableEvent::WindowUnmanaged],
      rx,
      included_in_snapshot: 2,
      _permit: None,
    };
    for handle in [10, 11, 12] {
      let _ = tx.send(Arc::new(Event {
        kind: SubscribableEvent::WindowUnmanaged,
        value: WmEvent::WindowUnmanaged {
          unmanaged_id: Uuid::new_v4(),
          unmanaged_handle: handle,
        },
        wire: std::sync::OnceLock::new(),
      }));
    }
    let next = tokio::time::timeout(DEADLINE, sub.next()).await??;
    assert!(matches!(
      next.value,
      WmEvent::WindowUnmanaged {
        unmanaged_handle: 12,
        ..
      }
    ));
    Ok(())
  }
  #[tokio::test]
  async fn a03_watcher_event_exposes_only_handle_and_id() -> Result<()> {
    let (c, _) = session(Access::Watcher);
    let unmanaged_id = Uuid::new_v4();
    let event = Event {
      kind: SubscribableEvent::WindowUnmanaged,
      value: WmEvent::WindowUnmanaged {
        unmanaged_id,
        unmanaged_handle: 42,
      },
      wire: Default::default(),
    };
    let mut bytes = Vec::new();
    c.write_event(&mut bytes, &event).await?;
    let (id, body) =
      read_frame(&mut bytes.as_slice(), RESPONSE_LIMIT).await?;
    assert_eq!(id, 0);
    assert_eq!(
      serde_json::from_slice::<serde_json::Value>(&body)?,
      serde_json::json!({"eventType":"window_unmanaged","handle":42,"id":unmanaged_id})
    );
    assert!(event.wire.get().is_none());
    Ok(())
  }

  #[tokio::test]
  async fn a03_busy_owner_and_pending_shutdown() -> Result<()> {
    let (c, mut rx) = session(Access::Read);
    let (filler, _) = oneshot::channel();
    c.work
      .try_send(Request {
        command: None,
        reply: filler,
      })
      .unwrap();
    assert!(c.wm(None).await.is_err());
    drop(rx.recv().await);
    let shutdown = async {
      let claimed = rx.recv().await.unwrap();
      drop(claimed);
    };
    let (result, ()) = tokio::time::timeout(DEADLINE, async {
      tokio::join!(c.wm(None), shutdown)
    })
    .await?;
    assert!(result.is_err());
    Ok(())
  }
  #[tokio::test]
  async fn a03_lag_is_disconnect_and_does_not_block_producer() -> Result<()>
  {
    let (mut c, _) = session(Access::Public);
    c.handle(&argv("sub -e pause_changed")).await?;
    for n in 0..8 {
      let _ = c.events.send(Arc::new(Event {
        kind: SubscribableEvent::PauseChanged,
        value: WmEvent::PauseChanged {
          is_paused: n % 2 == 0,
        },
        wire: Default::default(),
      }));
    }
    let (_client, server) = duplex(32);
    let (mut r, mut w) = split(server);
    let (_stop, stop_rx) = watch::channel(false);
    assert!(tokio::time::timeout(
      DEADLINE,
      c.serve(&mut r, &mut w, stop_rx)
    )
    .await?
    .is_err());
    Ok(())
  }
  #[tokio::test]
  async fn a03_frames_errors_and_request_correlation() -> Result<()> {
    tokio::time::timeout(DEADLINE, async {
      let (mut c, _) = session(Access::Public);
      let (mut client, server) = duplex(1024);
      let (mut r, mut w) = split(server);
      let (_stop, rx) = watch::channel(false);
      let drive = async {
        for (id, input) in [(1, "command wm-exit"), (2, "unknown")] {
          write_frame(
            &mut client,
            &encode(id, &argv(input), REQUEST_LIMIT)?,
          )
          .await?;
          let (reply, body) =
            read_frame(&mut client, RESPONSE_LIMIT).await?;
          assert_eq!(reply, id);
          assert!(
            !serde_json::from_slice::<ClientResponseMessage>(&body)?
              .success
          );
        }
        write_frame(
          &mut client,
          &encode(2, &argv("query paused"), REQUEST_LIMIT)?,
        )
        .await?;
        Ok::<_, anyhow::Error>(())
      };
      let (service, driver) =
        tokio::join!(c.serve(&mut r, &mut w, rx), drive);
      driver?;
      assert!(service.is_err());
      Ok(())
    })
    .await?
  }
  #[tokio::test]
  async fn a03_invalid_json_and_peer_eof() -> Result<()> {
    for malformed in [true, false] {
      let (mut c, _) = session(Access::Public);
      let (mut client, server) = duplex(128);
      let (mut r, mut w) = split(server);
      let (_stop, rx) = watch::channel(false);
      if malformed {
        let mut frame = encode(1, &true, 8)?;
        frame[12] = 0xff;
        write_frame(&mut client, &frame).await?;
      }
      drop(client);
      assert!(tokio::time::timeout(DEADLINE, c.serve(&mut r, &mut w, rx))
        .await?
        .is_err());
    }
    Ok(())
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  #[ignore = "requires an ordinary interactive token and a private Windows named pipe"]
  async fn a03_interactive_server_cli_events_and_stop() -> Result<()> {
    use wm_ipc_client::IpcClient;

    use super::super::IpcServer;
    tokio::time::timeout(Duration::from_secs(15), async {
      let ep = Endpoint::isolated()?;
      let mut wm = IpcServer::start(Bound::new(ep.clone())?);
      let mut cli = IpcClient::connect_to(&ep).await?;
      let args = argv("query paused");
      let answer = async {
        let r = wm.message_rx.recv().await.context("Missing request")?;
        ensure!(
          matches!(
            r.command,
            Some(AppCommand::Query {
              command: QueryCommand::Paused
            })
          ),
          "wrong request"
        );
        let _ = r.reply.send(Ok(Reply {
          data: ClientResponseData::Paused(false),
          events: None,
        }));
        Ok::<_, anyhow::Error>(())
      };
      let (resp, ()) = tokio::try_join!(cli.request(&args), answer)?;
      ensure!(
        matches!(resp.data, Some(ClientResponseData::Paused(false))),
        "wire response"
      );
      ensure!(
        !cli.request(&argv("command wm-exit")).await?.success,
        "sensitive command"
      );
      ensure!(
        cli.request(&argv("subscribe -e all")).await?.success,
        "subscribe"
      );
      wm.process_event(WmEvent::PauseChanged { is_paused: true })?;
      ensure!(
        matches!(
          cli.next_event().await?.data,
          Some(WmEvent::PauseChanged { is_paused: true })
        ),
        "event"
      );
      let mut pending = IpcClient::connect_to(&ep).await?;
      let query = argv("query paused");
      let owner = async {
        let in_flight = wm
          .message_rx
          .recv()
          .await
          .context("missing pending request")?;
        wm.shutdown().await?;
        drop(in_flight);
        Ok::<_, anyhow::Error>(())
      };
      let (stopped, reply, exit) =
        tokio::join!(owner, pending.request(&query), cli.next_event());
      stopped?;
      ensure!(reply.is_err(), "outstanding call unexpectedly succeeded");
      ensure!(
        matches!(exit?.data, Some(WmEvent::ApplicationExiting)),
        "graceful exit"
      );
      ensure!(
        IpcClient::connect_to(&ep).await.is_err(),
        "post-shutdown connection"
      );
      Ok(())
    })
    .await?
  }
}
