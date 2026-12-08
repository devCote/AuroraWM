// The `windows` or `console` subsystem (default is `console`) determines
// whether a console window is spawned on launch, if not already ran
// through a console. The following prevents this additional console window
// in release mode.
#![cfg_attr(
  all(not(debug_assertions), target_os = "windows"),
  windows_subsystem = "windows"
)]
#![warn(clippy::all, clippy::pedantic)]
#![feature(iterator_try_collect)]

#[cfg(target_os = "macos")]
use std::io::IsTerminal;
use std::{path::PathBuf, process, time::Duration};

use anyhow::Context;
use tokio::signal;
use tracing::Level;
use tracing_subscriber::{
  fmt::{self, writer::MakeWriterExt},
  layer::SubscriberExt,
};
use wm_common::{AppCommand, InvokeCommand, Verbosity, WmEvent};
#[cfg(target_os = "macos")]
use wm_platform::DispatcherExtMacOs;
use wm_platform::{
  Dispatcher, DisplayListener, EventLoop, KeybindingListener,
  MouseEventKind, MouseListener, PlatformEvent, SingleInstance,
  WindowListener,
};

use crate::{
  ipc_server::IpcServer, sys_tray::SystemTray, user_config::UserConfig,
  wm::WindowManager,
};

mod commands;
mod events;
mod ipc_server;
mod models;
#[cfg(target_os = "windows")]
mod native_bar;
#[cfg(target_os = "windows")]
mod native_appearance;
#[cfg(target_os = "windows")]
mod native_session;
mod pending_sync;
mod sys_tray;
mod traits;
mod user_config;
#[cfg(windows)]
mod watcher_supervisor;
mod wm;
mod wm_state;

/// Main entry point for the application.
///
/// Conditionally starts the WM or runs a CLI command based on the given
/// subcommand.
fn main() -> anyhow::Result<()> {
  let args = std::env::args().collect::<Vec<_>>();
  let app_command = AppCommand::parse_with_default(&args);

  if let AppCommand::Start {
    config_path,
    verbosity,
  } = app_command
  {
    // Hold the instance guard until the native owner and worker have
    // exited.
    let _single_instance = SingleInstance::new()?;
    // Explicit runtime limit survives the UIAccess process launch. Keep
    // CLI unchanged.
    let workers = std::env::var("GLAZE_ULTRA_WORKERS")
      .ok()
      .and_then(|s| s.parse::<usize>().ok())
      .filter(|n| (2..=32).contains(n))
      .unwrap_or(4);
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(workers)
      .enable_all()
      .build()?;
    let (event_loop, dispatcher) = EventLoop::new()?;

    let stop_requested =
      std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop_requested = stop_requested.clone();
    let task_handle = std::thread::spawn(move || {
      // A Rust unwind must not leave the native message pump running
      // forever. An aborting panic strategy still terminates the process.
      let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
          rt.block_on(async {
            let start_res =
              start_wm(config_path, verbosity, &dispatcher).await;
            if let Err(err) = &start_res {
              tracing::error!("{:?}", err);
              dispatcher
                .show_error_dialog("Fatal error", &err.to_string());
            }
            start_res
          })
        }));
      worker_stop_requested
        .store(true, std::sync::atomic::Ordering::Release);
      if let Err(err) = dispatcher.stop_event_loop() {
        tracing::error!("Failed to stop event loop gracefully: {}", err);
        process::exit(1);
      }
      match result {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
      }
    });

    // Run event loop (blocks until shutdown). This must be on the main
    // thread for macOS compatibility.
    event_loop.run()?;

    // A foreign WM_QUIT / owner destruction must not leave the main
    // thread joining a worker that still needs the native message pump.
    anyhow::ensure!(stop_requested.load(std::sync::atomic::Ordering::Acquire),
      "Native event loop exited before WM cleanup; crash fallback required");
    // Runtime destruction may wait for a previously admitted blocking
    // task. Bound the final process join, only after the owner is gone.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !task_handle.is_finished()
      && std::time::Instant::now() < deadline
    {
      std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::ensure!(
      task_handle.is_finished(),
      "WM worker shutdown exceeded final join budget"
    );
    task_handle
      .join()
      .map_err(|_| anyhow::anyhow!("WM worker panicked"))?
  } else {
    let rt = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()?;
    rt.block_on(wm_cli::start(args))
  }
}

