#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::{collections::HashMap, future::Future, sync::{Arc, Mutex}, time::Duration};

use anyhow::{ensure, Context, Result};
use wm_common::{ClientResponseData, WatchEvent, WatchWindow};
use wm_ipc_client::{IpcClient, PeerProcess};
use wm_platform::{NativeWindow, NativeWindowWindowsExt};

async fn snapshot(
  pid: u32,
  created: u64,
) -> Result<(IpcClient, HashMap<isize, WatchWindow>)> {
  let mut client = IpcClient::connect().await?;
  let peer = client.peer();
  ensure!(
    peer.pid == pid
      && peer.creation_time()? == created
      && !peer.exited()?,
    "Watcher parent mismatch"
  );
  let response = client.request(&["watch".into()]).await?;
  let Some(ClientResponseData::WatchSnapshot(s)) = response.data else {
    anyhow::bail!("Watcher bootstrap rejected")
  };
  Ok((
    client,
    s.windows.into_iter().map(|w| (w.handle, w)).collect(),
  ))
}

fn apply(
  handles: &mut HashMap<isize, WatchWindow>,
  event: WatchEvent,
) -> bool {
  match event {
    WatchEvent::WindowManaged { window } => {
      handles.insert(window.handle, window);
    }
    WatchEvent::WindowUnmanaged { handle, id } => {
      if handles.get(&handle).is_some_and(|w| w.id == id) {
        handles.remove(&handle);
      }
    }
    WatchEvent::ApplicationExiting => return true,
  }
  false
}

