use std::{
  cell::{Cell, RefCell},
  collections::HashMap,
  panic::{catch_unwind, AssertUnwindSafe},
  rc::Rc,
  sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
  },
  thread::{self, ThreadId},
  time::Duration,
};

use windows::{
  core::w,
  Win32::{
    Foundation::{
      ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::{
      CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
      GetMessageW, PostMessageW, RegisterClassW, TranslateMessage,
      CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, MSG, WINDOW_EX_STYLE, WM_APP,
      WM_NCDESTROY, WM_NULL, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    },
  },
};

#[path = "dispatch_queue.rs"]
mod dispatch_queue;
#[path = "scoped_dispatch.rs"]
mod scoped_dispatch;

use crate::{Dispatcher, WndProcCallback};
use dispatch_queue::{DispatchQueue, Task};

// Private to our window class. Both message parameters are ignored.
const DISPATCH_WAKE: u32 = WM_APP + 1;

type Callbacks = Vec<(usize, Rc<WndProcCallback>)>;

struct WindowState {
  queue: Arc<DispatchQueue>,
  callbacks: RefCell<Rc<Callbacks>>,
  pumping: Cell<bool>,
}

thread_local! {
  static WINDOWS: RefCell<HashMap<isize, Rc<WindowState>>> = RefCell::default();
}

fn window_state(hwnd: isize) -> Option<Rc<WindowState>> {
  WINDOWS.with(|windows| windows.borrow().get(&hwnd).cloned())
}

#[derive(Clone)]
pub(crate) struct EventLoopSource {
  pub(crate) message_window_handle: isize,
  pub(crate) thread_id: ThreadId,
  queue: Arc<DispatchQueue>,
  next_callback_id: Arc<AtomicUsize>,
}

impl EventLoopSource {
  fn wake(&self) -> crate::Result<()> {
    unsafe {
      PostMessageW(
        HWND(self.message_window_handle),
        DISPATCH_WAKE,
        WPARAM(0),
        LPARAM(0),
      )
    }?;
    Ok(())
  }

  pub(crate) fn send_dispatch_async<F>(&self, f: F) -> crate::Result<()>
  where
    F: FnOnce() + Send + 'static,
  {
    self.queue.push_async(Box::new(f), || self.wake())
  }

  pub(crate) fn send_dispatch_sync<F, R>(&self, f: F) -> crate::Result<R>
  where
    F: FnOnce() -> R + Send,
    R: Send,
  {
    scoped_dispatch::dispatch(f, Duration::from_secs(5), |task| {
      self.queue.push(Task::Scoped(task), || self.wake())
    })
  }

  pub(crate) fn send_stop(&self) -> crate::Result<()> {
    self.queue.close(|| self.wake())
  }

  pub(crate) fn register_wndproc_callback(
    &self,
    callback: Box<WndProcCallback>,
  ) -> crate::Result<usize> {
    let id = self
      .next_callback_id
      .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
        id.checked_add(1)
      })
      .map_err(|_| {
        crate::Error::Platform("Callback IDs exhausted".into())
      })?;
    let hwnd = self.message_window_handle;
    self.send_dispatch_async(move || {
      if let Some(state) = window_state(hwnd) {
        Rc::make_mut(&mut *state.callbacks.borrow_mut())
          .push((id, Rc::from(callback)));
      }
    })?;
    Ok(id)
  }

  pub(crate) fn deregister_wndproc_callback(
    &self,
    id: usize,
  ) -> crate::Result<()> {
    let hwnd = self.message_window_handle;
    self.send_dispatch_async(move || {
      if let Some(state) = window_state(hwnd) {
        let removed = {
          let mut callbacks = state.callbacks.borrow_mut();
          callbacks
            .iter()
            .position(|(key, _)| *key == id)
            .map(|index| Rc::make_mut(&mut *callbacks).remove(index))
        };
        drop(removed);
      }
    })
  }
}

pub(crate) struct EventLoop {
  hwnd: HWND,
  state: Rc<WindowState>,
}

