use std::sync::{atomic::AtomicUsize, mpsc};

use windows::Win32::{
  System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
  },
  UI::WindowsAndMessaging::{
    IsWindow, PeekMessageW, PostQuitMessage, PM_REMOVE,
  },
};

use super::*;
use crate::{DispatcherExtWindows, ThreadBound};

const LIMIT: Duration = Duration::from_secs(5);

// All HWNDs come directly from EventLoop::new in this process.
fn pump_one(hwnd: HWND, message: u32) {
  let mut msg = MSG::default();
  assert!(unsafe {
    PeekMessageW(&raw mut msg, hwnd, message, message, PM_REMOVE)
  }
  .as_bool());
  unsafe { DispatchMessageW(&raw const msg) };
}

#[test]
fn a04_win32_async_fifo_duplicate_wakes_and_unused_parameters() {
  let (event_loop, dispatcher) = EventLoop::new().unwrap();
  let owner = thread::current().id();
  let (tx, rx) = mpsc::channel();
  thread::spawn(move || {
    for i in 0..16 {
      let tx = tx.clone();
      dispatcher
        .dispatch_async(move || {
          tx.send((i, thread::current().id())).unwrap();
        })
        .unwrap();
    }
  })
  .join()
  .unwrap();
  // Use ordinary integer tags on a wake of the redesigned test window.
  // This wake and all normal wakes share the same parameter-free handler.
  unsafe {
    EventLoop::window_proc(
      event_loop.hwnd,
      DISPATCH_WAKE,
      WPARAM(7),
      LPARAM(11),
    )
  };
  for _ in 0..16 {
    pump_one(event_loop.hwnd, DISPATCH_WAKE);
  }
  let seen: Vec<_> = rx.try_iter().collect();
  assert_eq!(seen, (0..16).map(|i| (i, owner)).collect::<Vec<_>>());
}

