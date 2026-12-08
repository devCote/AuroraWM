//! Native constant-alpha override. Do not overwrite per-pixel/colour-key
//! layered windows; their original rendering cannot be reconstructed safely.
use wm_common::InvokeCommand;
use wm_platform::{NativeWindowWindowsExt, OriginalTransparency, WindowRecovery};
use crate::{models::WindowContainer, traits::WindowGetters};

const GWL_EXSTYLE: i32 = -20;
const WS_EX_LAYERED: isize = 0x0008_0000;
const LWA_ALPHA: u32 = 2;

#[link(name = "user32")]
extern "system" {
  fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
  fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
  fn GetLayeredWindowAttributes(hwnd: isize, key: *mut u32, alpha: *mut u8, flags: *mut u32) -> i32;
  fn SetLayeredWindowAttributes(hwnd: isize, key: u32, alpha: u8, flags: u32) -> i32;
  fn RedrawWindow(hwnd: isize, rect: *const std::ffi::c_void, region: isize, flags: u32) -> i32;
}

pub(crate) fn next_opacity(current: u8, command: &InvokeCommand) -> u8 {
  match command {
    InvokeCommand::WmTransparencyIncrease => current.saturating_sub(5).max(40),
    InvokeCommand::WmTransparencyDecrease => current.saturating_add(5).min(100),
    InvokeCommand::WmTransparencyReset => 100,
    _ => current,
  }
}
pub(crate) fn alpha(percent: u8) -> u8 {
  ((u16::from(percent.min(100)) * 255 + 50) / 100) as u8
}

fn uniform_layer(hwnd: isize) -> Option<u8> {
  let (mut color, mut opacity, mut flags) = (0, 0, 0);
  let ok = unsafe { GetLayeredWindowAttributes(hwnd, &mut color, &mut opacity, &mut flags) };
  (ok != 0 && flags == LWA_ALPHA).then_some(opacity)
}

// Owner thread for the bar, WM state thread for managed applications.
// A zero return from SetWindowLongPtrW may be a valid previous value.
// Read back the style rather than interpreting that return as failure.
pub(crate) fn set_uniform_alpha(hwnd: isize, opacity: u8, remove_at_opaque: bool) -> bool {
  let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
  let layered = style & WS_EX_LAYERED != 0;
  if layered && uniform_layer(hwnd).is_none() { return false; }
  if opacity == 255 && remove_at_opaque {
    if layered {
      unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !WS_EX_LAYERED); }
      if unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_LAYERED != 0 { return false; }
      unsafe { RedrawWindow(hwnd, std::ptr::null(), 0, 0x0001 | 0x0004 | 0x0080 | 0x0400); }
    }
    return true;
  }
  if layered && uniform_layer(hwnd) == Some(opacity) { return true; }
  if !layered {
    unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED); }
    if unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_LAYERED == 0 { return false; }
  }
  if unsafe { SetLayeredWindowAttributes(hwnd, 0, opacity, LWA_ALPHA) } != 0 { return true; }
  if !layered { unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style); } }
  false
}

fn supports(record: &WindowRecovery) -> bool {
  matches!(record.transparency, Some(OriginalTransparency::NotLayered)
    | Some(OriginalTransparency::Attributes { flags: LWA_ALPHA, .. }))
}

pub(crate) fn apply_window(window: &WindowContainer, percent: u8) {
  let Some(record) = window.native_properties().recovery else { return; };
  if !supports(&record) || !record.same_generation(&window.native()) { return; }
  let remove = matches!(record.transparency, Some(OriginalTransparency::NotLayered));
  if !set_uniform_alpha(window.native().hwnd().0, alpha(percent), remove) {
    tracing::debug!(handle = record.handle, "Global opacity unsupported by window");
  }
}

pub(crate) fn restore_window(window: &WindowContainer, record: &WindowRecovery) {
  if !record.matches(&window.native()) { return; }
  let target = match record.transparency {
    Some(OriginalTransparency::NotLayered) => (255, true),
    Some(OriginalTransparency::Attributes { alpha, flags: LWA_ALPHA, .. }) => (alpha, false),
    _ => return,
  };
  if !set_uniform_alpha(window.native().hwnd().0, target.0, target.1) {
    tracing::warn!(handle = record.handle, "Unable to restore original window opacity");
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn appearance_opacity_steps_clamp_and_reset() {
    use InvokeCommand::*;
    assert_eq!(next_opacity(100, &WmTransparencyIncrease), 95);
    assert_eq!(next_opacity(40, &WmTransparencyIncrease), 40);
    assert_eq!(next_opacity(95, &WmTransparencyDecrease), 100);
    assert_eq!(next_opacity(40, &WmTransparencyReset), 100);
    assert_eq!(alpha(95), 242);
    assert_eq!(alpha(100), 255);
    assert_eq!(alpha(40), 102);
  }
}
