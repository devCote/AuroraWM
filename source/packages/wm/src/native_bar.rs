//! Opt-in Windows primary-monitor bar. Dedicated Win32 message thread, no
//! web engine. No native calls on the WM state thread; only small
//! immutable display snapshots.
#![allow(non_snake_case, dead_code)]
use std::{
  cell::RefCell,
  ffi::c_void,
  sync::{mpsc, Arc, Mutex},
  thread,
  time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use wm_common::TilingDirection;

use crate::{
  traits::{CommonGetters, TilingDirectionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};
#[path = "native_audio.rs"]
mod audio;
#[path = "native_popup.rs"]
mod dark_popup;
#[path = "native_media.rs"]
mod native_media;
#[path = "native_network.rs"]
mod native_network;
#[path = "native_tray.rs"]
mod native_tray;
#[path = "native_vector.rs"]
mod vector;

// Synchronous crash breadcrumbs: only enabled by diagnostic launcher.
pub(crate) fn trace(message: &str) {
  use std::io::Write;
  if let Some(path) = std::env::var_os("GLAZE_ULTRA_TRACE") {
    if let Ok(mut file) = std::fs::OpenOptions::new()
      .create(true)
      .append(true)
      .open(path)
    {
      let _ = writeln!(
        file,
        "{:?} {:?} {}",
        SystemTime::now(),
        thread::current().id(),
        message
      );
      let _ = file.flush();
    }
  }
}
fn once_trace(bit: u32, message: &str) {
  use std::sync::atomic::{AtomicU64, Ordering};
  static SEEN: AtomicU64 = AtomicU64::new(0);
  if SEEN.fetch_or(1u64 << bit, Ordering::Relaxed) & (1u64 << bit) == 0 {
    trace(message);
  }
}
fn stage() -> &'static str {
  static STAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
  STAGE
    .get_or_init(|| {
      std::env::var("GLAZE_ULTRA_STAGE").unwrap_or_else(|_| "full".into())
    })
    .as_str()
}

#[derive(Clone, Default, PartialEq)]
struct Snapshot {
  workspaces: Vec<String>,
  active: String,
  title: String,
  app: String,
  hwnd: H,
  direction: String,
  mode: String,
  saved: Option<Instant>,
}
#[derive(Default)]
struct Shared {
  snapshot: Snapshot,
  click: Option<String>,
  closing: bool,
  hwnd: H,
  hidden: bool,
  opacity: Option<u8>,
  layout_changed: Option<bool>,
}
impl Shared {
  fn publish_window(&mut self, hwnd: H) -> bool {
    if self.closing {
      return false;
    }
    self.hwnd = hwnd;
    true
  }
}
pub struct NativeBar {
  shared: Arc<Mutex<Shared>>,
  ready: Option<mpsc::Receiver<Result<H, String>>>,
  started: Instant,
  thread: Option<thread::JoinHandle<()>>,
}
impl NativeBar {
  // The existing owner thread initializes AppBar independently. Never
  // wait for its shell calls on the WM state thread during startup.
  pub fn start(config_yaml: &str) -> anyhow::Result<Self> {
    let selected = BarTheme::parse(config_yaml).unwrap_or_else(|err| {
      tracing::warn!("Invalid native_bar configuration; using defaults: {err:#}");
      BarTheme::default()
    });
    anyhow::ensure!(BAR_THEME.set(selected).is_ok(), "Native bar theme already initialized");
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (tx, rx) = mpsc::sync_channel(1);
    let data = shared.clone();
    let thread = thread::Builder::new()
      .name("native-bar".into())
      .spawn(move || unsafe { run(data, tx) })?;
    Ok(Self {
      shared,
      ready: Some(rx),
      started: Instant::now(),
      thread: Some(thread),
    })
  }
  // Checked by the existing bar tick. A readiness event is consumed
  // exactly once; a slow shell does not block WM or its IPC.
  pub fn poll_ready(&mut self) -> Option<Result<(), String>> {
    if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
      return Some(Err("Bar owner exited".into()));
    }
    let result = match self.ready.as_ref()?.try_recv() {
      Ok(result) => result.map(|_| ()),
      Err(mpsc::TryRecvError::Empty)
        if self.started.elapsed() < Duration::from_secs(8) =>
      {
        return None
      }
      Err(mpsc::TryRecvError::Empty) => {
        Err("Bar startup timed out".into())
      }
      Err(mpsc::TryRecvError::Disconnected) => {
        Err("Bar owner disconnected".into())
      }
    };
    self.ready = None;
    Some(result)
  }
  pub(crate) fn request_stop(&self) {
    let mut shared = self
      .shared
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if shared.closing {
      return;
    }
    shared.closing = true;
    if shared.hwnd != 0
      && unsafe { PostMessageW(shared.hwnd, WM_CLOSE, 0, 0) } == 0
    {
      tracing::warn!("Unable to post Aurora close message");
    }
  }
  // Only used during WM shutdown. Never join a still-running native
  // owner without a deadline: a vendor or shell call may be blocked.
  pub fn shutdown(mut self) -> bool {
    self.request_stop();
    let deadline = Instant::now() + Duration::from_millis(500);
    if let Some(t) = self.thread.take() {
      while !t.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
      }
      if t.is_finished() {
        return t.join().is_ok();
      }
      tracing::warn!("Aurora owner did not stop within shutdown budget");
      return false;
    }
    true
  }
  pub fn update(&self, state: &WmState, config: &UserConfig) {
    let focused = state.focused_container();
    let workspace = focused.as_ref().and_then(|c| c.workspace());
    let active = workspace
      .as_ref()
      .map(|w| w.config().name)
      .unwrap_or_default();
    let direction = focused
      .as_ref()
      .and_then(|c| c.parent())
      .and_then(|p| p.as_direction_container().ok())
      .map(|p| p.tiling_direction())
      .or_else(|| workspace.as_ref().map(|w| w.tiling_direction()));
    let props = focused
      .as_ref()
      .and_then(|c| c.as_window_container().ok())
      .map(|w| w.native_properties());
    let title =
      props.as_ref().map(|p| p.title.clone()).unwrap_or_default();
    let app = props
      .as_ref()
      .map(|p| p.process_name.clone())
      .unwrap_or_default();
    let hwnd = focused
      .as_ref()
      .and_then(|c| c.as_window_container().ok())
      .map(|w| w.native().id().0)
      .unwrap_or(0);
    // Show actual populated workspaces and the active workspace, in config
    // order.
    let visible: std::collections::HashSet<String> = state
      .workspaces()
      .iter()
      .filter(|w| w.has_children() || w.is_displayed())
      .map(|w| w.config().name)
      .collect();
    let snapshot = Snapshot {
      workspaces: config
        .value
        .workspaces
        .iter()
        .filter(|w| visible.contains(&w.name) || w.name == active)
        .map(|w| w.name.clone())
        .collect(),
      active,
      title,
      app,
      hwnd,
      direction: match direction {
        Some(TilingDirection::Horizontal) => "↔",
        Some(TilingDirection::Vertical) => "↕",
        None => "",
      }
      .into(),
      mode: if state.is_paused {
        "Paused".into()
      } else {
        state
          .binding_modes
          .iter()
          .map(|m| {
            m.display_name.clone().unwrap_or_else(|| m.name.clone())
          })
          .collect::<Vec<_>>()
          .join(" · ")
      },
      saved: state.native_session.last_manual(),
    };
    if let Ok(mut sh) = self.shared.lock() {
      if sh.snapshot != snapshot {
        sh.snapshot = snapshot;
      }
      if sh.hidden != state.bar_hidden || sh.opacity != state.global_opacity {
        sh.hidden = state.bar_hidden;
        sh.opacity = state.global_opacity;
        if sh.hwnd != 0 && !sh.closing {
          unsafe { PostMessageW(sh.hwnd, APPEARANCE_MESSAGE, 0, 0); }
        }
      }
    }
  }
  pub fn take_layout_changed(&self) -> Option<bool> {
    self.shared.lock().ok()?.layout_changed.take()
  }
  pub fn take_click(&self) -> Option<String> {
    self.shared.lock().ok()?.click.take()
  }
}
impl Drop for NativeBar {
  fn drop(&mut self) {
    self.request_stop();
    // On startup failure, do not delay the WM with a blocked shell.
    if let Some(t) = self.thread.take() {
      if t.is_finished() {
        let _ = t.join();
      }
    }
  }
}

type H = isize;
const WM_PAINT: u32 = 0x000f;
const WM_CLOSE: u32 = 0x0010;
const WM_DESTROY: u32 = 2;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const WM_DISPLAYCHANGE: u32 = 0x007e;
const APPBAR_CALLBACK: u32 = 0x8001;
const APPEARANCE_MESSAGE: u32 = 0x8002;
const SLIDE_TIMER: usize = 3;


#[derive(Clone, Copy)]
struct Slide { from: i32, to: i32, started: Instant }
fn slide_offset(from: i32, to: i32, progress: f64) -> i32 {
  let t = progress.clamp(0.0, 1.0);
  let eased = t * t * (3.0 - 2.0 * t);
  (f64::from(from) + f64::from(to - from) * eased).round() as i32
}
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
struct Rect {
  left: i32,
  top: i32,
  right: i32,
  bottom: i32,
}
#[repr(C)]
struct Msg {
  hwnd: H,
  message: u32,
  wparam: usize,
  lparam: isize,
  time: u32,
  x: i32,
  y: i32,
  private: u32,
}
#[repr(C)]
struct Paint {
  hdc: H,
  erase: i32,
  rect: Rect,
  restore: i32,
  update: i32,
  reserved: [u8; 32],
}
#[repr(C)]
struct WndClass {
  style: u32,
  proc: Option<unsafe extern "system" fn(H, u32, usize, isize) -> isize>,
  cls_extra: i32,
  wnd_extra: i32,
  instance: H,
  icon: H,
  cursor: H,
  brush: H,
  menu: *const u16,
  name: *const u16,
}
#[repr(C)]
struct AppBar {
  size: u32,
  hwnd: H,
  callback: u32,
  edge: u32,
  rect: Rect,
  param: isize,
}
#[repr(C)]
#[derive(Default)]
struct LocalTime {
  year: u16,
  month: u16,
  day_of_week: u16,
  day: u16,
  hour: u16,
  minute: u16,
  second: u16,
  millis: u16,
}
#[link(name = "user32")]
extern "system" {
  fn LoadCursorW(instance: H, name: *const u16) -> H;
  fn RegisterClassW(c: *const WndClass) -> u16;
  fn UnregisterClassW(name: *const u16, instance: H) -> i32;
  fn CreateWindowExW(
    ex: u32,
    class: *const u16,
    title: *const u16,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent: H,
    menu: H,
    instance: H,
    param: *mut c_void,
  ) -> H;
  fn DefWindowProcW(h: H, m: u32, w: usize, l: isize) -> isize;
  fn DestroyWindow(h: H) -> i32;
  fn PostQuitMessage(code: i32);
  fn IsWindow(h: H) -> i32;
  fn GetMessageW(msg: *mut Msg, h: H, min: u32, max: u32) -> i32;
  fn TranslateMessage(msg: *const Msg) -> i32;
  fn DispatchMessageW(msg: *const Msg) -> isize;
  fn PostMessageW(h: H, m: u32, w: usize, l: isize) -> i32;
  fn SetWindowPos(
    h: H,
    after: H,
    x: i32,
    y: i32,
    w: i32,
    height: i32,
    flags: u32,
  ) -> i32;
  fn ShowWindow(h: H, cmd: i32) -> i32;
  fn SetWindowRgn(h: H, r: H, redraw: i32) -> i32;
  fn GetWindowLongPtrW(h: H, index: i32) -> isize;
  fn SetWindowLongPtrW(h: H, index: i32, value: isize) -> isize;
  fn SetLayeredWindowAttributes(h: H, key: u32, alpha: u8, flags: u32) -> i32;
  fn GetClientRect(h: H, r: *mut Rect) -> i32;
  fn GetSystemMetrics(index: i32) -> i32;
  fn SetTimer(
    h: H,
    id: usize,
    ms: u32,
    proc: Option<unsafe extern "system" fn(H, u32, usize, u32)>,
  ) -> usize;
  fn KillTimer(h: H, id: usize) -> i32;
  fn InvalidateRect(h: H, r: *const Rect, erase: i32) -> i32;
  fn BeginPaint(h: H, p: *mut Paint) -> H;
  fn EndPaint(h: H, p: *const Paint) -> i32;
  fn FillRect(hdc: H, r: *const Rect, brush: H) -> i32;
  fn DrawTextW(
    hdc: H,
    text: *const u16,
    len: i32,
    rect: *mut Rect,
    format: u32,
  ) -> i32;
  fn GetForegroundWindow() -> H;
  fn SetForegroundWindow(h: H) -> i32;
  fn GetWindowRect(h: H, r: *mut Rect) -> i32;
  fn LockWorkStation() -> i32;
  fn GetWindowThreadProcessId(h: H, p: *mut u32) -> u32;
  fn GetKeyboardLayout(thread: u32) -> H;
  fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
  fn GetDpiForWindow(h: H) -> u32;
  fn SetThreadDpiAwarenessContext(context: H) -> H;
}
#[link(name = "gdi32")]
extern "system" {
  fn CreateSolidBrush(color: u32) -> H;
  fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> H;
  fn DeleteObject(h: H) -> i32;
  fn SelectObject(dc: H, obj: H) -> H;
  fn SetBkMode(dc: H, mode: i32) -> i32;
  fn SetTextColor(dc: H, c: u32) -> u32;
  fn CreateFontW(
    h: i32,
    w: i32,
    esc: i32,
    orientation: i32,
    weight: i32,
    italic: u32,
    underline: u32,
    strike: u32,
    charset: u32,
    out: u32,
    clip: u32,
    quality: u32,
    pitch: u32,
    face: *const u16,
  ) -> H;
  fn CreateCompatibleDC(dc: H) -> H;
  fn CreateCompatibleBitmap(dc: H, w: i32, h: i32) -> H;
  fn DeleteDC(dc: H) -> i32;
  fn BitBlt(
    dst: H,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    src: H,
    sx: i32,
    sy: i32,
    rop: u32,
  ) -> i32;
  fn GetTextExtentPoint32W(
    dc: H,
    s: *const u16,
    n: i32,
    size: *mut Size,
  ) -> i32;
  fn GetTextFaceW(dc: H, count: i32, name: *mut u16) -> i32;
}
#[link(name = "shell32")]
extern "system" {
  fn SHAppBarMessage(msg: u32, data: *mut AppBar) -> usize;
  fn ShellExecuteW(
    h: H,
    operation: *const u16,
    file: *const u16,
    args: *const u16,
    dir: *const u16,
    show: i32,
  ) -> H;
}
#[link(name = "powrprof")]
extern "system" {
  fn SetSuspendState(hibernate: u8, force: u8, disable_wake: u8) -> u8;
}
#[link(name = "kernel32")]
extern "system" {
  fn GetModuleHandleW(name: *const u16) -> H;
  fn GetLocalTime(t: *mut LocalTime);
  fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> H;
  fn MapViewOfFile(
    h: H,
    access: u32,
    high: u32,
    low: u32,
    size: usize,
  ) -> *const u8;
  fn UnmapViewOfFile(p: *const u8) -> i32;
  fn CloseHandle(h: H) -> i32;
}
fn wide(s: &str) -> Vec<u16> {
  s.encode_utf16().chain(Some(0)).collect()
}
fn rgb(r: u8, g: u8, b: u8) -> u32 {
  r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}