#[allow(clippy::too_many_lines)]
async fn start_wm(
  config_path: Option<PathBuf>,
  verbosity: Verbosity,
  dispatcher: &Dispatcher,
) -> anyhow::Result<()> {
  #[cfg(target_os = "windows")]
  native_bar::trace("wm: start_wm enter");
  setup_logging(&verbosity)?;

  #[cfg(windows)]
  let ipc_bound = IpcServer::reserve()?;

  #[cfg(target_os = "macos")]
  {
    if !dispatcher.has_ax_permission(true) {
      anyhow::bail!(
        "Accessibility permissions are not granted. In System Preferences, \
         go to Privacy & Security > Accessibility and enable AuroraWM."
      );
    }
  }

  // Parse and validate user config.
  let mut config = UserConfig::new(config_path)?;
  #[cfg(target_os = "windows")]
  native_bar::trace("wm: config loaded");

  // Add application icon to system tray.
  let mut tray = SystemTray::new(&config.path, dispatcher.clone())?;
  #[cfg(target_os = "windows")]
  native_bar::trace("wm: tray initialized");

  // Windows hooks must be active before the initial enumeration.
  // The existing channel buffers notifications until the WM is ready.
  #[cfg(target_os = "windows")]
  let mut window_listener = WindowListener::new(dispatcher)?;
  #[cfg(target_os = "windows")]
  let mut display_listener = DisplayListener::new(dispatcher)?;

  // Aurora initializes in parallel with the WM. A readiness notification
  // triggers a work-area refresh even if the shell broadcast was missed.
  #[cfg(target_os = "windows")]
  let mut ultra_bar = if config
    .path
    .parent()
    .and_then(|p| p.file_name())
    .is_some_and(|n| n == "ultra-preview")
    && std::env::var("GLAZE_ULTRA_STAGE").ok().as_deref() != Some("off")
  {
    match native_bar::NativeBar::start(&config.value_str) {
      Ok(bar) => Some(bar),
      Err(err) => {
        tracing::warn!(
          "Aurora unavailable; continuing without panel: {err}"
        );
        None
      }
    }
  } else {
    None
  };

  #[cfg(target_os = "windows")]
  native_bar::trace("wm: WindowManager::new enter");
  let mut wm = WindowManager::new(&mut config, dispatcher.clone())?;
  #[cfg(target_os = "windows")]
  native_bar::trace("wm: WindowManager::new returned");

  // On macOS, update the current process' PATH variable so that
  // `shell-exec` can resolve programs defined in the shell's PATH. Skip if
  // running via a terminal.
  #[cfg(target_os = "macos")]
  if !std::io::stdin().is_terminal() {
    update_path_env();
  }

  // macOS retains the original listener ordering.
  #[cfg(not(target_os = "windows"))]
  let mut window_listener = WindowListener::new(dispatcher)?;
  #[cfg(not(target_os = "windows"))]
  let mut display_listener = DisplayListener::new(dispatcher)?;
  let mut mouse_listener = MouseListener::new(
    if config.value.general.focus_follows_cursor {
      &[MouseEventKind::Move, MouseEventKind::LeftButtonUp]
    } else {
      &[MouseEventKind::LeftButtonUp]
    },
    dispatcher,
  )?;
  let mut keybinding_listener = KeybindingListener::new(
    &config
      .active_keybinding_configs(&[], false)
      .flat_map(|kb| kb.bindings)
      .collect::<Vec<_>>(),
    dispatcher,
  )?;

  // Run user's startup commands.
  if let Err(err) = wm.process_commands(
    &config.value.general.startup_commands.clone(),
    None,
    &mut config,
  ) {
    tracing::error!("{:?}", err);
    dispatcher.show_error_dialog("Non-fatal error", &err.to_string());
  }

  // Create an interval for periodically cleaning up invalid windows.
  let mut cleanup_interval = tokio::time::interval(Duration::from_secs(5));

  // This timer is only selected while a restore or debounced save is
  // pending.
  let mut native_session_interval =
    tokio::time::interval(Duration::from_millis(250));
  native_session_interval
    .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

  #[cfg(target_os = "windows")]
  if let Some(bar) = ultra_bar.as_ref() {
    bar.update(&wm.state, &config);
  }
  let mut bar_tick = tokio::time::interval(Duration::from_millis(100));
  bar_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
  #[cfg(target_os = "windows")]
  native_bar::trace("wm: event loop ready");
  #[cfg(windows)]
  let mut ipc_server = IpcServer::start(ipc_bound);
  #[cfg(not(windows))]
  let mut ipc_server = IpcServer::start();
  #[cfg(target_os = "windows")]
  native_bar::trace("wm: IPC started");

  // On Windows, start watcher process for restoring hidden windows on
  // crash. macOS' hidden windows are always accessible.
  #[cfg(windows)]
  let mut watcher = watcher_supervisor::WatcherSupervisor::new();

  // Keep a timed-out panel's owner handle until shutdown, even when no
  // further panel ticks are needed. Do not lose the shutdown status.
  #[cfg(target_os = "windows")]
  let mut retired_bar: Option<native_bar::NativeBar> = None;
  let mut ipc_available = true;
  loop {
    #[cfg(target_os = "windows")]
    let bar_enabled = ultra_bar.is_some();
    #[cfg(not(target_os = "windows"))]
    let bar_enabled = false;
    #[cfg(target_os = "windows")]
    let session_active =
      wm.state.native_session.active(wm.state.is_paused);
    #[cfg(not(target_os = "windows"))]
    let session_active = false;
    #[cfg(windows)]
    let watcher_event = watcher.next_event();
    #[cfg(not(windows))]
    let watcher_event = std::future::pending::<()>();
    let res = tokio::select! {
      () = watcher_event => Ok(()),
      _ = bar_tick.tick(), if bar_enabled => {
        #[cfg(target_os = "windows")]
        {
          let readiness = ultra_bar.as_mut().and_then(|bar| bar.poll_ready());
          match readiness {
            Some(Ok(())) => {
              if let Err(err) = wm.process_event(PlatformEvent::DisplaySettingsChanged, &mut config) {
                tracing::warn!("Aurora work-area refresh failed: {err}");
              }
            }
            Some(Err(err)) => {
              tracing::warn!("Aurora unavailable; continuing without panel: {err}");
              if let Some(bar) = ultra_bar.take() {
                bar.request_stop();
                retired_bar = Some(bar);
              }
            }
            None => {}
          }
        }
        #[cfg(target_os = "windows")]
        if let Some(bar) = ultra_bar.as_mut() {
          if let Some(name) = bar.take_click() {
            if !wm.state.is_paused {
              let _ = wm.process_commands(&[InvokeCommand::Focus(wm_common::InvokeFocusCommand {
                workspace: Some(name), direction: None, container_id: None,
                workspace_in_direction: None, monitor: None,
                next_active_workspace: false, prev_active_workspace: false,
                next_workspace: false, prev_workspace: false,
                next_active_workspace_on_monitor: false, prev_active_workspace_on_monitor: false,
                recent_workspace: false,
              })].to_vec(), None, &mut config);
            }
          }
          bar.update(&wm.state, &config);
          if let Some(hidden) = bar.take_layout_changed() {
            if let Err(err) = crate::events::refresh_bar_layout(&mut wm.state, &config, hidden) {
              tracing::warn!("Aurora work-area refresh failed: {err}");
            }
          }
        }
        Ok(())
      },
      _ = native_session_interval.tick(), if session_active => {
        #[cfg(target_os = "windows")]
        {
          let mut session = std::mem::take(&mut wm.state.native_session);
          session.tick(&mut wm.state, &config);
          wm.state.native_session = session;
        }
        Ok(())
      },
      _ = signal::ctrl_c() => {
        tracing::info!("Received SIGINT signal.");
        break;
      },
      Some(()) = wm.exit_rx.recv() => {
        tracing::info!("Exiting through WM command.");
        break;
      },
      Some(()) = tray.exit_rx.recv() => {
        tracing::info!("Exiting through system tray.");
        break;
      },
      Some(event) = mouse_listener.next_event() => {
        tracing::debug!("Received mouse event: {:?}", event);
        wm.process_event(PlatformEvent::Mouse(event), &mut config)
      },
      Some(event) = window_listener.next_event() => {
        tracing::debug!("Received window event: {:?}", event);
        wm.process_event(PlatformEvent::Window(event), &mut config)
      },
      Some(()) = display_listener.next_event() => {
        tracing::debug!("Received display settings changed event.");
        wm.process_event(PlatformEvent::DisplaySettingsChanged, &mut config)
      },
      Some(event) = keybinding_listener.next_event() => {
        tracing::debug!("Received keyboard event: {:?}", event);
        wm.process_event(PlatformEvent::Keybinding(event), &mut config)
      }
      _ = cleanup_interval.tick() => {
        if wm.state.is_paused {
          Ok(())
        } else {
          wm.state.cleanup_invalid_windows().and_then(|()| {
            if wm.state.pending_sync.has_changes() {
              commands::general::platform_sync(&mut wm.state, &config)
            } else {
              Ok(())
            }
          })
        }
      },
      request = ipc_server.message_rx.recv(), if ipc_available => {
        if let Some(request) = request {
          ipc_server.process_message(request, &mut wm, &mut config);
        } else {
          ipc_available = false;
          tracing::error!("All IPC listeners stopped; local window management remains active");
        }
        Ok(())
      },
      Some(wm_event) = wm.event_rx.recv() => {
        tracing::debug!("Received WM event: {:?}", wm_event);

        // Disable mouse listener when the WM is paused.
        if let WmEvent::PauseChanged { is_paused } = wm_event {
          let _ = mouse_listener.enable(!is_paused);
        }

        // Update keybinding and mouse listeners on config changes.
        if matches!(
          wm_event,
          WmEvent::UserConfigChanged { .. }
            | WmEvent::BindingModesChanged { .. }
            | WmEvent::PauseChanged { .. }
        ) {
          keybinding_listener.update(
            &config
              .active_keybinding_configs(&wm.state.binding_modes, false)
              .flat_map(|kb| kb.bindings)
              .collect::<Vec<_>>(),
          );

          if let Err(err) = mouse_listener.set_enabled_events(
            if config.value.general.focus_follows_cursor {
              &[MouseEventKind::Move, MouseEventKind::LeftButtonUp]
            } else {
              &[MouseEventKind::LeftButtonUp]
            },
          ) {
            // Do not bypass the desktop cleanup path on listener failure.
            tracing::warn!("Mouse listener reconfiguration failed: {err}");
          }
        }

        if let Err(err) = ipc_server.process_event(wm_event) {
          tracing::error!("{:?}", err);
        }

        Ok(())
      },
      Some(()) = tray.config_reload_rx.recv() => {
        wm.process_commands(
          &vec![InvokeCommand::WmReloadConfig],
          None,
          &mut config,
        ).map(|_| ())
      },
    };

    if let Err(err) = res {
      tracing::error!("{:?}", err);
      dispatcher.show_error_dialog("Non-fatal error", &err.to_string());
    }
  }

  tracing::info!("Window manager shutting down.");
  ipc_server.message_rx.close();
  // Release input callbacks while the owner event loop is still alive.
  #[cfg(windows)]
  let listeners_stopped = {
    let mut ok = true;
    keybinding_listener.enable(false);
    if let Err(err) = keybinding_listener.terminate() {
      tracing::warn!("Keyboard hook cleanup failed: {err}");
      ok = false;
    }
    if let Err(err) = mouse_listener.terminate() {
      tracing::warn!("Mouse listener cleanup failed: {err}");
      ok = false;
    }
    if let Err(err) = window_listener.terminate() {
      tracing::warn!("Window listener cleanup failed: {err}");
      ok = false;
    }
    if let Err(err) = display_listener.terminate() {
      tracing::warn!("Display listener cleanup failed: {err}");
      ok = false;
    }
    ok
  };
  #[cfg(not(windows))]
  let listeners_stopped = true;
  let tray_stopped = match tray.close() {
    Ok(()) => true,
    Err(err) => {
      tracing::warn!("Tray owner cleanup could not complete: {err}");
      false
    }
  };
  wm.cleanup(&mut config, &mut ipc_server);
  #[cfg(windows)]
  let session_drained =
    wm.state.native_session.drain_shutdown_save().await;
  #[cfg(not(windows))]
  let session_drained = true;
  #[cfg(target_os = "windows")]
  let bar_stopped = ultra_bar
    .take()
    .or_else(|| retired_bar.take())
    .is_none_or(|bar| bar.shutdown());
  #[cfg(not(target_os = "windows"))]
  let bar_stopped = true;
  // A graceful receipt must follow desktop cleanup, not precede
  // WmState::drop.
  let restored = wm.state.restore_windows_on_exit();
  // Drop state and listener wrappers while Dispatcher still owns its
  // native pump. A barrier orders earlier queued deregistrations before
  // the graceful receipt; it does not claim external OS mutations
  // finished.
  drop(wm);
  drop(keybinding_listener);
  drop(mouse_listener);
  drop(window_listener);
  drop(display_listener);
  drop(tray);
  let owner_drained = dispatcher.dispatch_sync(|| ()).is_ok();
  if restored
    && bar_stopped
    && tray_stopped
    && listeners_stopped
    && owner_drained
    && session_drained
  {
    ipc_server.shutdown().await?;
  } else {
    tracing::warn!(
      "Desktop or Aurora owner cleanup incomplete; Watcher retains crash fallback"
    );
    // Abort transport without a graceful exit frame. Watcher waits for the
    // verified parent to exit before attempting its remaining cleanup.
    ipc_server.abort_without_receipt().await;
  }

  Ok(())
}

