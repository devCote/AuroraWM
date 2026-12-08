use std::cell::RefCell;

use tokio::sync::mpsc;
use windows::Win32::{
  Foundation::HWND,
  UI::{
    Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
    WindowsAndMessaging::{
      EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
      EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE,
      EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND,
      EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
      EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, OBJID_WINDOW,
      WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    },
  },
};

use super::NativeWindow;
use crate::{Dispatcher, WindowEvent, WindowId};

thread_local! {
  /// Sender for window events. For use with hook procedure.
  static EVENT_TX: RefCell<Option<mpsc::UnboundedSender<WindowEvent>>> = const { RefCell::new(None) };
}

/// Platform-specific implementation of [`WindowEventNotification`].
#[derive(Clone, Debug)]
pub struct WindowEventNotificationInner;

/// Platform-specific implementation of [`WindowListener`].
#[derive(Debug)]
pub(crate) struct WindowListener {
  hook_handles: Vec<HWINEVENTHOOK>,
  dispatcher: Dispatcher,
}

impl WindowListener {
  /// Implements [`WindowListener::new`].
  pub(crate) fn new(
    event_tx: mpsc::UnboundedSender<WindowEvent>,
    dispatcher: &Dispatcher,
  ) -> crate::Result<Self> {
    let hook_handles = dispatcher.dispatch_sync(move || {
      EVENT_TX.with(|slot| {
        let mut sender = slot.borrow_mut();
        if sender.is_some() {
          return Err(crate::Error::Platform(
            "Window event sender already set.".into(),
          ));
        }
        *sender = Some(event_tx);
        Ok(())
      })?;
      let result = Self::hook_win_events();
      if result.is_err() {
        EVENT_TX.with(|slot| {
          slot.borrow_mut().take();
        });
      }
      result
    })??;

    Ok(Self {
      hook_handles,
      dispatcher: dispatcher.clone(),
    })
  }

  /// Implements [`WindowListener::terminate`].
  pub(crate) fn terminate(&mut self) -> crate::Result<()> {
    if self.hook_handles.is_empty() {
      return Ok(());
    }
    let dispatcher = self.dispatcher.clone();
    dispatcher.dispatch_sync(|| {
      // Stop forwarding events even if the OS refuses an unhook.
      EVENT_TX.with(|slot| {
        slot.borrow_mut().take();
      });
      if Self::unhook_all(&mut self.hook_handles) {
        Ok(())
      } else {
        Err(crate::Error::Platform(
          "Window hook cleanup incomplete".into(),
        ))
      }
    })?
  }

  fn unhook_all(handles: &mut Vec<HWINEVENTHOOK>) -> bool {
    retain_failed_hooks(handles, |handle| {
      let removed = unsafe { UnhookWinEvent(*handle) }.as_bool();
      if !removed {
        tracing::warn!("UnhookWinEvent failed: {:?}", handle);
      }
      removed
    })
  }