// COLORREF values are BGR, not HTML RGB.
const BG: u32 = 0x1d1613;
const FG: u32 = 0xf6f0ee;
const MUTED: u32 = 0xaa968f;
const GREEN: u32 = 0xf9e867;
const BORDER: u32 = 0x362823;
const DIVIDER: u32 = 0x3a2b26;
const DARK_TEXT: u32 = 0x282006;
const COLOR_KEY: u32 = 0x0c0807; // reserved solely for the transparent
                                 // space between islands
const WARM: u32 = 0x71b9f5;

// Parsed once at startup. Both renderers and the alpha canvas use the same
// immutable theme. The reserved chroma key is NOT a user-visible colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BarTheme {
  background: u32,
  island_background: u32,
  island_border: u32,
  text_color: u32,
  accent_color: u32,
  height: i32,
  animation_duration_ms: u64,
}
impl Default for BarTheme {
  fn default() -> Self {
    Self { background: COLOR_KEY, island_background: BG,
      island_border: BORDER, text_color: FG, accent_color: GREEN,
      height: BAR_H, animation_duration_ms: 180 }
  }
}
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct BarConfigRoot { native_bar: RawBarTheme }
#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawBarTheme {
  background: Option<String>,
  island_background: Option<String>,
  island_border: Option<String>,
  text_color: Option<String>,
  accent_color: Option<String>,
  height: Option<i32>,
  animation_duration_ms: Option<u64>,
}
fn parse_bar_color(value: &str) -> anyhow::Result<u32> {
  let digits = value.strip_prefix('#').unwrap_or("");
  anyhow::ensure!(digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()),
    "expected quoted #RRGGBB colour: {value}");
  let v = u32::from_str_radix(digits, 16)?;
  Ok(rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}
impl BarTheme {
  fn parse(yaml: &str) -> anyhow::Result<Self> {
    let raw = serde_yaml::from_str::<BarConfigRoot>(yaml)?.native_bar;
    let mut t = Self::default();
    for (key, value, target) in [
      ("background", raw.background, &mut t.background),
      ("island_background", raw.island_background, &mut t.island_background),
      ("island_border", raw.island_border, &mut t.island_border),
      ("text_color", raw.text_color, &mut t.text_color),
      ("accent_color", raw.accent_color, &mut t.accent_color),
    ] {
      if let Some(value) = value {
        let c = parse_bar_color(&value)?;
        anyhow::ensure!(key == "background" || c != COLOR_KEY,
          "native_bar.{key} uses the reserved transparent colour #07080C");
        *target = c;
      }
    }
    if let Some(h) = raw.height {
      anyhow::ensure!((44..=100).contains(&h), "native_bar.height must be 44..100");
      t.height = h;
    }
    if let Some(ms) = raw.animation_duration_ms {
      anyhow::ensure!((50..=1000).contains(&ms), "native_bar.animation_duration_ms must be 50..1000");
      t.animation_duration_ms = ms;
    }
    Ok(t)
  }
  fn foreground_clear(self, alpha: u8) -> u32 {
    if alpha == 255 { self.background } else { COLOR_KEY }
  }
}
static BAR_THEME: std::sync::OnceLock<BarTheme> = std::sync::OnceLock::new();
fn theme() -> &'static BarTheme { BAR_THEME.get_or_init(BarTheme::default) }

fn load_color(v: Option<f64>) -> u32 {
  match v {
    Some(n) if n >= 90. => 0x8571fb,
    Some(n) if n >= 50. => WARM,
    Some(n) if n >= 25. => 0x71d3f5,
    Some(_) => theme().accent_color,
    None => MUTED,
  }
}
fn decode_frame(
  data: &[u8; 80],
  after: i32,
  now: i64,
) -> [Option<f64>; 7] {
  let seq = i32::from_le_bytes(data[0..4].try_into().unwrap());
  let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
  let stamp = i64::from_le_bytes(data[8..16].try_into().unwrap());
  let mask = u32::from_le_bytes(data[16..20].try_into().unwrap());
  if seq & 1 != 0
    || seq != after
    || version != 1
    || !(-1000..=2500).contains(&now.saturating_sub(stamp))
  {
    return [None; 7];
  }
  std::array::from_fn(|i| {
    let v =
      f64::from_le_bytes(data[24 + i * 8..32 + i * 8].try_into().unwrap());
    (mask & (1 << i) != 0 && v.is_finite()).then_some(v)
  })
}
unsafe fn read_sensors() -> [Option<f64>; 7] {
  let handle =
    OpenFileMappingW(4, 0, wide("Local\\YasbHardwareSensorsV1").as_ptr());
  if handle == 0 {
    return [None; 7];
  }
  let ptr = MapViewOfFile(handle, 4, 0, 0, 80);
  let mut result = [None; 7];
  if !ptr.is_null() {
    for _ in 0..3 {
      let before = std::ptr::read_volatile(ptr.cast::<i32>());
      if before & 1 != 0 {
        continue;
      }
      std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
      let mut frame = [0u8; 80];
      for (i, b) in frame.iter_mut().enumerate() {
        *b = std::ptr::read_volatile(ptr.add(i));
      }
      std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
      let after = std::ptr::read_volatile(ptr.cast::<i32>());
      if before != after {
        continue;
      }
      let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
      result = decode_frame(&frame, after, now);
      break;
    }
    UnmapViewOfFile(ptr);
  }
  CloseHandle(handle);
  result
}
#[repr(C)]
#[derive(Default)]
struct FileTime {
  low: u32,
  high: u32,
}
impl FileTime {
  fn ticks(&self) -> u64 {
    u64::from(self.low) | (u64::from(self.high) << 32)
  }
}
#[repr(C)]
#[derive(Default)]
struct MemStatus {
  length: u32,
  load: u32,
  total_phys: u64,
  avail_phys: u64,
  total_page: u64,
  avail_page: u64,
  total_virtual: u64,
  avail_virtual: u64,
  avail_extended: u64,
}
#[link(name = "kernel32")]
extern "system" {
  fn GetSystemTimes(
    idle: *mut FileTime,
    kernel: *mut FileTime,
    user: *mut FileTime,
  ) -> i32;
  fn GlobalMemoryStatusEx(mem: *mut MemStatus) -> i32;
  fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
  fn LoadLibraryExW(path: *const u16, file: H, flags: u32) -> H;
  fn GetProcAddress(module: H, name: *const u8) -> *const c_void;
  fn FreeLibrary(module: H) -> i32;
}
fn cpu_delta(old: [u64; 3], new: [u64; 3]) -> Option<f64> {
  let idle = new[0].checked_sub(old[0])?;
  let total = new[1]
    .checked_sub(old[1])?
    .checked_add(new[2].checked_sub(old[2])?)?;
  if total == 0 {
    return None;
  }
  Some(
    (100. * (total.saturating_sub(idle) as f64) / (total as f64))
      .clamp(0., 100.),
  )
}
#[repr(C)]
#[derive(Default)]
struct NvUtil {
  gpu: u32,
  memory: u32,
}
#[repr(C)]
#[derive(Default)]
struct NvMem {
  total: u64,
  free: u64,
  used: u64,
}
type NvInit = unsafe extern "C" fn() -> i32;
type NvHandle = unsafe extern "C" fn(u32, *mut H) -> i32;
type NvGetUtil = unsafe extern "C" fn(H, *mut NvUtil) -> i32;
type NvGetMem = unsafe extern "C" fn(H, *mut NvMem) -> i32;
type NvGetTemp = unsafe extern "C" fn(H, u32, *mut u32) -> i32;
struct Nvml {
  module: H,
  device: H,
  shutdown: NvInit,
  util: NvGetUtil,
  mem: NvGetMem,
  temp: NvGetTemp,
}
impl Nvml {
  unsafe fn open() -> Option<Self> {
    let mut buf = [0u16; 1024];
    let n = GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32);
    let mut paths = Vec::new();
    if n > 0 && (n as usize) < buf.len() {
      paths.push(format!(
        "{}\\nvml.dll",
        String::from_utf16_lossy(&buf[..n as usize])
      ));
    }
    if let Ok(p) = std::env::var("ProgramFiles") {
      paths.push(format!("{p}\\NVIDIA Corporation\\NVSMI\\nvml.dll"));
    }
    let module = paths.iter().find_map(|p| {
      let h = LoadLibraryExW(wide(p).as_ptr(), 0, 0x100 | 0x1000);
      (h != 0).then_some(h)
    })?;
    let load = |name: &[u8]| GetProcAddress(module, name.as_ptr());
    let ptrs = [
      load(b"nvmlInit_v2\0"),
      load(b"nvmlShutdown\0"),
      load(b"nvmlDeviceGetHandleByIndex_v2\0"),
      load(b"nvmlDeviceGetUtilizationRates\0"),
      load(b"nvmlDeviceGetMemoryInfo\0"),
      load(b"nvmlDeviceGetTemperature\0"),
    ];
    if ptrs.iter().any(|p| p.is_null()) {
      FreeLibrary(module);
      return None;
    }
    let init: NvInit = std::mem::transmute(ptrs[0]);
    let shutdown: NvInit = std::mem::transmute(ptrs[1]);
    let handle: NvHandle = std::mem::transmute(ptrs[2]);
    if init() != 0 {
      FreeLibrary(module);
      return None;
    }
    let mut device = 0;
    if handle(0, &mut device) != 0 || device == 0 {
      shutdown();
      FreeLibrary(module);
      return None;
    }
    Some(Self {
      module,
      device,
      shutdown,
      util: std::mem::transmute(ptrs[3]),
      mem: std::mem::transmute(ptrs[4]),
      temp: std::mem::transmute(ptrs[5]),
    })
  }
  unsafe fn read(&self, vals: &mut [Option<f64>; 7]) {
    let mut u = NvUtil::default();
    if (self.util)(self.device, &mut u) == 0 {
      vals[3] = Some(f64::from(u.gpu));
      vals[6] = Some(f64::from(u.memory));
    }
    let mut m = NvMem::default();
    if (self.mem)(self.device, &mut m) == 0 && m.total > 0 {
      vals[5] = Some(100. * m.used as f64 / m.total as f64);
    }
    let mut t = 0;
    if (self.temp)(self.device, 0, &mut t) == 0 {
      vals[4] = Some(f64::from(t));
    }
  }
}
impl Drop for Nvml {
  fn drop(&mut self) {
    unsafe {
      (self.shutdown)();
      FreeLibrary(self.module);
    }
  }
}
#[derive(Default)]
struct Sensors {
  previous: Option<[u64; 3]>,
  nvml: Option<Nvml>,
  tried: bool,
}
impl Sensors {
  unsafe fn read(&mut self) -> [Option<f64>; 7] {
    // Keep the verified privileged collector for EC temperature and
    // fallback.
    once_trace(20, "sensors: shared mapping enter");
    let mut vals = read_sensors();
    once_trace(21, "sensors: shared mapping returned");
    let (mut i, mut k, mut u) = (
      FileTime::default(),
      FileTime::default(),
      FileTime::default(),
    );
    if GetSystemTimes(&mut i, &mut k, &mut u) != 0 {
      let next = [i.ticks(), k.ticks(), u.ticks()];
      if let Some(old) = self.previous {
        if let Some(v) = cpu_delta(old, next) {
          vals[0] = Some(v);
        }
      }
      self.previous = Some(next);
    }
    let mut mem = MemStatus {
      length: std::mem::size_of::<MemStatus>() as u32,
      ..Default::default()
    };
    if GlobalMemoryStatusEx(&mut mem) != 0 {
      vals[2] = Some(f64::from(mem.load));
    }
    if !self.tried {
      self.tried = true;
      once_trace(22, "sensors: NVML init enter");
      self.nvml = Nvml::open();
      once_trace(23, "sensors: NVML init returned");
      tracing::info!(
        "Ultra native NVML available: {}",
        self.nvml.is_some()
      );
    }
    if let Some(n) = self.nvml.as_ref() {
      once_trace(24, "sensors: NVML read enter");
      n.read(&mut vals);
      once_trace(25, "sensors: NVML read returned");
    }
    vals
  }
}