#[test]
fn a04_win32_callback_registry_handles_reentrant_deregistration_and_nested_dispatch(
) {
  const TEST_MESSAGE: u32 = WM_APP + 10;
  let (event_loop, dispatcher) = EventLoop::new().unwrap();
  let calls = Arc::<AtomicUsize>::default();
  let id = Arc::<AtomicUsize>::default();
  let nested = dispatcher.clone();
  let (seen, key) = (calls.clone(), id.clone());
  id.store(
    dispatcher
      .register_wndproc_callback(Box::new(move |hwnd, msg, _, _| {
        if msg != TEST_MESSAGE {
          return None;
        }
        nested
          .dispatch_sync(|| {
            seen.fetch_add(1, Ordering::Relaxed);
            nested
              .deregister_wndproc_callback(key.load(Ordering::Relaxed))
              .unwrap();
            // Consume the deregistration while the outer callback is
            // active.
            pump_one(HWND(hwnd), DISPATCH_WAKE);
          })
          .unwrap();
        Some(0)
      }))
      .unwrap(),
    Ordering::Relaxed,
  );
  pump_one(event_loop.hwnd, DISPATCH_WAKE);
  for _ in 0..2 {
    unsafe {
      PostMessageW(event_loop.hwnd, TEST_MESSAGE, WPARAM(0), LPARAM(0))
    }
    .unwrap();
    pump_one(event_loop.hwnd, TEST_MESSAGE);
  }
  assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn a04_win32_panic_returns_error_and_subsequent_dispatch_succeeds() {
  let (event_loop, dispatcher) = EventLoop::new().unwrap();
  let worker = thread::spawn(move || {
    let result =
      dispatcher.dispatch_sync(|| -> () { panic!("test scoped panic") });
    dispatcher
      .dispatch_async(|| panic!("test async panic"))
      .unwrap();
    let next = dispatcher.dispatch_sync(|| 17);
    dispatcher.stop_event_loop().unwrap();
    (result, next)
  });
  event_loop.run().unwrap();
  let (result, next) = worker.join().unwrap();
  assert!(matches!(result, Err(crate::Error::Thread(_))));
  assert_eq!(next.unwrap(), 17);
}

#[test]
fn a04_win32_drop_before_run_isolates_windows_and_sources() {
  struct Capture(Arc<AtomicUsize>);
  impl Drop for Capture {
    fn drop(&mut self) {
      self.0.fetch_add(1, Ordering::Relaxed);
    }
  }
  let (first, stale) = EventLoop::new().unwrap();
  let (second, live) = EventLoop::new().unwrap();
  let first_hwnd = first.hwnd;
  let second_hwnd = second.hwnd;
  let drops = Arc::<AtomicUsize>::default();
  let capture = Capture(drops.clone());
  stale
    .register_wndproc_callback(Box::new(move |_, _, _, _| {
      let _ = &capture;
      None
    }))
    .unwrap();
  pump_one(first_hwnd, DISPATCH_WAKE);
  drop(first);
  assert_eq!(stale.message_window_handle(), 0);
  assert_eq!(drops.load(Ordering::Relaxed), 1);
  assert!(!unsafe { IsWindow(first_hwnd) }.as_bool());
  assert!(unsafe { IsWindow(second_hwnd) }.as_bool());
  let worker = thread::spawn(move || {
    assert!(matches!(
      stale.dispatch_sync(|| 0),
      Err(crate::Error::EventLoopStopped)
    ));
    stale.stop_event_loop().unwrap();
    let result = live.dispatch_sync(|| 41);
    live.stop_event_loop().unwrap();
    live.stop_event_loop().unwrap();
    result
  });
  second.run().unwrap();
  assert_eq!(worker.join().unwrap().unwrap(), 41);
  assert!(!unsafe { IsWindow(second_hwnd) }.as_bool());
}

#[test]
fn a04_win32_native_quit_closes_queue_and_releases_unstarted_work() {
  let (event_loop, dispatcher) = EventLoop::new().unwrap();
  let (tx, rx) = mpsc::channel();
  thread::spawn({
    let dispatcher = dispatcher.clone();
    move || {
      dispatcher
        .dispatch_async(move || tx.send(1).unwrap())
        .unwrap();
    }
  })
  .join()
  .unwrap();
  // WM_QUIT can arrive independently of Dispatcher::stop_event_loop.
  // Consume the posted wake without executing it to leave a pending task.
  let mut msg = MSG::default();
  assert!(unsafe {
    PeekMessageW(
      &raw mut msg,
      event_loop.hwnd,
      DISPATCH_WAKE,
      DISPATCH_WAKE,
      PM_REMOVE,
    )
  }
  .as_bool());
  unsafe { PostQuitMessage(0) };
  event_loop.run().unwrap();
  assert_eq!(
    rx.recv_timeout(LIMIT),
    Err(mpsc::RecvTimeoutError::Disconnected)
  );
  assert!(matches!(
    dispatcher.dispatch_async(|| {}),
    Err(crate::Error::EventLoopStopped)
  ));
}

#[test]
fn a04_win32_native_destruction_retires_source_before_owner_drop() {
  let (event_loop, dispatcher) = EventLoop::new().unwrap();
  unsafe { DestroyWindow(event_loop.hwnd) }.unwrap();
  assert!(matches!(
    dispatcher.dispatch_sync(|| ()),
    Err(crate::Error::EventLoopStopped)
  ));
  drop(event_loop);
}

#[test]
fn a04_win32_thread_bound_access_and_com_cleanup_stay_on_owner() {
  struct Apartment {
    // Deliberately thread-affine, including its destructor.
    _local: Rc<()>,
    released: mpsc::Sender<ThreadId>,
    value: usize,
  }
  impl Drop for Apartment {
    fn drop(&mut self) {
      unsafe { CoUninitialize() };
      self.released.send(thread::current().id()).unwrap();
    }
  }
  // A dedicated test thread gives the COM apartment a known lifetime.
  let (ready, source) = mpsc::channel();
  let ui = thread::spawn(move || {
    let (event_loop, dispatcher) = EventLoop::new().unwrap();
    ready.send(dispatcher).unwrap();
    event_loop.run().unwrap();
  });
  let dispatcher = source.recv_timeout(LIMIT).unwrap();
  let owner = dispatcher.thread_id();
  let (released, dropped) = mpsc::channel();
  let mut bound = dispatcher
    .dispatch_sync(|| {
      unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
      ThreadBound::new(
        Apartment {
          _local: Rc::new(()),
          released,
          value: 5,
        },
        dispatcher.clone(),
      )
    })
    .unwrap();
  let delta = 7;
  bound.with_mut(|a| a.value += delta).unwrap();
  assert_eq!(bound.with(|a| a.value).unwrap(), 12);
  drop(bound);
  assert_eq!(dropped.recv_timeout(LIMIT).unwrap(), owner);
  dispatcher.stop_event_loop().unwrap();
  ui.join().unwrap();
}

#[test]
fn a04_win32_stop_preserves_running_call_and_drops_pending_on_owner() {
  struct AffineDrop(mpsc::Sender<ThreadId>, Rc<()>);
  impl Drop for AffineDrop {
    fn drop(&mut self) {
      assert_eq!(Rc::strong_count(&self.1), 1);
      self.0.send(thread::current().id()).unwrap();
    }
  }
  let (ready, ui_ready) = mpsc::channel();
  let (release, gate) = mpsc::channel();
  let (started, running) = mpsc::channel();
  let (dropped, observed) = mpsc::channel();
  let ui = thread::spawn(move || {
    let (event_loop, dispatcher) = EventLoop::new().unwrap();
    let bound = ThreadBound::new(
      AffineDrop(dropped, Rc::new(())),
      dispatcher.clone(),
    );
    ready.send((dispatcher, bound)).unwrap();
    event_loop.run().unwrap();
  });
  let (dispatcher, bound) = ui_ready.recv_timeout(LIMIT).unwrap();
  let owner = dispatcher.thread_id();
  let other = dispatcher.clone();
  let caller = thread::spawn(move || {
    other.dispatch_sync(move || {
      started.send(()).unwrap();
      gate.recv_timeout(LIMIT).unwrap();
      42
    })
  });
  running.recv_timeout(LIMIT).unwrap();
  let executions = Arc::<AtomicUsize>::default();
  let executed = executions.clone();
  dispatcher
    .dispatch_async(move || {
      executed.fetch_add(1, Ordering::Relaxed);
      drop(bound);
    })
    .unwrap();
  dispatcher.stop_event_loop().unwrap();
  assert!(matches!(
    observed.try_recv(),
    Err(mpsc::TryRecvError::Empty)
  ));
  release.send(()).unwrap();
  assert_eq!(caller.join().unwrap().unwrap(), 42);
  ui.join().unwrap();
  assert_eq!(observed.recv_timeout(LIMIT).unwrap(), owner);
  assert_eq!(executions.load(Ordering::Relaxed), 0);
}

#[test]
fn a04_win32_cross_loop_cycle_cancels_only_the_pending_leg() {
  fn start_loop() -> (Dispatcher, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let ui = thread::spawn(move || {
      let (event_loop, dispatcher) = EventLoop::new().unwrap();
      tx.send(dispatcher).unwrap();
      event_loop.run().unwrap();
    });
    (rx.recv_timeout(LIMIT).unwrap(), ui)
  }
  let (a, first) = start_loop();
  let (b, second) = start_loop();
  let unexpected = AtomicUsize::default();
  let outcome = a
    .dispatch_sync(|| {
      b.dispatch_sync(|| {
        a.dispatch_sync(|| {
          unexpected.fetch_add(1, Ordering::Relaxed);
        })
      })
    })
    .unwrap()
    .unwrap();
  assert!(matches!(
    outcome,
    Err(crate::Error::ChannelRecv(mpsc::RecvTimeoutError::Timeout))
  ));
  a.dispatch_sync(|| {}).unwrap();
  assert_eq!(unexpected.load(Ordering::Relaxed), 0);
  a.stop_event_loop().unwrap();
  b.stop_event_loop().unwrap();
  first.join().unwrap();
  second.join().unwrap();
}

#[test]
fn f01_into_inner_releases_dispatcher_and_value_once() {
  struct Counted(Rc<()>, Arc<AtomicUsize>);
  impl Drop for Counted {
    fn drop(&mut self) {
      self.1.fetch_add(1, Ordering::Relaxed);
    }
  }
  let (_event_loop, dispatcher) = EventLoop::new().unwrap();
  let before = dispatcher.test_stop_ref_count();
  let drops = Arc::new(AtomicUsize::new(0));
  let bound = ThreadBound::new(
    Counted(Rc::new(()), drops.clone()),
    dispatcher.clone(),
  );
  assert_eq!(dispatcher.test_stop_ref_count(), before + 1);
  let value = bound.into_inner().unwrap();
  assert_eq!(dispatcher.test_stop_ref_count(), before);
  assert_eq!(Rc::strong_count(&value.0), 1);
  assert_eq!(drops.load(Ordering::Relaxed), 0);
  drop(value);
  assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn f01_closed_value_is_not_accessible_and_close_is_idempotent() {
  let (_event_loop, dispatcher) = EventLoop::new().unwrap();
  let value = Rc::new(());
  let mut bound = ThreadBound::new(value.clone(), dispatcher);
  assert_eq!(Rc::strong_count(&value), 2);
  bound.close().unwrap();
  bound.close().unwrap();
  assert_eq!(Rc::strong_count(&value), 1);
  assert!(bound.get_ref().is_err());
  assert!(bound.get_mut().is_err());
  assert!(bound.into_inner().is_err());
}

#[test]
fn f01_off_owner_close_after_stop_fails_without_wrong_thread_drop() {
  struct Local(Rc<()>, mpsc::Sender<ThreadId>);
  impl Drop for Local {
    fn drop(&mut self) {
      assert_eq!(Rc::strong_count(&self.0), 1);
      self.1.send(thread::current().id()).unwrap();
    }
  }
  let (event_loop, dispatcher) = EventLoop::new().unwrap();
  let owner = thread::current().id();
  let (tx, rx) = mpsc::channel();
  let bound = ThreadBound::new(Local(Rc::new(()), tx), dispatcher.clone());
  dispatcher.stop_event_loop().unwrap();
  let bound = thread::spawn(move || {
    let mut bound = bound;
    assert!(bound.get_ref().is_err());
    assert!(bound.close().is_err());
    bound
  })
  .join()
  .unwrap();
  assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
  // Owner-side drop needs no live dispatcher.
  drop(bound);
  assert_eq!(rx.recv_timeout(LIMIT).unwrap(), owner);
  drop(event_loop);
}

#[test]
fn phase1b_window_generation_rejects_stale_record() {
  use crate::{NativeWindow, NativeWindowWindowsExt, WindowRecovery};
  let (event_loop, _dispatcher) = EventLoop::new().unwrap();
  let window = NativeWindow::from_handle(event_loop.hwnd.0);
  let old = WindowRecovery::capture(&window, 101).unwrap();
  assert!(old.matches(&window));
  let new = WindowRecovery::capture(&window, 203).unwrap();
  assert!(new.matches(&window));
  assert!(!old.matches(&window));
  assert!(!old.restore(&window, None));
  assert!(!old.retire(&window));
  assert!(new.matches(&window));
  let mut wrong = new.clone();
  wrong.created = wrong.created.wrapping_add(1);
  assert!(!wrong.matches(&window));
  assert!(new.retire(&window));
  assert!(!new.matches(&window));
  let third = WindowRecovery::capture(&window, 305).unwrap();
  assert!(third.matches(&window));
  drop(event_loop);
  assert!(!third.matches(&window));
}

#[test]
fn phase1c_threadbound_explicit_close_precedes_owner_stop() {
  struct Local(Rc<()>, mpsc::Sender<ThreadId>);
  impl Drop for Local {
    fn drop(&mut self) {
      assert_eq!(Rc::strong_count(&self.0), 1);
      self.1.send(thread::current().id()).unwrap();
    }
  }
  let (tx, rx) = mpsc::channel();
  let (dropped, observed) = mpsc::channel();
  let ui = thread::spawn(move || {
    let (event_loop, dispatcher) = EventLoop::new().unwrap();
    let bound =
      ThreadBound::new(Local(Rc::new(()), dropped), dispatcher.clone());
    tx.send((dispatcher, bound, thread::current().id()))
      .unwrap();
    event_loop.run().unwrap();
  });
  let (dispatcher, mut bound, owner) = rx.recv_timeout(LIMIT).unwrap();
  bound.close().unwrap();
  assert_eq!(observed.recv_timeout(LIMIT).unwrap(), owner);
  dispatcher.dispatch_sync(|| ()).unwrap();
  dispatcher.stop_event_loop().unwrap();
  ui.join().unwrap();
  assert!(bound.close().is_ok());
  drop(bound);
  assert!(observed.try_recv().is_err());
}