impl EventLoop {
  pub(crate) fn new() -> crate::Result<(Self, Dispatcher)> {
    let hwnd = Self::create_message_window()?;
    let stopped = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(DispatchQueue::new(stopped.clone()));
    let state = Rc::new(WindowState {
      queue: queue.clone(),
      callbacks: RefCell::default(),
      pumping: Cell::new(false),
    });
    WINDOWS
      .with(|windows| windows.borrow_mut().insert(hwnd.0, state.clone()));
    let source = EventLoopSource {
      message_window_handle: hwnd.0,
      thread_id: thread::current().id(),
      queue,
      next_callback_id: Arc::default(),
    };
    Ok((Self { hwnd, state }, Dispatcher::new(Some(source), stopped)))
  }

  pub(crate) fn run(self) -> crate::Result<()> {
    self.state.pumping.set(true);
    let mut msg = MSG::default();
    while !self.state.queue.is_closed() {
      match unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 {
        -1 => return Err(windows::core::Error::from_win32().into()),
        0 => break, // WM_QUIT, including a quit outside the dispatcher.
        _ => unsafe {
          TranslateMessage(&raw const msg);
          DispatchMessageW(&raw const msg);
        },
      }
    }
    self.destroy()
  }

  fn destroy(&self) -> crate::Result<()> {
    self.state.pumping.set(false);
    self.state.queue.finish_on_owner();
    if window_state(self.hwnd.0)
      .is_some_and(|state| Rc::ptr_eq(&state, &self.state))
    {
      unsafe { DestroyWindow(self.hwnd) }?;
    }
    Ok(())
  }

  fn create_message_window() -> crate::Result<HWND> {
    let class = w!("GlazeWM.Ultra.DispatchWindow");
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    let wnd_class = WNDCLASSW {
      hInstance: instance,
      lpszClassName: class,
      style: CS_HREDRAW | CS_VREDRAW,
      lpfnWndProc: Some(Self::window_proc),
      ..Default::default()
    };
    unsafe {
      if RegisterClassW(&raw const wnd_class) == 0 {
        let error = windows::core::Error::from_win32();
        if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
          return Err(error.into());
        }
      }
      let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        class,
        w!("MessageWindow"),
        WS_OVERLAPPEDWINDOW,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        None,
        None,
        instance,
        None,
      );
      if hwnd.0 == 0 {
        return Err(windows::core::Error::from_win32().into());
      }
      Ok(hwnd)
    }
  }

  unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
  ) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| {
      let state = window_state(hwnd.0)?;
      if msg == DISPATCH_WAKE {
        if let Some(task) = state.queue.take() {
          task.run();
        }
        return Some(LRESULT(0));
      }
      if msg == WM_NCDESTROY {
        WINDOWS.with(|windows| windows.borrow_mut().remove(&hwnd.0));
        // Destruction can reenter GetMessage while processing sent
        // messages. A harmless thread wake lets the pump see closure.
        if state.pumping.replace(false) {
          if let Err(err) =
            unsafe { PostMessageW(None, WM_NULL, WPARAM(0), LPARAM(0)) }
          {
            tracing::warn!(
              "Could not wake pump after native window destruction: {err}"
            );
          }
        }
        state.queue.finish_on_owner();
        return None;
      }
      if state.queue.is_closed() {
        return None;
      }
      // Copy only the Rc during message delivery. Registry writes use
      // copy-on-write if a nested message is walking the old snapshot.
      let callbacks = state.callbacks.borrow().clone();
      callbacks.iter().find_map(|(_, cb)| {
        cb(hwnd.0, msg, wparam.0, lparam.0).map(LRESULT)
      })
    }));
    match handled {
      Ok(Some(result)) => result,
      Ok(None) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
      Err(payload) => {
        // A custom panic payload or tracing subscriber can panic too.
        if let Err(second) = catch_unwind(AssertUnwindSafe(|| {
          drop(payload);
          tracing::error!("Panic in dispatcher window procedure");
        })) {
          std::mem::forget(second);
        }
        if msg == WM_NCDESTROY {
          unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        } else {
          LRESULT(0)
        }
      }
    }
  }
}

impl Drop for EventLoop {
  fn drop(&mut self) {
    if let Err(err) = self.destroy() {
      if window_state(self.hwnd.0)
        .is_some_and(|state| Rc::ptr_eq(&state, &self.state))
      {
        WINDOWS.with(|windows| windows.borrow_mut().remove(&self.hwnd.0));
      }
      tracing::warn!("Failed to destroy dispatcher window: {err}");
    }
  }
}

#[cfg(test)]
#[path = "a04_win32_tests.rs"]
mod a04_win32_tests;