fn ease(t: f64) -> f64 {
  let t = t.clamp(0., 1.);
  if t < 0.5 {
    2. * t * t
  } else {
    1. - (-2. * t + 2.).powi(2) / 2.
  }
}
#[derive(Clone, Copy)]
struct Anim {
  start: Option<f64>,
  target: Option<f64>,
  since: Instant,
}
impl Anim {
  fn new() -> Self {
    Self {
      start: None,
      target: None,
      since: Instant::now(),
    }
  }
  fn value(&self, now: Instant) -> Option<f64> {
    match (self.start, self.target) {
      (Some(a), Some(b)) if a != b && self.active(now) => Some(
        a + (b - a)
          * ease(
            now.saturating_duration_since(self.since).as_secs_f64() / 0.35,
          ),
      ),
      (_, b) => b,
    }
  }
  fn set(&mut self, b: Option<f64>, now: Instant) -> bool {
    if self.target == b {
      return false;
    }
    self.start = self.value(now);
    self.target = b;
    self.since = now;
    true
  }
  fn active(&self, now: Instant) -> bool {
    self.start.is_some()
      && self.target.is_some()
      && self.start != self.target
      && now.saturating_duration_since(self.since)
        < Duration::from_millis(350)
  }
}
fn gradient(value: f64, temp: bool) -> u32 {
  let pct = [
    (0., (4, 126, 27)),
    (50., (196, 160, 10)),
    (100., (178, 34, 34)),
  ];
  let heat = [
    (30., (60, 210, 70)),
    (55., (235, 225, 70)),
    (70., (255, 170, 40)),
    (85., (245, 70, 55)),
    (95., (180, 35, 35)),
  ];
  let points: &[(f64, (u8, u8, u8))] = if temp { &heat } else { &pct };
  let v = value.clamp(points[0].0, points[points.len() - 1].0);
  for pair in points.windows(2) {
    let (a, ac) = pair[0];
    let (b, bc) = pair[1];
    if v <= b {
      let t = (v - a) / (b - a);
      let mix = |x: u8, y: u8| {
        (f64::from(x) + (f64::from(y) - f64::from(x)) * t) as u8
      };
      return rgb(mix(ac.0, bc.0), mix(ac.1, bc.1), mix(ac.2, bc.2));
    }
  }
  let c = points[points.len() - 1].1;
  rgb(c.0, c.1, c.2)
}
#[derive(Clone, Default, PartialEq)]
struct Display {
  snap: Snapshot,
  clock: String,
  day: String,
  date: String,
  lang: String,
  notification: bool,
  media: native_media::Info,
}
// Partial redraw is allowed only after a successful full layout pass.
#[derive(Clone, Copy)]
struct RenderRegions {
  client: Rect,
  metrics: Rect,
  direction: Rect,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum RenderPart {
  Full,
  Metrics,
  Direction,
}
fn encloses(outer: Rect, inner: Rect) -> bool {
  inner.right > inner.left
    && inner.bottom > inner.top
    && inner.left >= outer.left
    && inner.top >= outer.top
    && inner.right <= outer.right
    && inner.bottom <= outer.bottom
}
fn choose_part(
  regions: Option<RenderRegions>,
  client: Rect,
  dirty: Rect,
) -> RenderPart {
  if let Some(r) = regions.filter(|r| r.client == client) {
    if encloses(r.metrics, dirty) {
      return RenderPart::Metrics;
    }
    if encloses(r.direction, dirty) {
      return RenderPart::Direction;
    }
  }
  RenderPart::Full
}
fn full_redraw() -> bool {
  static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
  *V.get_or_init(|| std::env::var_os("GLAZE_ULTRA_FULL_REDRAW").is_some())
}
fn render_stats() -> bool {
  static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
  *V.get_or_init(|| std::env::var_os("GLAZE_ULTRA_RENDER_STATS").is_some())
}
struct RenderStats {
  since: Instant,
  full: u64,
  metrics: u64,
  direction: u64,
  fallback: u64,
  pixels: u64,
}
impl RenderStats {
  fn new() -> Self {
    Self {
      since: Instant::now(),
      full: 0,
      metrics: 0,
      direction: 0,
      fallback: 0,
      pixels: 0,
    }
  }
  fn record(&mut self, part: RenderPart, r: Rect, success: bool) {
    if !render_stats() {
      return;
    }
    if success {
      match part {
        RenderPart::Full => self.full += 1,
        RenderPart::Metrics => self.metrics += 1,
        RenderPart::Direction => self.direction += 1,
      }
    } else {
      self.fallback += 1;
    }
    self.pixels += u64::try_from((r.right - r.left).max(0)).unwrap_or(0)
      * u64::try_from((r.bottom - r.top).max(0)).unwrap_or(0);
  }
  fn report(&mut self, now: Instant) {
    if render_stats()
      && now.saturating_duration_since(self.since)
        >= Duration::from_secs(30)
    {
      trace(&format!("V3_RENDER elapsed_s={:.2} full={} metrics={} direction={} fallback={} target_pixels={}",now.saturating_duration_since(self.since).as_secs_f64(),self.full,self.metrics,self.direction,self.fallback,self.pixels));
      *self = Self::new();
    }
  }
}
struct Ui {
  regions: Option<RenderRegions>,
  animation_mask: u8,
  stats: RenderStats,
  app_icon: AppIconCache,
  shared: Arc<Mutex<Shared>>,
  display: Display,
  anim: [Anim; 7],
  direction_anim: Anim,
  animation_timer: bool,
  sensors: Sensors,
  media: native_media::Worker,
  fonts: [H; 4],
  extra: [H; 4],
  height: i32,
  alpha: u8,
  last_poll: Instant,
  app_rect: Option<Rect>,
  registered: bool,
  slide: Option<Slide>,
  offset: i32,
  hidden: bool,
  desired_hidden: bool,
  desired_alpha: u8,
  canvas: H,
  canvas_class_registered: bool,
  zones: Vec<(Rect, Hit)>,
}
#[derive(Clone)]
enum Hit {
  Workspace(String),
  Clock,
  Tray,
  QuickSettings,
  Language,
  Power,
  Media(u8),
}
thread_local! { static VECTOR:RefCell<Option<vector::Renderer>>=const {RefCell::new(None)}; static VECTOR_RETRY:RefCell<Option<Instant>>=const {RefCell::new(None)}; }
thread_local! { static UI:RefCell<Option<Ui>>=const {RefCell::new(None)}; }
fn contains(r: Rect, x: i32, y: i32) -> bool {
  x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
unsafe fn font_face(size: i32, weight: i32, face: &str) -> H {
  CreateFontW(
    -size,
    0,
    0,
    0,
    weight,
    0,
    0,
    0,
    1,
    0,
    0,
    5,
    0,
    wide(face).as_ptr(),
  )
}
unsafe fn font(size: i32, weight: i32) -> H {
  font_face(size, weight, "Hack Nerd Font")
}
unsafe fn layout_bar(
  hwnd: H,
  height: i32,
  previous: Option<Rect>,
  position_window: bool,
) -> Option<Rect> {
  let mut d = AppBar {
    size: std::mem::size_of::<AppBar>() as u32,
    hwnd,
    callback: APPBAR_CALLBACK,
    edge: 1,
    rect: Rect {
      left: 0,
      top: 0,
      right: GetSystemMetrics(0),
      bottom: height,
    },
    param: 0,
  };
  once_trace(3, "bar: ABM_QUERYPOS enter");
  SHAppBarMessage(2, &mut d); // ABM_QUERYPOS
  once_trace(4, "bar: ABM_QUERYPOS returned");
  d.rect.bottom = d.rect.top + height;
  if previous == Some(d.rect) {
    return previous;
  }
  once_trace(5, "bar: ABM_SETPOS enter");
  if SHAppBarMessage(3, &mut d) == 0 { return None; } // ABM_SETPOS
  once_trace(6, "bar: ABM_SETPOS returned");
  once_trace(7, "bar: SetWindowPos enter");
  if position_window && SetWindowPos(
    hwnd,
    -1,
    d.rect.left,
    d.rect.top,
    d.rect.right - d.rect.left,
    d.rect.bottom - d.rect.top,
    0x0010 | 0x0040,
  ) == 0
  {
    return None;
  }
  once_trace(8, "bar: SetWindowPos returned");
  Some(d.rect)
}
unsafe fn run(
  shared: Arc<Mutex<Shared>>,
  ready: mpsc::SyncSender<Result<H, String>>,
) {
  trace("bar: thread entered");
  if shared
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .closing
  {
    return;
  }
  let prior_dpi = SetThreadDpiAwarenessContext(-4); // per-monitor v2, bar
                                                    // thread only
  trace(&format!(
    "bar: per-monitor DPI v2 active: {}",
    prior_dpi != 0
  ));
  let stage = stage();
  let class = wide("GlazeNativeUltraBarPreview");
  let instance = GetModuleHandleW(std::ptr::null());
  let wc = WndClass {
    style: 0,
    proc: Some(wndproc),
    cls_extra: 0,
    wnd_extra: 0,
    instance,
    icon: 0,
    cursor: LoadCursorW(0, 32512usize as *const u16),
    brush: 0,
    menu: std::ptr::null(),
    name: class.as_ptr(),
  };
  trace("bar: RegisterClassW enter");
  if RegisterClassW(&wc) == 0 {
    let _ = ready.send(Err("RegisterClassW failed".into()));
    return;
  }
  trace("bar: RegisterClassW returned");
  let height = theme().height;
  let alpha = 255u8;
  trace("bar: CreateWindowExW enter");
  let h = CreateWindowExW(
    0x00000008 | 0x00000080 | 0x08000000,
    class.as_ptr(),
    wide("AuroraWM Top Bar").as_ptr(),
    0x80000000,
    0,
    0,
    GetSystemMetrics(0),
    height,
    0,
    0,
    instance,
    std::ptr::null_mut(),
  );
  if h == 0 {
    let _ = ready.send(Err("CreateWindowExW failed".into()));
    return;
  }
  trace("bar: CreateWindowExW returned");
  trace(&format!(
    "bar: opaque window; DPI={}; physical height={height}",
    GetDpiForWindow(h)
  ));
  trace("bar: CreateFontW enter");
  let fonts = [
    font_face(13, 500, "Inter"),
    font_face(20, 700, "JetBrains Mono"),
    font_face(12, 600, "JetBrains Mono"),
    font_face(11, 400, "Inter"),
  ];
  let extra = [
    font_face(10, 600, "Inter"),
    font_face(15, 700, "JetBrains Mono"),
    font_face(12, 500, "Inter"),
    font_face(11, 600, "JetBrains Mono"),
  ];
  trace("bar: CreateFontW returned");
  if fonts.iter().chain(extra.iter()).any(|&f| f == 0) {
    for f in fonts.into_iter().chain(extra) {
      if f != 0 {
        DeleteObject(f);
      }
    }
    DestroyWindow(h);
    let _ = ready.send(Err("Font creation failed".into()));
    return;
  }
  let use_appbar = stage != "window";
  let mut d = AppBar {
    size: std::mem::size_of::<AppBar>() as u32,
    hwnd: h,
    callback: APPBAR_CALLBACK,
    edge: 1,
    rect: Rect::default(),
    param: 0,
  };
  trace("bar: AppBar registration enter (skipped in window mode)");
  if use_appbar && SHAppBarMessage(0, &mut d) == 0 {
    for f in fonts.into_iter().chain(extra) {
      DeleteObject(f);
    }
    DestroyWindow(h);
    let _ = ready.send(Err("AppBar registration failed".into()));
    return;
  }
  trace("bar: AppBar registration returned");
  let app_rect = if use_appbar {
    layout_bar(h, height, None, true)
  } else {
    None
  };
  if use_appbar && app_rect.is_none() {
    SHAppBarMessage(1, &mut d);
    for f in fonts.into_iter().chain(extra) {
      DeleteObject(f);
    }
    DestroyWindow(h);
    let _ = ready.send(Err("AppBar positioning failed".into()));
    return;
  }
  UI.with(|ui| {
    *ui.borrow_mut() = Some(Ui {
      regions: None,
      animation_mask: 0,
      stats: RenderStats::new(),
      app_icon: AppIconCache::default(),
      shared: shared.clone(),
      display: Display::default(),
      anim: [Anim::new(); 7],
      direction_anim: Anim::new(),
      animation_timer: false,
      sensors: Sensors::default(),
      media: native_media::Worker::new(stage == "full"),
      fonts,
      extra,
      height,
      alpha,
      last_poll: Instant::now() - Duration::from_secs(1),
      app_rect,
      registered: use_appbar,
      slide: None,
      offset: 0,
      hidden: false,
      desired_hidden: false,
      desired_alpha: 255,
      canvas: 0,
      canvas_class_registered: false,
      zones: Vec::new(),
    })
  });
  let published = shared
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .publish_window(h);
  if published {
    trace("bar: ShowWindow enter");
    ShowWindow(h, 4); // SW_SHOWNOACTIVATE
    trace("bar: ShowWindow returned");
    if stage == "full" || stage == "paint" {
      SetTimer(h, 1, 100, None);
    }
    trace(&format!(
      "V3_RENDER_MODE full_redraw={} stats={}",
      full_redraw(),
      render_stats()
    ));
    trace("bar: ready, starting message loop");
  }
  if published && ready.send(Ok(h)).is_ok() {
    let mut msg: Msg = std::mem::zeroed();
    loop {
      match GetMessageW(&mut msg, 0, 0, 0) {
        -1 => {
          tracing::warn!("Aurora GetMessageW failed");
          break;
        }
        0 => break,
        _ => {
          once_trace(0, "bar: first GetMessageW returned");
          TranslateMessage(&msg);
          once_trace(1, "bar: first DispatchMessageW enter");
          DispatchMessageW(&msg);
          once_trace(2, "bar: first DispatchMessageW returned");
        }
      }
    }
  }
  // Includes cancellation before readiness and GetMessage failure.
  // Clear the published HWND before releasing the actual window.
  shared
    .lock()
    .unwrap_or_else(std::sync::PoisonError::into_inner)
    .hwnd = 0;
  if IsWindow(h) != 0 {
    DestroyWindow(h);
  }
  trace("bar: message loop exited");
  VECTOR.with(|v| {
    v.borrow_mut().take();
  });
  if let Some(ui) = UI.with(|x| x.borrow_mut().take()) {
    if ui.canvas != 0 { DestroyWindow(ui.canvas); }
    if ui.canvas_class_registered {
      UnregisterClassW(wide("GlazeNativeUltraBarCanvas").as_ptr(), GetModuleHandleW(std::ptr::null()));
    }
    for f in ui.fonts.into_iter().chain(ui.extra) {
      DeleteObject(f);
    }
  }
}
// All AppBar / animation work stays on its existing native owner thread.
fn appbar_data(h: H) -> AppBar {
  AppBar { size: std::mem::size_of::<AppBar>() as u32, hwnd: h,
    callback: APPBAR_CALLBACK, edge: 1, rect: Rect::default(), param: 0 }
}
fn notify_layout(ui: &Ui) {
  if let Ok(mut shared) = ui.shared.lock() { shared.layout_changed = Some(ui.hidden); }
}
// A separate, click-through canvas under the existing AppBar. The islands
// retain the original Direct2D/GDI paint paths and have no constant-alpha
// blending. Only exact canvas-colour pixels in the foreground are keyed out.
const BAR_LAYERED: isize = 0x0008_0000;
const BAR_EXSTYLE: i32 = -20;
const BAR_COLORKEY: u32 = 1;
const BAR_ALPHA: u32 = 2;

unsafe extern "system" fn canvas_wndproc(h: H, m: u32, w: usize, l: isize) -> isize {
  match m {
    0x0084 => -1, // HTTRANSPARENT
    WM_MOUSEACTIVATE => 3, // MA_NOACTIVATE
    0x0014 => 1, // WM_ERASEBKGND: paint covers the entire client area
    WM_PAINT => {
      let mut ps: Paint = std::mem::zeroed();
      let dc = BeginPaint(h, &mut ps);
      if dc != 0 {
        let mut r = Rect::default();
        GetClientRect(h, &mut r);
        fill(dc, r, theme().background);
      }
      EndPaint(h, &ps);
      0
    }
    _ => DefWindowProcW(h, m, w, l),
  }
}

unsafe fn ensure_canvas(ui: &mut Ui) -> bool {
  if ui.canvas != 0 { return true; }
  let class = wide("GlazeNativeUltraBarCanvas");
  let instance = GetModuleHandleW(std::ptr::null());
  if !ui.canvas_class_registered {
    let wc = WndClass {
      style: 0, proc: Some(canvas_wndproc), cls_extra: 0, wnd_extra: 0,
      instance, icon: 0, cursor: 0, brush: 0,
      menu: std::ptr::null(), name: class.as_ptr(),
    };
    if RegisterClassW(&wc) == 0 { return false; }
    ui.canvas_class_registered = true;
  }
  // Same owner thread, no additional AppBar registration, no taskbar entry.
  ui.canvas = CreateWindowExW(
    0x00000008 | 0x00000020 | 0x00000080 | 0x08000000 | BAR_LAYERED as u32,
    class.as_ptr(), wide("AuroraWM Canvas").as_ptr(),
    0x80000000, 0, 0, 1, 1, 0, 0, instance, std::ptr::null_mut(),
  );
  ui.canvas != 0
}

unsafe fn position_canvas(h: H, ui: &Ui, offset: i32) -> bool {
  if ui.canvas == 0 { return true; }
  if ui.hidden || ui.alpha == 255 || offset <= -ui.height {
    ShowWindow(ui.canvas, 0);
    return true;
  }
  let mut r = Rect::default();
  if GetWindowRect(h, &mut r) == 0 { ShowWindow(ui.canvas, 0); return false; }
  let width = r.right - r.left;
  let height = r.bottom - r.top;
  if offset < 0 {
    let region = CreateRectRgn(0, (-offset).min(height), width, height);
    if region == 0 { ShowWindow(ui.canvas, 0); return false; }
    if SetWindowRgn(ui.canvas, region, 1) == 0 {
      DeleteObject(region);
      ShowWindow(ui.canvas, 0);
      return false;
    }
  } else {
    SetWindowRgn(ui.canvas, 0, 1);
  }
  // Keep the canvas directly below the foreground, in the same topmost band.
  let ok = SetWindowPos(ui.canvas, h, r.left, r.top, width, height,
    0x0010 | 0x0200 | 0x0040) != 0;
  if !ok { ShowWindow(ui.canvas, 0); }
  ok
}

unsafe fn apply_canvas_alpha(h: H, ui: &mut Ui, alpha: u8) -> bool {
  let style = GetWindowLongPtrW(h, BAR_EXSTYLE);
  if alpha == 255 {
    // Restore the original solid paint surface on Alt+0.
    if style & BAR_LAYERED != 0 {
      if SetLayeredWindowAttributes(h, 0, 255, BAR_ALPHA) == 0 { return false; }
      SetWindowLongPtrW(h, BAR_EXSTYLE, style & !BAR_LAYERED);
    }
    ui.alpha = 255;
    if ui.canvas != 0 {
      DestroyWindow(ui.canvas);
      ui.canvas = 0;
    }
    invalidate_full(h, ui);
    return true;
  }
  if !ensure_canvas(ui) { return false; }
  if SetLayeredWindowAttributes(ui.canvas, 0, alpha, BAR_ALPHA) == 0 { return false; }
  if style & BAR_LAYERED == 0 {
    SetWindowLongPtrW(h, BAR_EXSTYLE, style | BAR_LAYERED);
    if GetWindowLongPtrW(h, BAR_EXSTYLE) & BAR_LAYERED == 0 { return false; }
  }
  // Never set LWA_ALPHA below 255 on the foreground. The original canvas
  // colour is reserved in both the D2D clear and the GDI fill.
  if ui.alpha == 255 && SetLayeredWindowAttributes(h, COLOR_KEY, 255, BAR_COLORKEY) == 0 {
    if style & BAR_LAYERED == 0 { SetWindowLongPtrW(h, BAR_EXSTYLE, style); }
    return false;
  }
  let first = ui.alpha == 255;
  ui.alpha = alpha;
  if first { invalidate_full(h, ui); }
  InvalidateRect(ui.canvas, std::ptr::null(), 0);
  let positioned = position_canvas(h, ui, ui.offset);
  if !positioned {
    // A positioning failure must not leave a stray visible topmost canvas.
    ShowWindow(ui.canvas, 0);
    tracing::warn!("Unable to position native bar canvas");
  }
  true
}

unsafe fn position_slide(h: H, ui: &Ui, offset: i32) -> bool {
  let Some(r) = ui.app_rect else { return false; };
  let width = r.right - r.left;
  let height = r.bottom - r.top;
  // Clip the part moved above the original edge, including when a second
  // monitor is physically arranged above the primary monitor.
  if offset < 0 {
    let region = CreateRectRgn(0, (-offset).min(height), width, height);
    if region == 0 { return false; }
    if SetWindowRgn(h, region, 1) == 0 {
      DeleteObject(region);
      return false;
    }
  } else {
    SetWindowRgn(h, 0, 1);
  }
  let ok = SetWindowPos(h, -1, r.left, r.top + offset, width, height, 0x0010 | 0x0200) != 0;
  if ok { let _ = position_canvas(h, ui, offset); }
  else if ui.canvas != 0 { ShowWindow(ui.canvas, 0); }
  ok
}
unsafe fn finish_slide(h: H, ui: &mut Ui, hide: bool) {
  KillTimer(h, SLIDE_TIMER);
  ui.slide = None;
  if hide {
    if ui.canvas != 0 { ShowWindow(ui.canvas, 0); }
    ShowWindow(h, 0);
    if ui.registered && SHAppBarMessage(1, &mut appbar_data(h)) == 0 {
      tracing::warn!("Aurora AppBar removal failed; restoring visible panel");
      ui.offset = 0;
      ui.hidden = false;
      ui.desired_hidden = true; // don't retry until another request
      let _ = position_slide(h, ui, 0);
      ShowWindow(h, 4);
      return;
    }
    ui.registered = false;
    ui.app_rect = None;
    ui.hidden = true;
    ui.offset = -ui.height;
    SetWindowRgn(h, 0, 0);
    KillTimer(h, 2);
    ui.animation_timer = false;
    ui.animation_mask = 0;
    notify_layout(ui);
  } else {
    ui.hidden = false;
    ui.offset = 0;
    let _ = position_slide(h, ui, 0);
    ShowWindow(h, 4);
    invalidate_full(h, ui);
  }
}
unsafe fn slide_tick(h: H, ui: &mut Ui) {
  let Some(slide) = ui.slide else { KillTimer(h, SLIDE_TIMER); return; };
  let progress = slide.started.elapsed().as_secs_f64() / Duration::from_millis(theme().animation_duration_ms).as_secs_f64();
  let offset = slide_offset(slide.from, slide.to, progress);
  ui.offset = offset;
  if progress >= 1.0 || !position_slide(h, ui, offset) {
    finish_slide(h, ui, slide.to < 0);
  }
}
unsafe fn sync_appearance(h: H, ui: &mut Ui) {
  let (hidden, alpha) = {
    let shared = ui.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    (shared.hidden, crate::native_appearance::alpha(shared.opacity.unwrap_or(100)))
  };
  if ui.desired_alpha != alpha {
    ui.desired_alpha = alpha;
    if !apply_canvas_alpha(h, ui, alpha) {
      tracing::warn!("Unable to apply native bar canvas opacity");
    }
  }
  if stage() == "window" || hidden == ui.desired_hidden { return; }
  ui.desired_hidden = hidden;
  dark_popup::close();
  if !hidden && !ui.registered {
    if SHAppBarMessage(0, &mut appbar_data(h)) == 0 {
      tracing::warn!("Aurora AppBar re-registration failed");
      return;
    }
    ui.registered = true;
    ui.app_rect = layout_bar(h, ui.height, None, false);
    if ui.app_rect.is_none() {
      SHAppBarMessage(1, &mut appbar_data(h));
      ui.registered = false;
      tracing::warn!("Aurora AppBar re-reservation failed");
      return;
    }
    ui.offset = -ui.height;
    ui.hidden = false;
    let _ = position_slide(h, ui, ui.offset);
    ShowWindow(h, 4);
    notify_layout(ui);
    invalidate_full(h, ui);
  }
  if hidden && !ui.registered { return; }
  ui.slide = Some(Slide { from: ui.offset, to: if hidden { -ui.height } else { 0 }, started: Instant::now() });
  if SetTimer(h, SLIDE_TIMER, 16, None) == 0 { finish_slide(h, ui, hidden); }
}

fn active_mask(ui: &Ui, now: Instant) -> u8 {
  u8::from(ui.anim.iter().any(|a| a.active(now)))
    | (u8::from(ui.direction_anim.active(now)) << 1)
}
unsafe fn invalidate_full(h: H, ui: &mut Ui) {
  ui.regions = None;
  InvalidateRect(h, std::ptr::null(), 0);
}
unsafe fn invalidate_dynamic(h: H, ui: &mut Ui, mask: u8) {
  if mask == 0 {
    return;
  }
  if full_redraw() {
    invalidate_full(h, ui);
    return;
  }
  if let Some(r) = ui.regions {
    if mask & 1 != 0 {
      InvalidateRect(h, &r.metrics, 0);
    }
    if mask & 2 != 0 {
      InvalidateRect(h, &r.direction, 0);
    }
  } else {
    invalidate_full(h, ui);
  }
}
unsafe fn animation_tick(h: H, ui: &mut Ui) {
  let active = active_mask(ui, Instant::now());
  // Include the previous mask: the last frame must land on the exact
  // target.
  let dirty = ui.animation_mask | active;
  ui.animation_mask = active;
  if active == 0 {
    KillTimer(h, 2);
    ui.animation_timer = false;
  }
  invalidate_dynamic(h, ui, dirty);
}
unsafe fn tick(h: H, ui: &mut Ui) {
  once_trace(9, "bar: timer tick enter");
  let now = Instant::now();
  let snapshot = ui
    .shared
    .lock()
    .ok()
    .map(|s| s.snapshot.clone())
    .unwrap_or_default();
  let mut clock = LocalTime::default();
  GetLocalTime(&mut clock);
  once_trace(10, "bar: keyboard layout enter");
  let foreground = GetForegroundWindow();
  let tid = if foreground != 0 {
    GetWindowThreadProcessId(foreground, std::ptr::null_mut())
  } else {
    0
  };
  let id = (GetKeyboardLayout(tid) as u32) & 0xffff;
  once_trace(11, "bar: keyboard layout returned");
  let lang = match id {
    0x409 => "EN".into(),
    0x419 => "RU".into(),
    0x422 => "UK".into(),
    _ => format!("{id:04X}"),
  };
  let notification = snapshot.saved.is_some_and(|t| {
    now.saturating_duration_since(t) < Duration::from_secs(2)
  });
  let days = [
    "Воскресенье",
    "Понедельник",
    "Вторник",
    "Среда",
    "Четверг",
    "Пятница",
    "Суббота",
  ];
  let months = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
  ];
  let day = days.get(clock.day_of_week as usize).unwrap_or(&"");
  let month = months
    .get(clock.month.saturating_sub(1) as usize)
    .unwrap_or(&"");
  let date = format!("{} {month}", clock.day);
  let next = Display {
    snap: snapshot,
    clock: format!("{:02}:{:02}", clock.hour, clock.minute),
    day: (*day).into(),
    date,
    lang,
    notification,
    media: ui.media.info(),
  };
  let direction_angle = match next.snap.direction.as_str() {
    "↔" => Some(0.),
    "↕" => Some(90.),
    _ => None,
  };
  let direction_changed = ui.direction_anim.set(direction_angle, now);
  let icon_changed =
    ui.app_icon.update(next.snap.hwnd, &next.snap.app, now);
  let changed = next != ui.display || direction_changed || icon_changed;
  ui.display = next;
  let mut metrics_changed = false;
  if stage() == "full"
    && now.saturating_duration_since(ui.last_poll)
      >= Duration::from_millis(500)
  {
    ui.last_poll = now;
    once_trace(12, "bar: sensors enter");
    let values = ui.sensors.read();
    once_trace(13, "bar: sensors returned");
    for (a, b) in ui.anim.iter_mut().zip(values) {
      metrics_changed = a.set(b, now) || metrics_changed;
    }
  }
  let active = active_mask(ui, now);
  ui.animation_mask |= active;
  if active != 0 && !ui.animation_timer {
    ui.animation_timer = SetTimer(h, 2, 16, None) != 0;
  }
  if changed {
    invalidate_full(h, ui);
  } else {
    let dirty = u8::from(metrics_changed)
      | if !ui.animation_timer {
        ui.animation_mask
      } else {
        0
      };
    if !ui.animation_timer {
      ui.animation_mask = active;
    }
    invalidate_dynamic(h, ui, dirty);
  }
  ui.stats.report(now);
  once_trace(14, "bar: timer tick returned");
}
unsafe fn fill(dc: H, r: Rect, c: u32) {
  if r.right <= r.left || r.bottom <= r.top {
    return;
  }
  let b = CreateSolidBrush(c);
  if b != 0 {
    FillRect(dc, &r, b);
    DeleteObject(b);
  }
}
unsafe fn rounded(dc: H, r: Rect, bg: u32, border: u32, radius: i32) {
  if r.right <= r.left || r.bottom <= r.top {
    return;
  }
  let brush = CreateSolidBrush(bg);
  let pen = CreatePen(0, 1, border);
  if brush == 0 || pen == 0 {
    if brush != 0 {
      DeleteObject(brush);
    }
    if pen != 0 {
      DeleteObject(pen);
    }
    return;
  }
  let ob = SelectObject(dc, brush);
  let op = SelectObject(dc, pen);
  RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
  SelectObject(dc, op);
  SelectObject(dc, ob);
  DeleteObject(pen);
  DeleteObject(brush);
}
unsafe fn text(dc: H, mut r: Rect, s: &str, font: H, c: u32, align: u32) {
  if r.right <= r.left || r.bottom <= r.top {
    return;
  }
  let old = SelectObject(dc, font);
  SetBkMode(dc, 1);
  SetTextColor(dc, c);
  let w = wide(s);
  if w.len() > 1 {
    DrawTextW(
      dc,
      w.as_ptr(),
      (w.len() - 1) as i32,
      &mut r,
      align | 4 | 0x20 | 0x800 | 0x8000,
    );
  }
  SelectObject(dc, old);
}
fn rect(l: i32, t: i32, r: i32, b: i32) -> Rect {
  Rect {
    left: l,
    top: t,
    right: r,
    bottom: b,
  }
}

// Menus are transient USER32 menus, not separate background processes.
// All launch targets are fixed or paths under the user's home directory.
unsafe fn launch_item(h: H, file: &str, args: &str) {
  let (verb, target, parameters) = (wide("open"), wide(file), wide(args));
  if ShellExecuteW(
    h,
    verb.as_ptr(),
    target.as_ptr(),
    parameters.as_ptr(),
    std::ptr::null(),
    1,
  ) <= 32
  {
    trace(&format!("bar: ShellExecuteW failed for {file}"));
  }
}
unsafe fn key(vk: u8) {
  keybd_event(vk, 0, 0, 0);
  keybd_event(vk, 0, 2, 0);
}
unsafe fn win_key(vk: u8) {
  keybd_event(0x5b, 0, 0, 0);
  key(vk);
  keybd_event(0x5b, 0, 2, 0);
}
// Consistent 18x18 stroke glyphs; every action uses a 32px slot.
#[derive(Clone, Copy)]
enum Icon {
  Previous,
  Play,
  Pause,
  Next,
  Globe,
  Music,
  Tray,
  Ellipsis,
  Wifi,
  Volume,
  Lock,
  Moon,
  Logout,
  Restart,
  Power,
  Bluetooth,
  Airplane,
  Access,
  Shield,
  Leaf,
  DirectionHorizontal,
  DirectionVertical,
  Check,
}
#[repr(C)]
struct GPoint {
  x: i32,
  y: i32,
}
#[link(name = "gdi32")]
extern "system" {
  fn CreatePen(style: i32, width: i32, color: u32) -> H;
  fn Polyline(dc: H, pts: *const GPoint, count: i32) -> i32;
  fn Ellipse(dc: H, l: i32, t: i32, r: i32, b: i32) -> i32;
  fn GetStockObject(index: i32) -> H;
  fn RoundRect(
    dc: H,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    ew: i32,
    eh: i32,
  ) -> i32;
}
unsafe fn icon(dc: H, r: Rect, kind: Icon, c: u32) {
  let x = (r.left + r.right - 20) / 2;
  let y = (r.top + r.bottom - 20) / 2;
  let pen = CreatePen(0, 2, c);
  if pen == 0 {
    return;
  }
  let old = SelectObject(dc, pen);
  let oldb = SelectObject(dc, GetStockObject(5));
  let line = |points: &[(i32, i32)]| {
    let mut pts: [GPoint; 24] =
      std::array::from_fn(|_| GPoint { x: 0, y: 0 });
    for (i, &(a, b)) in points.iter().enumerate() {
      pts[i] = GPoint {
        x: x + (a * 20 + 9) / 18,
        y: y + (b * 20 + 9) / 18,
      };
    }
    Polyline(dc, pts.as_ptr(), points.len() as i32);
  };
  match kind {
    Icon::DirectionHorizontal => {
      line(&[(2, 9), (16, 9)]);
      line(&[(7, 4), (2, 9), (7, 14)]);
      line(&[(11, 4), (16, 9), (11, 14)]);
    }
    Icon::DirectionVertical => {
      line(&[(9, 2), (9, 16)]);
      line(&[(4, 7), (9, 2), (14, 7)]);
      line(&[(4, 11), (9, 16), (14, 11)]);
    }
    Icon::Check => line(&[(3, 9), (7, 13), (15, 5)]),
    Icon::Previous => {
      line(&[(2, 2), (2, 16)]);
      line(&[(15, 2), (4, 9), (15, 16), (15, 2)]);
    }
    Icon::Play => line(&[(4, 2), (15, 9), (4, 16), (4, 2)]),
    Icon::Pause => {
      line(&[(6, 3), (6, 15)]);
      line(&[(12, 3), (12, 15)]);
    }
    Icon::Globe => {
      Ellipse(dc, x + 1, y + 1, x + 17, y + 17);
      Ellipse(dc, x + 5, y + 1, x + 13, y + 17);
      line(&[(1, 9), (17, 9)]);
    }
    Icon::Music => {
      line(&[(6, 13), (6, 3), (16, 1), (16, 11)]);
      Ellipse(dc, x + 1, y + 12, x + 7, y + 17);
      Ellipse(dc, x + 11, y + 10, x + 17, y + 15);
    }
    Icon::Next => {
      line(&[(16, 2), (16, 16)]);
      line(&[(3, 2), (14, 9), (3, 16), (3, 2)]);
    }
    Icon::Tray => line(&[(3, 6), (9, 12), (15, 6)]),
    Icon::Ellipsis => {
      for a in [3, 8, 13] {
        fill(dc, rect(x + a, y + 8, x + a + 3, y + 11), c);
      }
    }
    Icon::Wifi => {
      line(&[(1, 6), (5, 3), (9, 2), (13, 3), (17, 6)]);
      line(&[(4, 9), (7, 7), (11, 7), (14, 9)]);
      line(&[(7, 12), (9, 11), (11, 12)]);
      fill(dc, rect(x + 8, y + 15, x + 10, y + 17), c);
    }
    Icon::Volume => {
      line(&[(1, 6), (5, 6), (9, 2), (9, 16), (5, 12), (1, 12), (1, 6)]);
      line(&[(11, 6), (13, 9), (11, 12)]);
      line(&[(13, 3), (16, 6), (17, 9), (16, 12), (13, 15)]);
    }
    Icon::Lock => {
      line(&[(5, 8), (5, 4), (7, 2), (11, 2), (13, 4), (13, 8)]);
      line(&[(3, 8), (15, 8), (15, 16), (3, 16), (3, 8)]);
    }
    Icon::Moon => {
      line(&[
        (10, 2),
        (6, 3),
        (3, 7),
        (3, 11),
        (6, 15),
        (11, 16),
        (15, 13),
        (11, 12),
        (8, 8),
        (8, 5),
        (10, 2),
      ]);
    }
    Icon::Logout => {
      line(&[(8, 2), (2, 2), (2, 16), (8, 16)]);
      line(&[(6, 9), (16, 9)]);
      line(&[(12, 5), (16, 9), (12, 13)]);
    }
    Icon::Restart => {
      line(&[
        (15, 5),
        (12, 2),
        (6, 2),
        (2, 6),
        (2, 12),
        (6, 16),
        (12, 16),
        (16, 12),
      ]);
      line(&[(15, 1), (15, 6), (10, 6)]);
    }
    Icon::Power => {
      line(&[(9, 1), (9, 8)]);
      line(&[
        (5, 4),
        (2, 7),
        (2, 12),
        (6, 16),
        (12, 16),
        (16, 12),
        (16, 7),
        (13, 4),
      ]);
    }
    Icon::Bluetooth => {
      line(&[(4, 4), (14, 13), (9, 17), (9, 1), (14, 5), (4, 14)])
    }
    Icon::Airplane => line(&[
      (9, 1),
      (11, 3),
      (11, 7),
      (17, 12),
      (17, 14),
      (11, 12),
      (11, 15),
      (13, 17),
      (5, 17),
      (7, 15),
      (7, 12),
      (1, 14),
      (1, 12),
      (7, 7),
      (7, 3),
      (9, 1),
    ]),
    Icon::Access => {
      Ellipse(dc, x + 7, y + 1, x + 11, y + 5);
      line(&[(2, 6), (9, 8), (16, 6)]);
      line(&[(9, 8), (9, 12), (5, 17)]);
      line(&[(9, 12), (13, 17)]);
    }
    Icon::Shield => {
      line(&[
        (9, 1),
        (16, 4),
        (16, 10),
        (13, 14),
        (9, 17),
        (5, 14),
        (2, 10),
        (2, 4),
        (9, 1),
      ]);
      line(&[(6, 9), (8, 11), (12, 7)]);
    }
    Icon::Leaf => {
      line(&[
        (2, 15),
        (5, 8),
        (10, 4),
        (16, 2),
        (15, 9),
        (11, 14),
        (5, 15),
        (2, 15),
      ]);
      line(&[(2, 17), (11, 8)]);
    }
  }
  SelectObject(dc, oldb);
  SelectObject(dc, old);
  DeleteObject(pen);
}
unsafe fn activate_hit(
  h: H,
  x: i32,
  hit: Hit,
  right: bool,
  shared: &Arc<Mutex<Shared>>,
  fonts: [H; 4],
) {
  match hit {
    Hit::Workspace(name) => {
      dark_popup::close();
      if !right {
        if let Ok(mut sh) = shared.lock() {
          sh.click = Some(name);
        }
      }
    }
    Hit::Clock => {
      dark_popup::close();
      if !right {
        win_key(0x4e);
      } else {
        launch_item(h, "ms-settings:dateandtime", "");
      }
    }
    Hit::Tray => {
      if !right {
        dark_popup::open(h, x, dark_popup::Kind::Tray, fonts);
      }
    }
    Hit::QuickSettings => {
      if right {
        dark_popup::close();
        win_key(0x41);
      } else {
        dark_popup::open(h, x + 32, dark_popup::Kind::Settings, fonts);
      }
    }
    Hit::Language => {
      if !right {
        dark_popup::close();
        win_key(0x20);
      } else {
        dark_popup::open(h, x + 20, dark_popup::Kind::Power, fonts);
      }
    }
    Hit::Power => {
      if !right {
        dark_popup::open(h, x + 16, dark_popup::Kind::Power, fonts);
      }
    }
    Hit::Media(action) => {
      if !right {
        UI.with(|cell| {
          if let Ok(slot) = cell.try_borrow() {
            if let Some(ui) = slot.as_ref() {
              ui.media.send(action);
            }
          }
        });
      }
    }
  }
}
// Compact Sharp: 52px canvas; 44px islands; exactly 4px top/bottom.
const BAR_H: i32 = 52;
const ISLAND_H: i32 = 44;
const V_PAD: i32 = 4;
const EDGE: i32 = 8;
const GAP: i32 = 8;
static FONT_TRACE: std::sync::atomic::AtomicBool =
  std::sync::atomic::AtomicBool::new(false);
const MEDIA_W: i32 = 272;
const SYSTEM_W: i32 = 152;
const METRICS_W: i32 = 396;

const ICON_FG: u32 = 0xdbcac5;
#[repr(C)]
struct Size {
  cx: i32,
  cy: i32,
}
unsafe fn measure(dc: H, s: &str, font: H) -> i32 {
  let v = wide(s);
  let old = SelectObject(dc, font);
  let mut z = Size { cx: 0, cy: 0 };
  GetTextExtentPoint32W(dc, v.as_ptr(), (v.len() - 1) as i32, &mut z);
  SelectObject(dc, old);
  z.cx
}
fn mix(a: u32, b: u32, t: f32) -> u32 {
  let channel = |shift: u32| {
    let x = ((a >> shift) & 255) as f32;
    let y = ((b >> shift) & 255) as f32;
    (x + (y - x) * t).round() as u32
  };
  channel(0) | (channel(8) << 8) | (channel(16) << 16)
}
unsafe fn glow(dc: H, r: Rect, c: u32, base: u32, radius: i32) {
  for i in (1..=6).rev() {
    let t = 0.05 * (7 - i) as f32;
    let v = mix(base, c, t);
    rounded(
      dc,
      rect(r.left - i, r.top - i, r.right + i, r.bottom + i),
      v,
      v,
      radius + i,
    );
  }
  rounded(dc, r, c, c, radius);
}
unsafe fn island(dc: H, r: Rect, border: u32) {
  rounded(dc, r, theme().island_background, border, 12);
}
fn app_name(s: &str) -> String {
  let n = s.trim_end_matches(".exe");
  match n.to_ascii_lowercase().as_str() {
    "zen" => "Zen Browser".into(),
    "code" => "Visual Studio Code".into(),
    "windowsterminal" => "Windows Terminal".into(),
    "explorer" => "File Explorer".into(),
    _ => n.into(),
  }
}
// CSS grid's right min-content width can shift the center group left at
// 1920px.
fn geometry(
  w: i32,
  cw: i32,
  minimum_left: i32,
  has_media: bool,
) -> (i32, i32, i32, bool) {
  let mut media = has_media;
  let sys = SYSTEM_W;
  let mut metrics = METRICS_W;
  let left_need = minimum_left.max(80);
  let available = w - 2 * EDGE - cw - 2 * 12 - left_need;
  if available < MEDIA_W + METRICS_W + SYSTEM_W + 2 * GAP {
    media = false;
  }
  let gaps = if media { 2 * GAP } else { GAP };
  let mw = if media { MEDIA_W } else { 0 };
  metrics = metrics.min((available - sys - mw - gaps).max(190));

  let right_w = mw + metrics + sys + gaps;
  let right = w - EDGE - right_w;
  let clock = (w / 2 - cw / 2)
    .min(right - 12 - cw)
    .max(EDGE + left_need + 12);
  (clock, right, metrics, media)
}

const APP_BADGE: u32 = 0x30221d;
const APP_ICON_SIZE: i32 = 22;
fn app_initial(s: &str) -> String {
  s.chars()
    .next()
    .map(|c| c.to_uppercase().collect())
    .unwrap_or_else(|| "·".into())
}
fn clean_window_title(title: &str, app: &str, process: &str) -> String {
  let title = title.trim();
  if title.is_empty() {
    return if app.is_empty() {
      "Рабочий стол".into()
    } else {
      app.into()
    };
  }
  let process = process.trim_end_matches(".exe");
  for separator in [" — ", " – ", " - ", " | "] {
    if let Some((head, tail)) = title.rsplit_once(separator) {
      if !head.trim().is_empty()
        && [app, process].iter().any(|name| {
          !name.is_empty() && tail.to_lowercase() == name.to_lowercase()
        })
      {
        return head.trim().into();
      }
    }
  }
  title.into()
}
#[repr(C)]
struct IconDib {
  size: u32,
  width: i32,
  height: i32,
  planes: u16,
  bits: u16,
  compression: u32,
  image_size: u32,
  xppm: i32,
  yppm: i32,
  used: u32,
  important: u32,
  colors: [u32; 1],
}
#[link(name = "user32")]
extern "system" {
  fn SendMessageTimeoutW(
    h: H,
    msg: u32,
    w: usize,
    l: isize,
    flags: u32,
    ms: u32,
    result: *mut usize,
  ) -> isize;
  fn GetClassLongPtrW(h: H, index: i32) -> usize;
  fn CopyIcon(h: H) -> H;
  fn DestroyIcon(h: H) -> i32;
  fn DrawIconEx(
    dc: H,
    x: i32,
    y: i32,
    icon: H,
    w: i32,
    h: i32,
    step: u32,
    brush: H,
    flags: u32,
  ) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
  fn CreateDIBSection(
    dc: H,
    info: *const IconDib,
    usage: u32,
    bits: *mut *mut c_void,
    section: H,
    offset: u32,
  ) -> H;
  fn GdiFlush() -> i32;
}
#[link(name = "kernel32")]
extern "system" {
  fn OpenProcess(access: u32, inherit: i32, pid: u32) -> H;
  fn QueryFullProcessImageNameW(
    process: H,
    flags: u32,
    path: *mut u16,
    size: *mut u32,
  ) -> i32;
}
#[link(name = "shell32")]
extern "system" {
  fn ExtractIconExW(
    path: *const u16,
    index: i32,
    large: *mut H,
    small: *mut H,
    count: u32,
  ) -> u32;
}
unsafe fn owned_window_icon(hwnd: H) -> H {
  if hwnd == 0 {
    return 0;
  }
  // WM_GETICON is sent only from the panel thread and waits at most 30 ms
  // per request.
  for size in [1usize, 0, 2] {
    let mut result = 0usize;
    if SendMessageTimeoutW(
      hwnd,
      0x007f,
      size,
      GetDpiForWindow(hwnd) as isize,
      0x0002 | 0x0020,
      30,
      &mut result,
    ) != 0
      && result != 0
    {
      let icon = CopyIcon(result as H);
      if icon != 0 {
        return icon;
      }
    }
  }
  for index in [-14, -34] {
    let borrowed = GetClassLongPtrW(hwnd, index);
    if borrowed != 0 {
      let icon = CopyIcon(borrowed as H);
      if icon != 0 {
        return icon;
      }
    }
  }
  let mut pid = 0;
  GetWindowThreadProcessId(hwnd, &mut pid);
  if pid == 0 {
    return 0;
  }
  let process = OpenProcess(0x1000, 0, pid);
  if process == 0 {
    return 0;
  }
  let mut path = vec![0u16; 32768];
  let mut count = (path.len() - 1) as u32;
  let ok =
    QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut count);
  CloseHandle(process);
  if ok == 0 {
    return 0;
  }
  path[count as usize] = 0;
  let mut icon = 0;
  let _ =
    ExtractIconExW(path.as_ptr(), 0, &mut icon, std::ptr::null_mut(), 1);
  icon
}
unsafe fn icon_pixels(icon: H) -> Option<Vec<u32>> {
  let n = APP_ICON_SIZE as usize;
  let dc = CreateCompatibleDC(0);
  if dc == 0 {
    return None;
  }
  let mut bits = std::ptr::null_mut();
  let info = IconDib {
    size: 40,
    width: APP_ICON_SIZE,
    height: -APP_ICON_SIZE,
    planes: 1,
    bits: 32,
    compression: 0,
    image_size: 0,
    xppm: 0,
    yppm: 0,
    used: 0,
    important: 0,
    colors: [0],
  };
  let bmp = CreateDIBSection(dc, &info, 0, &mut bits, 0, 0);
  if bmp == 0 || bits.is_null() {
    if bmp != 0 {
      DeleteObject(bmp);
    }
    DeleteDC(dc);
    return None;
  }
  let old = SelectObject(dc, bmp);
  let mut frames = [Vec::new(), Vec::new()];
  let mut good = old != 0 && old != -1;
  if good {
    for (i, background) in [0u32, 0x00ffffff].into_iter().enumerate() {
      GdiFlush();
      std::slice::from_raw_parts_mut(bits.cast::<u32>(), n * n)
        .fill(background);
      if DrawIconEx(dc, 0, 0, icon, APP_ICON_SIZE, APP_ICON_SIZE, 0, 0, 3)
        == 0
      {
        good = false;
        break;
      }
      GdiFlush();
      frames[i] =
        std::slice::from_raw_parts(bits.cast::<u32>(), n * n).to_vec();
    }
    SelectObject(dc, old);
  }
  DeleteObject(bmp);
  DeleteDC(dc);
  if !good {
    return None;
  }
  let pixels = frames[0]
    .iter()
    .zip(&frames[1])
    .map(|(&black, &white)| {
      let channel =
        |p: u32, shift: u32| ((p >> shift) & 255) as f32 / 255.;
      let trans = ([0u32, 8, 16]
        .iter()
        .map(|&s| channel(white, s) - channel(black, s))
        .sum::<f32>()
        / 3.)
        .clamp(0., 1.);
      let a = 1. - trans;
      if a < 0.025 {
        return APP_BADGE;
      }
      // Preserve the source's internal tonal detail, using only cyan
      // shades.
      let lum = ((0.2126 * channel(black, 16)
        + 0.7152 * channel(black, 8)
        + 0.0722 * channel(black, 0))
        / a)
        .clamp(0., 1.);
      let intensity = (a * (0.42 + 0.58 * lum) * 31.).round() / 31.;
      mix(APP_BADGE, theme().accent_color, intensity)
    })
    .collect::<Vec<_>>();
  pixels.iter().any(|&p| p != APP_BADGE).then_some(pixels)
}
#[derive(Default)]
struct AppIconCache {
  hwnd: H,
  app: String,
  spans: Vec<(i32, i32, i32, u32)>,
  last_try: Option<Instant>,
}
impl AppIconCache {
  unsafe fn update(&mut self, hwnd: H, app: &str, now: Instant) -> bool {
    let changed = self.hwnd != hwnd || self.app != app;
    if !changed
      && (hwnd == 0
        || !self.spans.is_empty()
        || self.last_try.is_some_and(|t| {
          now.saturating_duration_since(t) < Duration::from_secs(5)
        }))
    {
      return false;
    }
    self.hwnd = hwnd;
    self.app = app.into();
    self.last_try = Some(now);
    self.spans.clear();
    let icon = owned_window_icon(hwnd);
    if icon == 0 {
      return changed;
    }
    let pixels = icon_pixels(icon);
    DestroyIcon(icon);
    if let Some(pixels) = pixels {
      let n = APP_ICON_SIZE as usize;
      for y in 0..n {
        let mut x = 0;
        while x < n {
          let c = pixels[y * n + x];
          let mut end = x + 1;
          while end < n && pixels[y * n + end] == c {
            end += 1
          }
          if c != APP_BADGE {
            self.spans.push((x as i32, y as i32, (end - x) as i32, c));
          }
          x = end;
        }
      }
    }
    changed || !self.spans.is_empty()
  }
}
unsafe fn draw_direction(
  dest: &vector::Renderer,
  ui: &Ui,
  direction_rect: Rect,
  now: Instant,
) {
  use vector::{island, text};
  island(dest, direction_rect, theme().island_border);
  if let Some(angle) = ui.direction_anim.value(now) {
    vector::direction(dest, direction_rect, angle as f32, theme().accent_color);
  } else {
    text(dest, direction_rect, "—", 2, MUTED, 1);
  }
}
unsafe fn draw_metrics(
  dest: &vector::Renderer,
  ui: &Ui,
  mr: Rect,
  now: Instant,
) {
  use vector::{island, measure, text, track};
  let e = [4, 5, 6, 7];
  let rx = mr.left;
  let top = mr.top;
  let metrics_w = mr.right - mr.left;
  island(dest, mr, theme().island_border);
  let pad = if metrics_w >= METRICS_W { 14 } else { 8 };
  let gap = if metrics_w >= METRICS_W { 12 } else { 6 };
  let unit = (metrics_w - 2 * pad - 4 * gap) / 5;
  for (i, (label, li, ti)) in [
    ("CPU", 0, Some(1)),
    ("GPU", 3, Some(4)),
    ("VRAM", 5, None),
    ("RAM", 2, None),
    ("MEM", 6, None),
  ]
  .iter()
  .enumerate()
  {
    let l = rx + pad + i as i32 * (unit + gap);
    let r = l + unit;
    let val = ui.anim[*li].value(now);
    let temp = ti.and_then(|t| ui.anim[t].value(now));
    let temp_s = temp.map_or_else(|| "--°".into(), |v| format!("{v:.0}°"));
    let tw = if ti.is_some() {
      measure(dest, &temp_s, e[0]) + 2
    } else {
      0
    };
    text(
      dest,
      rect(l, top + 2, r - tw, top + 15),
      label,
      e[0],
      MUTED,
      0,
    );
    if ti.is_some() {
      text(
        dest,
        rect(r - tw, top + 2, r, top + 15),
        &temp_s,
        e[0],
        WARM,
        2,
      );
    }
    let value = val.map_or_else(
      || "--%".into(),
      |v| format!("{:.0}%", v.clamp(0., 100.)),
    );
    text(dest, rect(l, top + 15, r, top + 33), &value, e[1], theme().text_color, 0);
    track(
      dest,
      rect(l, top + 37, r, top + 39),
      val.map(|v| v / 100.),
      theme().accent_color,
    );
  }
}
unsafe fn draw_vector(
  dest: &vector::Renderer,
  ui: &mut Ui,
  w: i32,
  hh: i32,
) {
  use vector::{fill, glow, icon, island, measure, rounded, text};
  let now = Instant::now();
  ui.zones.clear();
  let d = &ui.display;
  let f = [0, 1, 2, 3];
  let e = [4, 5, 6, 7];
  let top = (hh - ISLAND_H) / 2;
  let bottom = top + ISLAND_H;
  let mid = top + ISLAND_H / 2;
  let clock_w = (36
    + measure(dest, "00:00", f[1])
    + 25
    + measure(dest, &d.day, e[2]).max(measure(dest, &d.date, f[3])))
  .max(184);
  let mut buttons = Vec::new();
  let mut x = EDGE + 12;
  for n in &d.snap.workspaces {
    let bw = (measure(dest, n, f[2]) + 12).max(if n == &d.snap.active {
      34
    } else {
      26
    });
    if x + bw > w / 5 {
      break;
    }
    buttons.push((rect(x, mid - 13, x + bw, mid + 13), n));
    x += bw + 6;
  }
  if !buttons.is_empty() {
    x -= 6;
  }
  let ws_right = x + 12;
  let app = app_name(&d.snap.app);
  let title = clean_window_title(&d.snap.title, &app, &d.snap.app);
  let title = title.as_str();
  let second = app;
  let mode_w = if d.snap.mode.is_empty() {
    0
  } else {
    (measure(dest, &d.snap.mode, e[2]) + 24).max(66)
  };
  let saved_w = if d.notification {
    (measure(dest, "Session saved", e[2]) + 48).max(110)
  } else {
    0
  };
  // Reserve all status islands before allowing the variable window title
  // to expand.
  let suffix = GAP
    + 44
    + if mode_w > 0 { GAP + mode_w } else { 0 }
    + if saved_w > 0 { GAP + saved_w } else { 0 };
  let title_l = ws_right + GAP;
  let text_x = title_l + 12 + 30 + 10;
  let minleft = text_x - EDGE + 40 + 12 + suffix;
  let has_media = !d.media.title.trim().is_empty()
    || !d.media.artist.trim().is_empty()
    || d.media.playing;
  let (cl, right, metrics_w, show_media) =
    geometry(w, clock_w, minleft, has_media);
  let title_r = (text_x
    + measure(dest, title, f[0]).max(measure(dest, &second, f[3]))
    + 12)
    .min(cl - 12 - suffix);
  island(dest, rect(EDGE, top, ws_right, bottom), theme().island_border);
  for (rr, n) in buttons {
    let active = n == &d.snap.active;
    if active {
      glow(dest, rr, theme().accent_color, theme().island_background, 9);
    }
    text(
      dest,
      rr,
      n,
      f[2],
      if active { DARK_TEXT } else { 0xb4a19a },
      1,
    );
    ui.zones.push((rr, Hit::Workspace(n.clone())));
  }
  if title_r > title_l {
    island(dest, rect(title_l, top, title_r, bottom), theme().island_border);
    let badge = rect(title_l + 12, mid - 15, title_l + 42, mid + 15);
    rounded(dest, badge, APP_BADGE, APP_BADGE, 9);
    if ui.app_icon.spans.is_empty() {
      text(dest, badge, &app_initial(&second), f[2], theme().accent_color, 1);
    } else {
      let ix = badge.left + (30 - APP_ICON_SIZE) / 2;
      let iy = badge.top + (30 - APP_ICON_SIZE) / 2;
      for &(x, y, len, c) in &ui.app_icon.spans {
        fill(dest, rect(ix + x, iy + y, ix + x + len, iy + y + 1), c);
      }
    }
    if second.is_empty() {
      text(
        dest,
        rect(text_x, top, title_r - 12, bottom),
        title,
        f[0],
        theme().text_color,
        0,
      );
    } else {
      text(
        dest,
        rect(text_x, mid - 16, title_r - 12, mid + 1),
        title,
        f[0],
        theme().text_color,
        0,
      );
      text(
        dest,
        rect(text_x, mid + 1, title_r - 12, mid + 15),
        &second,
        f[3],
        MUTED,
        0,
      );
    }
  }
  let mut sx = title_r.max(title_l) + GAP;
  let direction_rect = rect(sx, top, sx + 44, bottom);
  draw_direction(dest, ui, direction_rect, now);
  sx += 44;
  if mode_w > 0 {
    sx += GAP;
    let rr = rect(sx, top, sx + mode_w, bottom);
    island(dest, rr, theme().island_border);
    text(dest, rr, &d.snap.mode, e[2], theme().accent_color, 1);
    sx += mode_w;
  }
  if saved_w > 0 {
    sx += GAP;
    let rr = rect(sx, top, sx + saved_w, bottom);
    island(dest, rr, theme().island_border);
    icon(dest, rect(sx + 8, top, sx + 32, bottom), Icon::Check, theme().accent_color);
    text(
      dest,
      rect(sx + 36, top, rr.right - 10, bottom),
      "Session saved",
      e[2],
      theme().accent_color,
      0,
    );
  }
  let cr = rect(cl, top, cl + clock_w, bottom);
  island(dest, cr, 0x40382c);
  let sep = cl + 18 + measure(dest, "00:00", f[1]) + 12;
  text(
    dest,
    rect(cl + 18, top, sep - 12, bottom),
    &d.clock,
    f[1],
    0xfbf6f4,
    0,
  );
  fill(dest, rect(sep, mid - 12, sep + 1, mid + 12), DIVIDER);
  text(
    dest,
    rect(sep + 13, mid - 15, cr.right - 12, mid + 1),
    &d.day,
    e[2],
    theme().text_color,
    0,
  );
  text(
    dest,
    rect(sep + 13, mid + 1, cr.right - 12, mid + 15),
    &d.date,
    f[3],
    MUTED,
    0,
  );
  ui.zones.push((cr, Hit::Clock));
  let mut rx = right;
  if show_media {
    let mr = rect(rx, top, rx + MEDIA_W, bottom);
    island(dest, mr, theme().island_border);
    let badge = rect(rx + 15, mid - 16, rx + 47, mid + 16);
    rounded(dest, badge, 0x3c2b25, 0x3c2b25, 9);
    icon(dest, badge, Icon::Music, theme().accent_color);
    let title = if d.media.title.is_empty() {
      "Медиа"
    } else {
      &d.media.title
    };
    text(
      dest,
      rect(rx + 57, mid - 15, rx + 153, mid + 1),
      title,
      e[2],
      theme().text_color,
      0,
    );
    text(
      dest,
      rect(rx + 57, mid + 1, rx + 153, mid + 15),
      &d.media.artist,
      f[3],
      MUTED,
      0,
    );
    for (i, k) in [
      Icon::Previous,
      if d.media.playing {
        Icon::Pause
      } else {
        Icon::Play
      },
      Icon::Next,
    ]
    .into_iter()
    .enumerate()
    {
      let l = rx + 155 + i as i32 * 35;
      let rr = rect(l, mid - 14, l + 28, mid + 14);
      if i == 1 {
        rounded(dest, rr, theme().accent_color, theme().accent_color, 14);
      }
      icon(dest, rr, k, if i == 1 { DARK_TEXT } else { ICON_FG });
      ui.zones.push((rr, Hit::Media(i as u8)));
    }
    rx += MEDIA_W + GAP;
  }
  let mr = rect(rx, top, rx + metrics_w, bottom);
  draw_metrics(dest, ui, mr, now);
  rx += metrics_w + GAP;
  let sr = rect(rx, top, w - EDGE, bottom);
  island(dest, sr, theme().island_border);
  // No fake Explorer tray: reserve the original glyph but disable it until
  // a real host exists.
  let tray = rect(rx + 9, mid - 15, rx + 39, mid + 15);
  icon(dest, tray, Icon::Tray, ICON_FG);
  ui.zones.push((tray, Hit::Tray));
  let wifi = rect(rx + 43, mid - 15, rx + 73, mid + 15);
  icon(dest, wifi, Icon::Wifi, ICON_FG);
  ui.zones.push((wifi, Hit::QuickSettings));
  let volume = rect(rx + 77, mid - 15, rx + 107, mid + 15);
  icon(dest, volume, Icon::Volume, ICON_FG);
  ui.zones.push((volume, Hit::QuickSettings));
  let badge = rect(rx + 113, mid - 11, sr.right - 8, mid + 11);
  rounded(dest, badge, ICON_FG, ICON_FG, 7);
  text(dest, badge, &d.lang, e[3], DARK_TEXT, 1);
  ui.zones.push((badge, Hit::Language));
  let client = rect(0, 0, w, hh);
  // Fall back to full redraw if the layout is squeezed or any island
  // overlaps.
  ui.regions = if encloses(client, direction_rect)
    && encloses(client, mr)
    && title_r >= text_x + 12
    && direction_rect.left >= ws_right + GAP
    && direction_rect.right
      + (if mode_w > 0 { GAP + mode_w } else { 0 })
      + (if saved_w > 0 { GAP + saved_w } else { 0 })
      <= cr.left
    && cr.right + GAP <= right
    && mr.right + GAP <= sr.left
  {
    Some(RenderRegions {
      client,
      metrics: mr,
      direction: direction_rect,
    })
  } else {
    None
  };
}
unsafe fn vector_frame(
  dc: H,
  r: Rect,
  ui: &mut Ui,
  part: RenderPart,
) -> bool {
  // Fail gracefully (including device loss): retain GDI fallback and retry
  // at most every five seconds. No repeated COM factory churn per paint.
  if VECTOR_RETRY.with(|t| {
    t.borrow()
      .is_some_and(|v| v.elapsed() < Duration::from_secs(5))
  }) {
    return false;
  }
  VECTOR.with(|cell| {
    let mut slot = cell.borrow_mut();
    if slot.is_none() {
      match vector::Renderer::new() {
        Ok(v) => {
          trace("bar: Direct2D + DirectWrite renderer initialized");
          *slot = Some(v);
        }
        Err(e) => {
          trace(&format!(
            "bar: vector initialization failed; GDI fallback: {e}"
          ));
          VECTOR_RETRY.with(|t| *t.borrow_mut() = Some(Instant::now()));
          return false;
        }
      }
    }
    let renderer = slot.as_ref().unwrap();
    let result = renderer.begin(dc, r, theme().foreground_clear(ui.alpha)).and_then(|_| {
      let local = rect(0, 0, r.right - r.left, r.bottom - r.top);
      match part {
        RenderPart::Full => draw_vector(renderer, ui, r.right, r.bottom),
        RenderPart::Metrics => {
          draw_metrics(renderer, ui, local, Instant::now())
        }
        RenderPart::Direction => {
          draw_direction(renderer, ui, local, Instant::now())
        }
      }
      renderer.end()
    });
    match result {
      Ok(()) => {
        once_trace(26, "bar: vector frame presented");
        true
      }
      Err(e) => {
        trace(&format!("bar: vector frame failed; GDI fallback: {e}"));
        *slot = None;
        VECTOR_RETRY.with(|t| *t.borrow_mut() = Some(Instant::now()));
        false
      }
    }
  })
}