// Keep the IPC read alive while checking the pinned parent. Cancel the
// read only after confirmed parent exit; a partially read frame is never reused.
async fn wait_parent(parent: &PeerProcess) -> Result<()> {
  loop {
    if parent.exited()? {
      return Ok(());
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
  }
}

async fn watch_or_parent<T>(
  event: impl Future<Output = T>,
  parent: impl Future<Output = Result<()>>,
) -> Result<Option<T>> {
  tokio::select! {
    biased;
    result = parent => { result?; Ok(None) },
    event = event => Ok(Some(event)),
  }
}

fn main() -> Result<()> {
  let runtime = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()?;
  let result = runtime.block_on(run_watcher());
  tracing::info!(ok = result.is_ok(), "Watcher future returned");
  #[cfg(windows)]
  {
    tracing::info!("Watcher COM teardown begin");
    wm_platform::release_current_thread_com();
    tracing::info!("Watcher COM teardown finished");
  }
  tracing::info!("Watcher runtime drop begin");
  drop(runtime);
  tracing::info!("Watcher runtime drop finished");
  result
}

async fn run_watcher() -> Result<()> {
  if let Some(path) = std::env::var_os("GLAZE_WATCHER_LOG") {
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    tracing_subscriber::fmt().with_ansi(false)
      .with_max_level(tracing::Level::DEBUG)
      .with_writer(Mutex::new(file)).init();
  } else {
    tracing_subscriber::fmt().init();
  }
  tracing::info!(pid = std::process::id(), "Watcher start");
  let pid = std::env::args()
    .nth(1)
    .context("Watcher requires the launching WM PID")?
    .parse()?;
  let created = std::env::args()
    .nth(2)
    .context("Watcher requires the launching WM creation time")?
    .parse()?;
  let mut initial = snapshot(pid, created).await;
  for delay in [25, 100, 250, 500, 1000, 2000] {
    if initial.is_ok() {
      break;
    }
    tokio::time::sleep(Duration::from_millis(delay)).await;
    initial = snapshot(pid, created).await;
  }
  let (mut client, mut handles) = initial?;
  let parent: Arc<PeerProcess> = client.peer();
  tracing::info!(pid, windows = handles.len(), "Snapshot ready");
  'watch: loop {
    loop {
      match watch_or_parent(client.next_watch_event(), wait_parent(&parent)).await? {
        None => {
          tracing::info!("Parent exit detected independently of IPC");
          drop(client);
          break 'watch;
        }
        Some(Ok(event)) => {
          if apply(&mut handles, event) {
            tracing::info!("Graceful exit acknowledged");
            return Ok(());
          }
        }
        Some(Err(error)) => {
          tracing::debug!(%error, "IPC stream ended");
          break;
        }
      }
    }
    drop(client);
    if parent.exited()? {
      break;
    }
    tracing::warn!(
      "Watcher stream interrupted; resynchronizing with the same WM"
    );
    let mut delay = Duration::from_millis(25);
    let mut replacement = None;
    while !parent.exited()? {
      if let Ok(fresh) = snapshot(pid, created).await {
        // A reused PID cannot replace the pinned original process.
        if !parent.exited()? {
          replacement = Some(fresh);
        }
        break;
      }
      tokio::time::sleep(delay).await;
      delay = (delay * 2).min(Duration::from_secs(2));
    }
    if let Some(fresh) = replacement {
      (client, handles) = fresh;
      continue;
    }
    // Only the verified original process exiting authorizes crash cleanup.
    break;
  }
  tracing::info!(windows = handles.len(), "Crash recovery begin");
  for (_, entry) in handles {
    let Some(record) = entry.recovery else {
      tracing::warn!(
        "Skipping unverifiable crash window {}",
        entry.handle
      );
      continue;
    };
    let window = NativeWindow::from_handle(entry.handle);
    if !record.matches(&window) {
      tracing::warn!("Skipping stale crash window {}", entry.handle);
      continue;
    }
    tracing::info!(handle = entry.handle, "Restore begin");
    if !record.restore(&window, Some(&record.frame)) {
      tracing::warn!("Incomplete crash restoration for {}", entry.handle);
    }
    tracing::info!(handle = entry.handle, "Restore end");
  }
  tracing::info!("Crash recovery finished");
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn parent_exit_interrupts_idle_ipc() {
    let outcome = watch_or_parent(std::future::pending::<u32>(), async { Ok(()) }).await.unwrap();
    assert_eq!(outcome, None);
  }

  #[tokio::test]
  async fn live_parent_does_not_discard_ready_event() {
    let outcome = watch_or_parent(async { 42 }, std::future::pending::<Result<()>>()).await.unwrap();
    assert_eq!(outcome, Some(42));
  }

  fn entry(handle: isize, id: u128) -> WatchWindow {
    WatchWindow {
      id: format!("{id:032x}").parse().unwrap(),
      handle,
      recovery: None,
    }
  }

  #[test]
  fn a03_snapshot_unmanage_and_graceful_exit() {
    let a = entry(42, 1);
    let b = entry(43, 2);
    let mut handles = HashMap::from([(42, a.clone()), (43, b)]);
    let event = WatchEvent::WindowUnmanaged {
      handle: 42,
      id: a.id,
    };
    assert!(!apply(&mut handles, event.clone()));
    assert!(!apply(&mut handles, event));
    assert_eq!(handles.len(), 1);
    assert!(handles.contains_key(&43));
    assert!(!apply(
      &mut handles,
      WatchEvent::WindowManaged {
        window: entry(44, 3)
      }
    ));
    assert_eq!(handles.len(), 2);
    assert!(apply(&mut handles, WatchEvent::ApplicationExiting));
  }

  #[test]
  fn phase1b_stale_unmanage_does_not_remove_reused_handle() {
    let old = entry(42, 1);
    let fresh = entry(42, 2);
    let mut handles = HashMap::from([(42, old.clone())]);
    apply(
      &mut handles,
      WatchEvent::WindowManaged {
        window: fresh.clone(),
      },
    );
    apply(
      &mut handles,
      WatchEvent::WindowUnmanaged {
        handle: 42,
        id: old.id,
      },
    );
    assert_eq!(handles[&42].id, fresh.id);
    apply(
      &mut handles,
      WatchEvent::WindowUnmanaged {
        handle: 42,
        id: fresh.id,
      },
    );
    assert!(handles.is_empty());
  }
}