/// Initialize logging with the specified verbosity level.
///
/// Error logs are saved to `~/.glzr/glazewm/errors.log`.
fn setup_logging(verbosity: &Verbosity) -> anyhow::Result<()> {
  let error_log_dir = home::home_dir()
    .context("Unable to get home directory.")?
    .join(".glzr/glazewm/");

  let error_writer =
    tracing_appender::rolling::never(error_log_dir, "errors.log");

  let subscriber = tracing_subscriber::registry()
    .with(
      // Output to stdout with specified verbosity level.
      fmt::Layer::new()
        .with_writer(std::io::stdout.with_max_level(verbosity.level())),
    )
    .with(
      // Output to error log file.
      fmt::Layer::new()
        .with_writer(error_writer.with_max_level(Level::ERROR)),
    );

  tracing::subscriber::set_global_default(subscriber)?;

  tracing::info!(
    "Starting WM with log level {:?}.",
    verbosity.level().to_string()
  );

  Ok(())
}

/// Updates the current process' PATH by querying the login shell.
///
/// Apps launched outside a terminal (Spotlight, Finder, login items)
/// inherit a PATH that only contains `/usr/bin:/bin:/usr/sbin:/sbin`. This
/// causes `shell-exec` to fail for binaries that aren't in the system
/// PATH.
#[cfg(target_os = "macos")]
fn update_path_env() {
  let shell =
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());

  // Use `-l` and `-i` (login + interactive) so that both profile and rc
  // files are sourced.
  let path_var = match std::process::Command::new(&shell)
    .args(["-lic", "printf '%s' \"$PATH\""])
    .output()
  {
    Ok(output) if output.status.success() => {
      String::from_utf8(output.stdout)
        .ok()
        .filter(|path| !path.is_empty())
    }
    _ => None,
  };

  if let Some(path) = path_var {
    std::env::set_var("PATH", path);
  } else {
    tracing::warn!(
      "Failed to query login shell for PATH. Keeping existing PATH."
    );
  }
}