unsafe fn paint(h: H, ui: &mut Ui) {
  once_trace(15, "bar: paint BeginPaint enter");
  let mut ps: Paint = std::mem::zeroed();
  let dc = BeginPaint(h, &mut ps);
  once_trace(16, "bar: paint BeginPaint returned");
  let mut r = Rect::default();
  GetClientRect(h, &mut r);
  let w = r.right;
  let hh = r.bottom;
  if dc == 0 || w <= 0 || hh <= 0 {
    EndPaint(h, &ps);
    return;
  }
  // Never reuse a layout across size changes or a failed full paint.
  let part = if full_redraw() {
    RenderPart::Full
  } else {
    choose_part(ui.regions, r, ps.rect)
  };
  let area = match (part, ui.regions) {
    (RenderPart::Metrics, Some(regions)) => regions.metrics,
    (RenderPart::Direction, Some(regions)) => regions.direction,
    _ => r,
  };
  if part == RenderPart::Full {
    ui.regions = None;
  }
  let success = vector_frame(dc, area, ui, part);
  ui.stats.record(part, area, success);
  if success {
    EndPaint(h, &ps);
    once_trace(19, "bar: paint returned");
    return;
  }
  ui.regions = None;
  // GDI handles the current paint if Direct2D failed. Request a full paint
  // afterward to synchronize hit zones and restore all pixels.
  let retry_full = part != RenderPart::Full;
  let mem = CreateCompatibleDC(dc);
  let bmp = if mem != 0 {
    CreateCompatibleBitmap(dc, w, hh)
  } else {
    0
  };
  let dest = if mem != 0 && bmp != 0 { mem } else { dc };
  let old = if dest == mem {
    SelectObject(mem, bmp)
  } else {
    0
  };
  once_trace(17, "bar: paint buffer ready");
  if !FONT_TRACE.swap(true, std::sync::atomic::Ordering::Relaxed) {
    for (font, requested) in
      [(ui.fonts[0], "Inter"), (ui.fonts[1], "JetBrains Mono")]
    {
      let old = SelectObject(dest, font);
      let mut name = [0u16; 128];
      let n = GetTextFaceW(dest, name.len() as i32, name.as_mut_ptr());
      SelectObject(dest, old);
      if n > 0 {
        let end = name.iter().position(|&v| v == 0).unwrap_or(name.len());
        trace(&format!(
          "bar: font {requested} resolved to {}",
          String::from_utf16_lossy(&name[..end])
        ));
      }
    }
  }
  fill(dest, r, theme().foreground_clear(ui.alpha));
  ui.zones.clear();
  let d = &ui.display;
  let f = ui.fonts;
  let e = ui.extra;
  let top = (hh - ISLAND_H) / 2;
  let bottom = top + ISLAND_H;
  let mid = top + ISLAND_H / 2;
  let clock_w = (36
    + measure(dest, "00:00", f[1])
    + 25
    + measure(dest, &d.day, e[2]).max(measure(dest, &d.date, f[3])))
  .max(184);
  let mut buttons = Vec::new();
  let mut x = EDGE + 12;
  for n in &d.snap.workspaces {
    let bw = (measure(dest, n, f[2]) + 12).max(if n == &d.snap.active {
      34
    } else {
      26
    });
    if x + bw > w / 5 {
      break;
    }
    buttons.push((rect(x, mid - 13, x + bw, mid + 13), n));
    x += bw + 6;
  }
  if !buttons.is_empty() {
    x -= 6;
  }
  let ws_right = x + 12;
  let app = app_name(&d.snap.app);
  let title = clean_window_title(&d.snap.title, &app, &d.snap.app);
  let title = title.as_str();
  let second = app;
  let mode_w = if d.snap.mode.is_empty() {
    0
  } else {
    (measure(dest, &d.snap.mode, e[2]) + 24).max(66)
  };
  let saved_w = if d.notification {
    (measure(dest, "Session saved", e[2]) + 48).max(110)
  } else {
    0
  };
  // Reserve all status islands before allowing the variable window title
  // to expand.
  let suffix = GAP
    + 44
    + if mode_w > 0 { GAP + mode_w } else { 0 }
    + if saved_w > 0 { GAP + saved_w } else { 0 };
  let title_l = ws_right + GAP;
  let text_x = title_l + 12 + 30 + 10;
  let minleft = text_x - EDGE + 40 + 12 + suffix;
  let has_media = !d.media.title.trim().is_empty()
    || !d.media.artist.trim().is_empty()
    || d.media.playing;
  let (cl, right, metrics_w, show_media) =
    geometry(w, clock_w, minleft, has_media);
  let title_r = (text_x
    + measure(dest, title, f[0]).max(measure(dest, &second, f[3]))
    + 12)
    .min(cl - 12 - suffix);
  island(dest, rect(EDGE, top, ws_right, bottom), theme().island_border);
  for (rr, n) in buttons {
    let active = n == &d.snap.active;
    if active {
      glow(dest, rr, theme().accent_color, theme().island_background, 9);
    }
    text(
      dest,
      rr,
      n,
      f[2],
      if active { DARK_TEXT } else { 0xb4a19a },
      1,
    );
    ui.zones.push((rr, Hit::Workspace(n.clone())));
  }
  if title_r > title_l {
    island(dest, rect(title_l, top, title_r, bottom), theme().island_border);
    let badge = rect(title_l + 12, mid - 15, title_l + 42, mid + 15);
    rounded(dest, badge, APP_BADGE, APP_BADGE, 9);
    if ui.app_icon.spans.is_empty() {
      text(dest, badge, &app_initial(&second), f[2], theme().accent_color, 1);
    } else {
      let ix = badge.left + (30 - APP_ICON_SIZE) / 2;
      let iy = badge.top + (30 - APP_ICON_SIZE) / 2;
      for &(x, y, len, c) in &ui.app_icon.spans {
        fill(dest, rect(ix + x, iy + y, ix + x + len, iy + y + 1), c);
      }
    }
    if second.is_empty() {
      text(
        dest,
        rect(text_x, top, title_r - 12, bottom),
        title,
        f[0],
        theme().text_color,
        0,
      );
    } else {
      text(
        dest,
        rect(text_x, mid - 16, title_r - 12, mid + 1),
        title,
        f[0],
        theme().text_color,
        0,
      );
      text(
        dest,
        rect(text_x, mid + 1, title_r - 12, mid + 15),
        &second,
        f[3],
        MUTED,
        0,
      );
    }
  }
  let mut sx = title_r.max(title_l) + GAP;
  let direction_rect = rect(sx, top, sx + 44, bottom);
  island(dest, direction_rect, theme().island_border);
  match d.snap.direction.as_str() {
    "↔" => icon(dest, direction_rect, Icon::DirectionHorizontal, theme().accent_color),
    "↕" => icon(dest, direction_rect, Icon::DirectionVertical, theme().accent_color),
    _ => text(dest, direction_rect, "—", f[2], MUTED, 1),
  };
  sx += 44;
  if mode_w > 0 {
    sx += GAP;
    let rr = rect(sx, top, sx + mode_w, bottom);
    island(dest, rr, theme().island_border);
    text(dest, rr, &d.snap.mode, e[2], theme().accent_color, 1);
    sx += mode_w;
  }
  if saved_w > 0 {
    sx += GAP;
    let rr = rect(sx, top, sx + saved_w, bottom);
    island(dest, rr, theme().island_border);
    icon(dest, rect(sx + 8, top, sx + 32, bottom), Icon::Check, theme().accent_color);
    text(
      dest,
      rect(sx + 36, top, rr.right - 10, bottom),
      "Session saved",
      e[2],
      theme().accent_color,
      0,
    );
  }
  let cr = rect(cl, top, cl + clock_w, bottom);
  island(dest, cr, 0x40382c);
  let sep = cl + 18 + measure(dest, "00:00", f[1]) + 12;
  text(
    dest,
    rect(cl + 18, top, sep - 12, bottom),
    &d.clock,
    f[1],
    0xfbf6f4,
    0,
  );
  fill(dest, rect(sep, mid - 12, sep + 1, mid + 12), DIVIDER);
  text(
    dest,
    rect(sep + 13, mid - 15, cr.right - 12, mid + 1),
    &d.day,
    e[2],
    theme().text_color,
    0,
  );
  text(
    dest,
    rect(sep + 13, mid + 1, cr.right - 12, mid + 15),
    &d.date,
    f[3],
    MUTED,
    0,
  );
  ui.zones.push((cr, Hit::Clock));
  let mut rx = right;
  if show_media {
    let mr = rect(rx, top, rx + MEDIA_W, bottom);
    island(dest, mr, theme().island_border);
    let badge = rect(rx + 15, mid - 16, rx + 47, mid + 16);
    rounded(dest, badge, 0x3c2b25, 0x3c2b25, 9);
    icon(dest, badge, Icon::Music, theme().accent_color);
    let title = if d.media.title.is_empty() {
      "Медиа"
    } else {
      &d.media.title
    };
    text(
      dest,
      rect(rx + 57, mid - 15, rx + 153, mid + 1),
      title,
      e[2],
      theme().text_color,
      0,
    );
    text(
      dest,
      rect(rx + 57, mid + 1, rx + 153, mid + 15),
      &d.media.artist,
      f[3],
      MUTED,
      0,
    );
    for (i, k) in [
      Icon::Previous,
      if d.media.playing {
        Icon::Pause
      } else {
        Icon::Play
      },
      Icon::Next,
    ]
    .into_iter()
    .enumerate()
    {
      let l = rx + 155 + i as i32 * 35;
      let rr = rect(l, mid - 14, l + 28, mid + 14);
      if i == 1 {
        rounded(dest, rr, theme().accent_color, theme().accent_color, 14);
      }
      icon(dest, rr, k, if i == 1 { DARK_TEXT } else { ICON_FG });
      ui.zones.push((rr, Hit::Media(i as u8)));
    }
    rx += MEDIA_W + GAP;
  }
  let mr = rect(rx, top, rx + metrics_w, bottom);
  island(dest, mr, theme().island_border);
  let now = Instant::now();
  let pad = if metrics_w >= METRICS_W { 14 } else { 8 };
  let gap = if metrics_w >= METRICS_W { 12 } else { 6 };
  let unit = (metrics_w - 2 * pad - 4 * gap) / 5;
  for (i, (label, li, ti)) in [
    ("CPU", 0, Some(1)),
    ("GPU", 3, Some(4)),
    ("VRAM", 5, None),
    ("RAM", 2, None),
    ("MEM", 6, None),
  ]
  .iter()
  .enumerate()
  {
    let l = rx + pad + i as i32 * (unit + gap);
    let r = l + unit;
    let val = ui.anim[*li].value(now);
    let temp = ti.and_then(|t| ui.anim[t].value(now));
    let temp_s = temp.map_or_else(|| "--°".into(), |v| format!("{v:.0}°"));
    let tw = if ti.is_some() {
      measure(dest, &temp_s, e[0]) + 2
    } else {
      0
    };
    text(
      dest,
      rect(l, top + 3, r - tw, top + 15),
      label,
      e[0],
      MUTED,
      0,
    );
    if ti.is_some() {
      text(
        dest,
        rect(r - tw, top + 3, r, top + 15),
        &temp_s,
        e[0],
        WARM,
        2,
      );
    }
    let value = val.map_or_else(
      || "--%".into(),
      |v| format!("{:.0}%", v.clamp(0., 100.)),
    );
    text(dest, rect(l, top + 15, r, top + 33), &value, e[1], theme().text_color, 0);
    let track = rect(l, top + 37, r, top + 39);
    fill(dest, track, theme().island_border);
    if let Some(v) = val {
      let n = (unit as f64 * v.clamp(0., 100.) / 100.).round() as i32;
      if n > 0 {
        fill(dest, rect(l, top + 37, l + n, top + 39), theme().accent_color);
      }
    }
  }
  rx += metrics_w + GAP;
  let sr = rect(rx, top, w - EDGE, bottom);
  island(dest, sr, theme().island_border);
  // No fake Explorer tray: reserve the original glyph but disable it until
  // a real host exists.
  let tray = rect(rx + 9, mid - 15, rx + 39, mid + 15);
  icon(dest, tray, Icon::Tray, ICON_FG);
  ui.zones.push((tray, Hit::Tray));
  let wifi = rect(rx + 43, mid - 15, rx + 73, mid + 15);
  icon(dest, wifi, Icon::Wifi, ICON_FG);
  ui.zones.push((wifi, Hit::QuickSettings));
  let volume = rect(rx + 77, mid - 15, rx + 107, mid + 15);
  icon(dest, volume, Icon::Volume, ICON_FG);
  ui.zones.push((volume, Hit::QuickSettings));
  let badge = rect(rx + 113, mid - 11, sr.right - 8, mid + 11);
  rounded(dest, badge, ICON_FG, ICON_FG, 7);
  text(dest, badge, &d.lang, e[3], DARK_TEXT, 1);
  ui.zones.push((badge, Hit::Language));
  once_trace(18, "bar: paint text complete");
  if dest == mem {
    BitBlt(dc, 0, 0, w, hh, mem, 0, 0, 0x00cc0020);
    SelectObject(mem, old);
  }
  if bmp != 0 {
    DeleteObject(bmp);
  }
  if mem != 0 {
    DeleteDC(mem);
  }
  EndPaint(h, &ps);
  if retry_full {
    invalidate_full(h, ui);
  }
  once_trace(19, "bar: paint returned");
}
unsafe extern "system" fn wndproc(
  h: H,
  m: u32,
  w: usize,
  l: isize,
) -> isize {
  // Never unwind across the Windows callback ABI.
  std::panic::catch_unwind(|| unsafe {
    match m {
      WM_MOUSEACTIVATE => 3, // MA_NOACTIVATE
      WM_CLOSE => {
        dark_popup::close();
        DestroyWindow(h);
        0
      }
      WM_DESTROY => {
        UI.with(|cell| {
          if let Ok(slot) = cell.try_borrow() {
            if let Some(ui) = slot.as_ref() {
              if ui.canvas != 0 { ShowWindow(ui.canvas, 0); }
              ui.shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .hwnd = 0;
            }
          }
        });
        KillTimer(h, 1);
        KillTimer(h, 2);
        KillTimer(h, SLIDE_TIMER);
        let mut d = AppBar {
          size: std::mem::size_of::<AppBar>() as u32,
          hwnd: h,
          callback: APPBAR_CALLBACK,
          edge: 1,
          rect: Rect::default(),
          param: 0,
        };
        if stage() != "window" {
          SHAppBarMessage(1, &mut d);
        }
        PostQuitMessage(0);
        0
      }
      APPEARANCE_MESSAGE => {
        UI.with(|cell| {
          if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(ui) = slot.as_mut() { sync_appearance(h, ui); }
          }
        });
        0
      }
      WM_TIMER => {
        UI.with(|cell| {
          if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(ui) = slot.as_mut() {
              if w == SLIDE_TIMER {
                slide_tick(h, ui);
              } else if w == 2 {
                animation_tick(h, ui);
              } else {
                sync_appearance(h, ui);
                if !ui.hidden { tick(h, ui); }
              }
            }
          }
        });
        0
      }
      WM_PAINT if stage() == "window" || stage() == "appbar" => {
        DefWindowProcW(h, m, w, l)
      }
      WM_PAINT => {
        let painted = UI.with(|cell| {
          if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(ui) = slot.as_mut() {
              paint(h, ui);
              return true;
            }
            false
          } else {
            false
          }
        });
        if painted {
          0
        } else {
          DefWindowProcW(h, m, w, l)
        }
      }
      WM_LBUTTONUP | WM_RBUTTONUP => {
        let x = (l as u16 as i16) as i32;
        let y = ((l >> 16) as u16 as i16) as i32;
        // Do not hold RefCell borrow or shared mutex over a modal Windows
        // menu.
        let hit = UI.with(|cell| {
          let slot = cell.try_borrow().ok()?;
          let ui = slot.as_ref()?;
          let (r, hit) =
            ui.zones.iter().find(|(r, _)| contains(*r, x, y))?;
          Some((r.left, hit.clone(), ui.shared.clone(), ui.fonts))
        });
        if let Some((left, hit, shared, fonts)) = hit {
          activate_hit(h, left, hit, m == WM_RBUTTONUP, &shared, fonts);
        }
        0
      }
      WM_DISPLAYCHANGE | APPBAR_CALLBACK => {
        if m == WM_DISPLAYCHANGE {
          dark_popup::close();
        }
        if stage() != "window" && (m == WM_DISPLAYCHANGE || w == 1) {
          UI.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
              if let Some(ui) = slot.as_mut() {
                if ui.registered && ui.slide.is_none() && !ui.hidden {
                  let previous = ui.app_rect;
                  if let Some(rect) = layout_bar(h, ui.height, previous, true) {
                    ui.app_rect = Some(rect);
                    let _ = position_canvas(h, ui, 0);
                    if previous != ui.app_rect { notify_layout(ui); }
                  }
                  invalidate_full(h, ui);
                }
              }
            }
          });
        }
        0
      }
      _ => DefWindowProcW(h, m, w, l),
    }
  })
  .unwrap_or_else(|_| unsafe { DefWindowProcW(h, m, w, l) })
}
#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn island_canvas_key_is_reserved() {
    assert_eq!(BarTheme::default().foreground_clear(128), COLOR_KEY);
    assert_ne!(COLOR_KEY, BG);
    assert_ne!(COLOR_KEY, FG);
    assert_ne!(COLOR_KEY, BORDER);
    assert_ne!(BAR_COLORKEY, BAR_ALPHA);
  }
  #[test]
  fn native_bar_theme_defaults_and_rgb() {
    assert_eq!(BarTheme::parse("general: {}\n").unwrap(), BarTheme::default());
    let t = BarTheme::parse("native_bar:\n  background: '#0E0E0E'\n  accent_color: '#123456'\n  height: 60\n  animation_duration_ms: 250\n").unwrap();
    assert_eq!(t.background, 0x0e0e0e);
    assert_eq!(t.accent_color, 0x563412);
    assert_eq!(t.height, 60);
    assert_eq!(t.animation_duration_ms, 250);
    assert_eq!(t.island_background, BG);
    assert_eq!(t.foreground_clear(255), 0x0e0e0e);
    assert_eq!(t.foreground_clear(128), COLOR_KEY);
  }
  #[test]
  fn native_bar_theme_rejects_invalid_values() {
    for input in ["height: 10", "height: 101", "animation_duration_ms: 0", "animation_duration_ms: 1001", "background: 'bad'", "island_background: '#07080C'", "typo: 52"] {
      assert!(BarTheme::parse(&format!("native_bar:\n  {input}\n")).is_err(), "{input}");
    }
  }
  #[test]
  fn appearance_slide_easing_has_exact_endpoints_and_monotonic_positions() {
    assert_eq!(slide_offset(0, -50, 0.0), 0);
    assert_eq!(slide_offset(0, -50, 1.0), -50);
    assert_eq!(slide_offset(-50, 0, 0.5), -25);
    let values: Vec<_> = (0..=20).map(|n| slide_offset(0, -50, f64::from(n) / 20.0)).collect();
    assert!(values.windows(2).all(|p| p[0] >= p[1]));
  }
  #[test]
  fn phase1_cancelled_bar_cannot_publish_late_window() {
    let mut shared = Shared::default();
    assert!(shared.publish_window(42));
    assert_eq!(shared.hwnd, 42);
    shared.hwnd = 0;
    shared.closing = true;
    assert!(!shared.publish_window(43));
    assert_eq!(shared.hwnd, 0);
  }
  #[test]
  fn win64_layout() {
    assert_eq!(std::mem::size_of::<WndClass>(), 72);
    assert_eq!(std::mem::size_of::<Msg>(), 48);
    assert_eq!(std::mem::size_of::<Paint>(), 72);
    assert_eq!(std::mem::size_of::<AppBar>(), 48);
  }
  #[test]
  fn protocol() {
    let mut b = [0u8; 80];
    b[0..4].copy_from_slice(&2i32.to_le_bytes());
    b[4..8].copy_from_slice(&1u32.to_le_bytes());
    b[8..16].copy_from_slice(&1000i64.to_le_bytes());
    b[16..20].copy_from_slice(&127u32.to_le_bytes());
    for i in 0..7 {
      b[24 + i * 8..32 + i * 8]
        .copy_from_slice(&(i as f64 + 10.).to_le_bytes());
    }
    assert_eq!(decode_frame(&b, 2, 1001)[6], Some(16.));
    assert_eq!(decode_frame(&b, 3, 1001), [None; 7]);
    assert_eq!(decode_frame(&b, 2, 5000), [None; 7]);
  }
  #[test]
  fn cpu() {
    assert_eq!(cpu_delta([10, 20, 30], [15, 25, 35]), Some(50.));
    assert_eq!(cpu_delta([10, 20, 30], [10, 20, 30]), None);
  }
  #[test]
  fn html_geometry() {
    assert_eq!(BAR_H, ISLAND_H + 2 * V_PAD);
    assert_eq!(ISLAND_H, 44);
    assert_eq!(METRICS_W, 2 * 14 + 5 * 64 + 4 * 12);
    for w in [1280, 1600, 1920, 2560, 3840] {
      for left in [290, 460, 520] {
        for has_media in [false, true] {
          let (cl, right, m, media) = geometry(w, 230, left, has_media);
          assert!(cl + 230 + 12 <= right);
          assert!(cl >= EDGE + left + 12);
          assert_eq!(
            right
              + m
              + SYSTEM_W
              + GAP
              + if media { MEDIA_W + GAP } else { 0 },
            w - EDGE
          );
          assert!(m <= METRICS_W);
          assert!(has_media || !media);
        }
      }
    }
  }
  #[test]
  fn title_cleaning() {
    assert_eq!(
      clean_window_title(
        "Интеграция с YASB — Zen Browser",
        "Zen Browser",
        "zen"
      ),
      "Интеграция с YASB"
    );
    assert_eq!(clean_window_title("a - b", "Zen Browser", "zen"), "a - b");
    assert_eq!(
      clean_window_title(
        "abc - Visual Studio Code",
        "Visual Studio Code",
        "code"
      ),
      "abc"
    );
  }
  #[test]
  fn partial_regions() {
    let client = rect(0, 0, 1920, 52);
    let regions = RenderRegions {
      client,
      metrics: rect(1364, 4, 1760, 48),
      direction: rect(300, 4, 344, 48),
    };
    assert_eq!(
      choose_part(Some(regions), client, regions.metrics),
      RenderPart::Metrics
    );
    assert_eq!(
      choose_part(Some(regions), client, rect(1400, 6, 1450, 40)),
      RenderPart::Metrics
    );
    assert_eq!(
      choose_part(Some(regions), client, regions.direction),
      RenderPart::Direction
    );
    assert_eq!(
      choose_part(Some(regions), client, rect(300, 4, 1760, 48)),
      RenderPart::Full
    );
    assert_eq!(
      choose_part(Some(regions), client, client),
      RenderPart::Full
    );
    assert_eq!(
      choose_part(Some(regions), rect(0, 0, 2560, 52), regions.metrics),
      RenderPart::Full
    );
    assert_eq!(
      choose_part(None, client, regions.metrics),
      RenderPart::Full
    );
    assert_eq!(
      choose_part(Some(regions), client, rect(1400, 6, 1400, 40)),
      RenderPart::Full
    );
  }
  #[test]
  fn direction_rotation() {
    let t = Instant::now();
    let mut a = Anim::new();
    assert!(a.set(Some(0.), t));
    assert_eq!(a.value(t), Some(0.));
    assert!(!a.active(t));
    assert!(a.set(Some(90.), t));
    assert!(a.active(t));
    let mid = t + Duration::from_millis(175);
    assert!((a.value(mid).unwrap() - 45.).abs() < 1e-8);
    assert!(a.set(Some(0.), mid));
    assert!((a.value(mid).unwrap() - 45.).abs() < 1e-8);
    let end = mid + Duration::from_millis(350);
    assert_eq!(a.value(end), Some(0.));
    assert!(!a.active(end));
    assert!(a.set(None, end));
    assert_eq!(a.value(end), None);
  }
  #[test]
  fn curve() {
    assert_eq!(ease(0.), 0.);
    assert_eq!(ease(0.5), 0.5);
    assert_eq!(ease(1.), 1.);
    assert_eq!(gradient(0., false), rgb(4, 126, 27));
    assert_eq!(gradient(95., true), rgb(180, 35, 35));
  }
}
