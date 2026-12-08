//! Private crash-recovery data shared by WM and Watcher. An HWND alone
//! is never authority to mutate a window after the WM has exited.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRecovery {
  pub handle: isize,
  pub pid: u32,
  pub thread: u32,
  pub created: u64,
  pub class_name: String,
  pub marker: u64,
  pub frame: crate::Rect,
  pub border: Option<u32>,
  pub corner: Option<u32>,
  pub title_bar: bool,
  pub transparency: Option<OriginalTransparency>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OriginalTransparency {
  NotLayered,
  Attributes { color: u32, alpha: u8, flags: u32 },
}

#[cfg(windows)]
mod win {
  use windows::{
    core::w,
    Win32::{
      Foundation::{CloseHandle, COLORREF, FILETIME, HANDLE, HWND},
      Graphics::Dwm::{
        DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR,
        DWMWA_CLOAKED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWINDOWATTRIBUTE,
      },
      System::{
        Com::{CoCreateInstance, CLSCTX_ALL},
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
      },
      UI::{Shell::{IVirtualDesktopManager, VirtualDesktopManager}, WindowsAndMessaging::{
        GetLayeredWindowAttributes, GetPropW, GetWindowLongPtrW,
        GetWindowThreadProcessId, RemovePropW, SetLayeredWindowAttributes,
        SetPropW, SetWindowLongPtrW, GWL_EXSTYLE,
        LAYERED_WINDOW_ATTRIBUTES_FLAGS, WS_DLGFRAME, WS_EX_LAYERED,
      }},
    },
  };

  use super::{OriginalTransparency, WindowRecovery};
  use crate::{NativeWindow, NativeWindowWindowsExt};

  const PROPERTY: windows::core::PCWSTR =
    w!("GlazeWM.Ultra.Watcher.Generation.v2");

  pub(crate) fn generation(handle: isize) -> Option<u64> {
    let value = unsafe { GetPropW(HWND(handle), PROPERTY) }.0;
    (value != 0).then_some(value as u64)
  }

  // A separate HWND property records only cloaks requested by this WM
  // generation. Set it before the COM mutation so a crash cannot leave
  // an unrecorded cloak. Never treat an arbitrary shell cloak as ours.
  const CLOAK_PROPERTY: windows::core::PCWSTR =
    w!("GlazeWM.Ultra.Watcher.CloakOwner.v1");

  fn owns_cloak(hwnd: HWND, marker: u64) -> bool {
    marker != 0 && unsafe { GetPropW(hwnd, CLOAK_PROPERTY) }.0 as u64 == marker
      && generation(hwnd.0) == Some(marker)
  }

  pub(crate) fn prepare_cloak(hwnd: HWND) -> crate::Result<()> {
    let Some(marker) = generation(hwnd.0) else { return Ok(()); };
    if owns_cloak(hwnd, marker) { return Ok(()); }
    match dwm_get(hwnd, DWMWA_CLOAKED) {
      Some(0) => {
        unsafe { SetPropW(hwnd, CLOAK_PROPERTY, HANDLE(marker as isize)) }?;
        if !owns_cloak(hwnd, marker) {
          return Err(crate::Error::Platform("Cloak owner generation changed".into()));
        }
      }
      Some(_) => {
        // The window was already hidden by an independent owner. Do not
        // claim its cloak or overwrite it through the shell interface.
        return Err(crate::Error::Platform("Window already independently cloaked".into()));
      }
      None => return Err(crate::Error::Platform("Cannot read original cloak state".into())),
    }
    Ok(())
  }

  pub(crate) fn release_cloak_if_clear(hwnd: HWND) {
    if let Some(marker) = generation(hwnd.0) {
      if owns_cloak(hwnd, marker) && dwm_get(hwnd, DWMWA_CLOAKED) == Some(0) {
        let _ = unsafe { RemovePropW(hwnd, CLOAK_PROPERTY) };
      }
    }
  }