  /// Creates several window event hooks via `SetWinEventHook`.
  ///
  /// Separate hooks are created per event range, which is more performant
  /// than a single hook covering all events.
  fn hook_win_events() -> crate::Result<Vec<HWINEVENTHOOK>> {
    let event_ranges = [
      (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
      (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
      (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
      (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
      (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE),
      (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];

    register_hooks(
      event_ranges,
      |(min, max)| {
        let handle = unsafe {
          SetWinEventHook(
            min,
            max,
            None,
            Some(Self::window_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
          )
        };
        if handle.is_invalid() {
          Err(crate::Error::Platform(
            "Failed to set window event hook.".into(),
          ))
        } else {
          Ok(handle)
        }
      },
      |handles| {
        let _ = Self::unhook_all(handles);
      },
    )
  }

  /// Callback passed to `SetWinEventHook`.
  ///
  /// This function is called on selected window events, and forwards them
  /// through an MPSC channel.
  extern "system" fn window_event_proc(
    _hook: HWINEVENTHOOK,
    event_type: u32,
    handle: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
  ) {
    // Check whether the event is associated with a window object rather
    // than a UI control.
    let is_window_event =
      id_object == OBJID_WINDOW.0 && id_child == 0 && handle != HWND(0);

    if !is_window_event {
      return;
    }

    let Some(event_tx) = EVENT_TX.with(|slot| slot.borrow().clone())
    else {
      return;
    };

    let notification = crate::WindowEventNotification(None);

    let event = match event_type {
      EVENT_OBJECT_DESTROY => WindowEvent::Destroyed {
        window_id: WindowId(handle.0),
        notification,
      },
      EVENT_SYSTEM_FOREGROUND => WindowEvent::Focused {
        window: NativeWindow::new(handle.0).into(),
        notification,
      },
      EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED => WindowEvent::Hidden {
        window: NativeWindow::new(handle.0).into(),
        notification,
      },
      EVENT_OBJECT_LOCATIONCHANGE => WindowEvent::MovedOrResized {
        window: NativeWindow::new(handle.0).into(),
        is_interactive_start: false,
        is_interactive_end: false,
        notification,
      },
      EVENT_SYSTEM_MINIMIZESTART => WindowEvent::Minimized {
        window: NativeWindow::new(handle.0).into(),
        notification,
      },
      EVENT_SYSTEM_MINIMIZEEND => WindowEvent::MinimizeEnded {
        window: NativeWindow::new(handle.0).into(),
        notification,
      },
      EVENT_SYSTEM_MOVESIZESTART => WindowEvent::MovedOrResized {
        window: NativeWindow::new(handle.0).into(),
        is_interactive_start: true,
        is_interactive_end: false,
        notification,
      },
      EVENT_SYSTEM_MOVESIZEEND => WindowEvent::MovedOrResized {
        window: NativeWindow::new(handle.0).into(),
        is_interactive_start: false,
        is_interactive_end: true,
        notification,
      },
      EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED => WindowEvent::Shown {
        window: NativeWindow::new(handle.0).into(),
        notification,
      },
      EVENT_OBJECT_NAMECHANGE => WindowEvent::TitleChanged {
        window: NativeWindow::new(handle.0).into(),
        notification,
      },
      _ => return,
    };

    if let Err(err) = event_tx.send(event) {
      tracing::warn!("Failed to send window event: {}.", err);
    }
  }
}

impl Drop for WindowListener {
  fn drop(&mut self) {
    if let Err(err) = self.terminate() {
      tracing::warn!("Window hook owner cleanup failed: {err}");
    }
  }
}

fn retain_failed_hooks<T>(
  handles: &mut Vec<T>,
  mut remove: impl FnMut(&T) -> bool,
) -> bool {
  handles.retain(|handle| !remove(handle));
  handles.is_empty()
}

// The same transactional helper is used by native registration and the
// fault-injection test. Roll back every acquired handle on a later error.
fn register_hooks<T, H, E, const N: usize>(
  ranges: [T; N],
  mut register: impl FnMut(T) -> Result<H, E>,
  rollback: impl FnOnce(&mut Vec<H>),
) -> Result<Vec<H>, E> {
  let mut handles = Vec::with_capacity(N);
  for range in ranges {
    match register(range) {
      Ok(handle) => handles.push(handle),
      Err(error) => {
        rollback(&mut handles);
        return Err(error);
      }
    }
  }
  Ok(handles)
}

#[cfg(test)]
mod phase1_hook_tests {
  use super::{register_hooks, retain_failed_hooks};

  #[test]
  fn phase1c_failed_unhooks_are_retained_for_retry() {
    let mut handles = vec![1, 2, 3];
    assert!(!retain_failed_hooks(&mut handles, |h| *h != 2));
    assert_eq!(handles, vec![2]);
    assert!(retain_failed_hooks(&mut handles, |_| true));
    assert!(handles.is_empty());
  }

  #[test]
  fn registration_failure_rolls_back_all_previous_handles() {
    for failure in 0..4 {
      let mut removed = Vec::new();
      let result = register_hooks(
        [0, 1, 2, 3],
        |range| {
          if range == failure {
            Err(range)
          } else {
            Ok(range)
          }
        },
        |handles| removed.extend(handles.drain(..).rev()),
      );
      assert_eq!(result, Err(failure));
      assert_eq!(removed, (0..failure).rev().collect::<Vec<_>>());
    }
    let result = register_hooks([0, 1, 2, 3], Ok::<_, ()>, |_| {
      panic!("unexpected rollback")
    });
    assert_eq!(result, Ok(vec![0, 1, 2, 3]));
  }
}