  fn on_current_desktop(hwnd: HWND) -> Option<bool> {
    // Initialize the same STA cache used by the existing shell operations;
    // the temporary interface is released before the explicit COM teardown.
    crate::platform_impl::com::COM_INIT.with(|slot| {
      let mut cache = slot.borrow_mut();
      let _ = cache.get_or_insert_with(Default::default);
      let manager: IVirtualDesktopManager = unsafe {
        CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL)
      }.ok()?;
      unsafe { manager.IsWindowOnCurrentVirtualDesktop(hwnd) }
        .ok().map(|value| value.as_bool())
    })
  }

  fn identity(hwnd: HWND) -> Option<(u32, u32, u64)> {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || thread == 0 {
      return None;
    }
    let process = unsafe {
      OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
    }
    .ok()?;
    let (mut created, mut exited, mut kernel, mut user) = (
      FILETIME::default(),
      FILETIME::default(),
      FILETIME::default(),
      FILETIME::default(),
    );
    let result = unsafe {
      GetProcessTimes(
        process,
        &mut created,
        &mut exited,
        &mut kernel,
        &mut user,
      )
    };
    let _ = unsafe { CloseHandle(process) };
    result.ok()?;
    let mut check_pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut check_pid)) }
      != thread
      || check_pid != pid
    {
      return None;
    }
    Some((
      pid,
      thread,
      u64::from(created.dwLowDateTime)
        | (u64::from(created.dwHighDateTime) << 32),
    ))
  }

  fn dwm_get(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE) -> Option<u32> {
    let mut value = 0u32;
    unsafe {
      DwmGetWindowAttribute(
        hwnd,
        attribute,
        std::ptr::from_mut(&mut value).cast(),
        4,
      )
    }
    .ok()?;
    Some(value)
  }

  fn dwm_set(
    hwnd: HWND,
    attribute: DWMWINDOWATTRIBUTE,
    value: u32,
  ) -> bool {
    unsafe {
      DwmSetWindowAttribute(
        hwnd,
        attribute,
        std::ptr::from_ref(&value).cast(),
        4,
      )
    }
    .is_ok()
  }

  impl WindowRecovery {
    /// Capture before any WM rules/effects. Only the WM stamps a new
    /// generation. Watcher never stamps an unknown window.
    pub fn capture(window: &NativeWindow, marker: u64) -> Option<Self> {
      let hwnd = window.hwnd();
      let marker = (marker as usize | 1) as isize;
      let (pid, thread, created) = identity(hwnd)?;
      let class_name = window.class_name().ok()?;
      let frame = window.frame_with_shadows().ok()?;
      let transparency = if window.has_window_style_ex(WS_EX_LAYERED) {
        let (mut color, mut alpha, mut flags) = (
          COLORREF::default(),
          0u8,
          LAYERED_WINDOW_ATTRIBUTES_FLAGS::default(),
        );
        unsafe {
          GetLayeredWindowAttributes(
            hwnd,
            Some(&mut color),
            Some(&mut alpha),
            Some(&mut flags),
          )
        }
        .ok()
        .map(|()| OriginalTransparency::Attributes {
          color: color.0,
          alpha,
          flags: flags.0,
        })
      } else {
        Some(OriginalTransparency::NotLayered)
      };
      let record = Self {
        handle: hwnd.0,
        pid,
        thread,
        created,
        class_name,
        marker: marker as u64,
        frame,
        border: dwm_get(hwnd, DWMWA_BORDER_COLOR),
        corner: dwm_get(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE),
        title_bar: window.has_window_style(WS_DLGFRAME),
        transparency,
      };
      if identity(hwnd)? != (pid, thread, created) {
        return None;
      }
      unsafe { SetPropW(hwnd, PROPERTY, HANDLE(marker)) }.ok()?;
      record.matches(window).then_some(record)
    }

    /// Generation and process lifetime checks mitigate handle reuse. They
    /// are not an atomic Win32 transaction or an authentication boundary.
    pub fn matches(&self, window: &NativeWindow) -> bool {
      self.marker != 0
        && window.hwnd().0 == self.handle
        && unsafe { GetPropW(window.hwnd(), PROPERTY) }.0 as u64
          == self.marker
        && identity(window.hwnd())
          == Some((self.pid, self.thread, self.created))
        && window
          .class_name()
          .is_ok_and(|name| name == self.class_name)
        && unsafe { GetPropW(window.hwnd(), PROPERTY) }.0 as u64
          == self.marker
    }

    /// Cheap check for deferred visual updates created by this WM.
    /// Full process identity is still required for crash restoration.
    pub fn same_generation(&self, window: &NativeWindow) -> bool {
      window.hwnd().0 == self.handle
        && generation(self.handle) == Some(self.marker)
    }

    /// Retire a managed generation without changing the application's
    /// state.
    #[must_use]
    pub fn retire(&self, window: &NativeWindow) -> bool {
      if !self.matches(window) {
        return false;
      }
      release_cloak_if_clear(window.hwnd());
      let Ok(removed) = (unsafe { RemovePropW(window.hwnd(), PROPERTY) })
      else {
        return false;
      };
      removed.0 as u64 == self.marker
        && generation(self.handle) != Some(self.marker)
    }

    /// Best effort restoration. Unsupported/uncaptured attributes are not
    /// overwritten with fabricated defaults. Each mutation rechecks
    /// identity.
    pub fn restore(
      &self,
      window: &NativeWindow,
      frame: Option<&crate::Rect>,
    ) -> bool {
      let guarded = |operation: &str, f: &mut dyn FnMut() -> bool| {
        tracing::debug!(handle = self.handle, operation, "Recovery operation begin");
        let ok = self.matches(window) && f();
        tracing::debug!(handle = self.handle, operation, ok, "Recovery operation end");
        ok
      };
      if !self.matches(window) {
        return false;
      }
      let hwnd = window.hwnd();
      let mut ok = true;
      if let Some(frame) = frame {
        if matches!(window.is_minimized(), Ok(false))
          && matches!(window.is_maximized(), Ok(false))
        {
          ok &= guarded("frame", &mut || window.set_frame(frame).is_ok());
        }
      }
      // A shell cloak can be produced by our own IApplicationView call.
      // Only reverse a cloak owned by this generation, and only on the
      // current native Windows desktop. Never clear inherited/unknown bits.
      let flags = dwm_get(hwnd, DWMWA_CLOAKED);
      let owned = owns_cloak(hwnd, self.marker);
      tracing::debug!(handle = self.handle, ?flags, owned, "Recovery cloak before");
      if !window.is_visible().unwrap_or(false) {
        if flags.is_some_and(|f| f != 0 && f & !3 == 0) && owned {
          let current = on_current_desktop(hwnd);
          tracing::debug!(handle = self.handle, ?current, "Recovery native desktop");
          if current == Some(true) {
            ok &= guarded("uncloak_owned", &mut || {
              owns_cloak(hwnd, self.marker) && window.set_cloaked(false).is_ok()
            });
            // Shell updates may arrive asynchronously. Bound the wait to
            // 200 ms, only in the uncommon recovery path, never idle WM.
            for _ in 0..10 {
              if !self.matches(window) || dwm_get(hwnd, DWMWA_CLOAKED) == Some(0) {
                break;
              }
              std::thread::sleep(std::time::Duration::from_millis(20));
            }
          }
        }
        if dwm_get(hwnd, DWMWA_CLOAKED) == Some(0) {
          if !window.is_visible().unwrap_or(false) {
            ok &= guarded("show", &mut || window.show().is_ok());
          }
        } else {
          ok = false;
        }
      }
      tracing::debug!(handle = self.handle, flags = ?dwm_get(hwnd, DWMWA_CLOAKED), "Recovery cloak after");
      ok &= guarded("taskbar", &mut || window.set_taskbar_visibility(true).is_ok());
      if let Some(border) = self.border {
        ok &= guarded("border", &mut || dwm_set(hwnd, DWMWA_BORDER_COLOR, border));
      }
      if let Some(corner) = self.corner {
        ok &= guarded("corner", &mut || {
          dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, corner)
        });
      }
      ok &= guarded("title_bar", &mut || {
        window.set_title_bar_visibility(self.title_bar).is_ok()
      });
      match self.transparency {
        Some(OriginalTransparency::NotLayered) => {
          ok &= guarded("remove_layered", &mut || {
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
            if style & WS_EX_LAYERED.0 as isize == 0 {
              return true;
            }
            unsafe {
              SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                style & !(WS_EX_LAYERED.0 as isize),
              );
            }
            !window.has_window_style_ex(WS_EX_LAYERED)
          });
        }
        Some(OriginalTransparency::Attributes {
          color,
          alpha,
          flags,
        }) => {
          ok &= guarded("layered_attributes", &mut || {
            window.add_window_style_ex(WS_EX_LAYERED);
            unsafe {
              SetLayeredWindowAttributes(
                hwnd,
                COLORREF(color),
                alpha,
                LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags),
              )
            }
            .is_ok()
          });
        }
        None => {}
      }
      ok
    }
  }
}

#[cfg(windows)]
pub(crate) use win::{generation, prepare_cloak, release_cloak_if_clear};
