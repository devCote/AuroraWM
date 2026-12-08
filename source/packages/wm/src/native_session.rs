//! Windows-only, opt-in native session persistence.
#[path = "session_storage.rs"]
mod storage;
use std::{
  collections::{HashMap, HashSet, VecDeque},
  future::Future,
  path::{Path, PathBuf},
  task::{Context as TaskContext, Poll, Waker},
  time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wm_common::{TilingDirection, WindowState};
use wm_platform::{NativeWindowWindowsExt, Rect};

use crate::{
  commands::{
    container::{flatten_split_container, set_focused_descendant},
    general::platform_sync,
    window::{move_window_to_workspace, update_window_state},
    workspace::activate_workspace,
  },
  models::{Container, SplitContainer, WindowContainer, WorkspaceTarget},
  traits::{
    CommonGetters, TilingDirectionGetters, TilingSizeGetters,
    WindowGetters,
  },
  user_config::UserConfig,
  wm_state::WmState,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Session {
  version: u32,
  active: Option<String>,
  workspaces: Vec<SavedWorkspace>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedWorkspace {
  name: String,
  monitor: usize,
  displayed: bool,
  direction: TilingDirection,
  children: Vec<Node>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Node {
  Split {
    size: f32,
    direction: TilingDirection,
    children: Vec<Node>,
    #[serde(default)]
    focus_rank: usize,
  },
  Window {
    slot: usize,
    app: String,
    title: String,
    size: Option<f32>,
    state: WindowState,
    placement: [i32; 4],
    #[serde(default)]
    focus_rank: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<LiveIdentity>,
  },
}
// Identity is useful for restarting the WM while applications are still
// running. A saved HWND alone is never accepted; it must belong to the
// same process lifetime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LiveIdentity {
  hwnd: i64,
  pid: u32,
  process_created: u64,
  class_name: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  elevated: Option<bool>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  marker: Option<u64>,
}
impl LiveIdentity {
  fn same_lifetime(&self, other: &Self) -> bool {
    self.hwnd == other.hwnd
      && self.pid == other.pid
      && self.process_created == other.process_created
      && self.class_name == other.class_name
  }
  fn verified(&self, other: &Self) -> bool {
    self.same_lifetime(other)
      && self.marker.is_some_and(|n| n != 0)
      && self.marker == other.marker
  }
}
#[link(name = "advapi32")]
extern "system" {
  fn OpenProcessToken(
    process: isize,
    access: u32,
    token: *mut isize,
  ) -> i32;
  fn GetTokenInformation(
    token: isize,
    class: i32,
    data: *mut u32,
    size: u32,
    returned: *mut u32,
  ) -> i32;
}
// Query only. Never request elevation or impersonate a saved process.
unsafe fn process_elevation(process: isize) -> Option<bool> {
  let mut token = 0isize;
  if OpenProcessToken(process, 0x0008, &mut token) == 0 {
    return None;
  }
  let (mut elevated, mut returned) = (0u32, 0u32);
  let ok = GetTokenInformation(token, 20, &mut elevated, 4, &mut returned); // TokenElevation
  CloseHandle(token);
  (ok != 0 && returned == 4).then_some(elevated != 0)
}
#[repr(C)]
#[derive(Default)]
struct ProcessFileTime {
  low: u32,
  high: u32,
}
#[link(name = "user32")]
extern "system" {
  fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
}
#[link(name = "kernel32")]
extern "system" {
  fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
  fn GetProcessTimes(
    process: isize,
    created: *mut ProcessFileTime,
    exited: *mut ProcessFileTime,
    kernel: *mut ProcessFileTime,
    user: *mut ProcessFileTime,
  ) -> i32;
  fn CloseHandle(handle: isize) -> i32;
}
const WINDOW_MARKER: windows::core::PCWSTR =
  windows::core::w!("GlazeWM.Ultra.Session.WindowIdentity.v1");
fn window_marker(hwnd: isize, stamp: bool) -> Option<u64> {
  use windows::Win32::{
    Foundation::{HANDLE, HWND},
    UI::WindowsAndMessaging::{GetPropW, SetPropW},
  };
  let window = HWND(hwnd);
  let marker = unsafe { GetPropW(window, WINDOW_MARKER) }.0;
  if marker != 0 {
    return Some(marker as u64);
  }
  if !stamp {
    return None;
  }
  let fresh = (Uuid::new_v4().as_u128() as usize | 1) as isize;
  unsafe { SetPropW(window, WINDOW_MARKER, HANDLE(fresh)) }.ok()?;
  Some(fresh as u64)
}
fn live_identity(
  w: &WindowContainer,
  app: &str,
  stamp: bool,
) -> Option<LiveIdentity> {
  let hwnd = w.native().id().0;
  let mut pid = 0;
  unsafe {
    let thread = GetWindowThreadProcessId(hwnd, &mut pid);
    if thread == 0 || pid == 0 {
      return None;
    }
    let handle = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if handle == 0 {
      return None;
    }
    let (mut created, mut exited, mut kernel, mut user) = (
      ProcessFileTime::default(),
      ProcessFileTime::default(),
      ProcessFileTime::default(),
      ProcessFileTime::default(),
    );
    let ok = GetProcessTimes(
      handle,
      &mut created,
      &mut exited,
      &mut kernel,
      &mut user,
    );
    let elevated = if app == "windowsterminal" {
      process_elevation(handle)
    } else {
      None
    };
    CloseHandle(handle);
    if ok == 0 {
      return None;
    }
    let class_name = w.native().class_name().ok()?;
    let marker = window_marker(hwnd, stamp);
    let mut checked_pid = 0;
    if GetWindowThreadProcessId(hwnd, &mut checked_pid) != thread
      || checked_pid != pid
      || (marker.is_some() && window_marker(hwnd, false) != marker)
    {
      return None;
    }
    Some(LiveIdentity {
      hwnd: hwnd as i64,
      pid,
      process_created: u64::from(created.low)
        | (u64::from(created.high) << 32),
      class_name,
      elevated,
      marker,
    })
  }
}
fn app_name(name: &str) -> String {
  let s = name.to_lowercase();
  s.strip_suffix(".exe").unwrap_or(&s).to_string()
}
fn save_node(c: &Container, slot: &mut usize) -> Result<Node> {
  if let Some(s) = c.as_split() {
    return Ok(Node::Split {
      size: s.tiling_size(),
      direction: s.tiling_direction(),
      focus_rank: c.focus_index(),
      children: s
        .children()
        .iter()
        .map(|c| save_node(c, slot))
        .collect::<Result<_>>()?,
    });
  }
  let w = c.as_window_container()?;
  let prop = w.native_properties();
  let rect = w.floating_placement();
  let app = app_name(&prop.process_name);
  let identity = live_identity(&w, &app, true);
  let node = Node::Window {
    slot: *slot,
    app,
    title: prop.title,
    size: c.as_tiling_container().ok().map(|t| t.tiling_size()),
    state: w.state(),
    placement: [rect.x(), rect.y(), rect.width(), rect.height()],
    focus_rank: c.focus_index(),
    identity,
  };
  *slot += 1;
  Ok(node)
}
fn capture(state: &WmState) -> Result<Session> {
  let mut slot = 0;
  let mut workspaces = state.workspaces();
  workspaces.sort_by_key(|w| w.config().name);
  Ok(Session {
    version: 1,
    active: state
      .focused_container()
      .and_then(|c| c.workspace())
      .map(|w| w.config().name),
    workspaces: workspaces
      .iter()
      .map(|w| {
        Ok(SavedWorkspace {
          name: w.config().name,
          monitor: w
            .monitor()
            .context("Workspace missing monitor")?
            .index(),
          displayed: w.is_displayed(),
          direction: w.tiling_direction(),
          children: w
            .children()
            .iter()
            .map(|c| save_node(c, &mut slot))
            .collect::<Result<_>>()?,
        })
      })
      .collect::<Result<_>>()?,
  })
}
fn leaves<'a>(nodes: &'a [Node], out: &mut Vec<&'a Node>) {
  for n in nodes {
    match n {
      Node::Split { children, .. } => leaves(children, out),
      _ => out.push(n),
    }
  }
}
fn all_leaves(s: &Session) -> Vec<&Node> {
  let mut out = Vec::new();
  for w in &s.workspaces {
    leaves(&w.children, &mut out);
  }
  out
}
fn count(s: &Session) -> usize {
  all_leaves(s).len()
}
fn validate_nodes(
  nodes: &[Node],
  depth: usize,
  ids: &mut HashSet<usize>,
) -> Result<()> {
  if depth > 32 {
    bail!("Session nesting exceeds 32");
  }
  let mut sum = 0.0f32;
  let mut tiling = 0;
  for n in nodes {
    let size = match n {
      Node::Split { size, children, .. } => {
        if children.is_empty() {
          bail!("Empty split");
        }
        validate_nodes(children, depth + 1, ids)?;
        Some(*size)
      }
      Node::Window {
        slot,
        size,
        state,
        app,
        ..
      } => {
        if !ids.insert(*slot) || app.is_empty() {
          bail!("Duplicate slot or empty app");
        }
        if (*state == WindowState::Tiling) != size.is_some() {
          bail!("Inconsistent window state");
        }
        if depth > 0 && size.is_none() {
          bail!("Non-tiling window nested in split");
        }
        *size
      }
    };
    if let Some(v) = size {
      if !v.is_finite() || v <= 0.0 || v > 1.001 {
        bail!("Invalid tiling fraction");
      }
      sum += v;
      tiling += 1;
    }
  }
  if tiling > 0 && (sum - 1.0).abs() > 0.01 {
    bail!("Tiling fractions do not sum to one");
  }
  Ok(())
}
fn validate(s: &Session) -> Result<()> {
  if s.version != 1 || s.workspaces.len() > 128 || count(s) > 512 {
    bail!("Unsupported session");
  }
  let mut ids = HashSet::new();
  let mut names = HashSet::new();
  for w in &s.workspaces {
    if !names.insert(&w.name) {
      bail!("Duplicate workspace");
    }
    validate_nodes(&w.children, 0, &mut ids)?;
  }
  Ok(())
}
fn directory(config: &UserConfig) -> PathBuf {
  config
    .path
    .parent()
    .unwrap_or(Path::new("."))
    .join("native-session")
}
fn log(line: &str) {
  tracing::info!("Native session: {line}");
}
type Matches = HashMap<usize, WindowContainer>;

// Legacy snapshots have no role field. Only an explicit administrator
// title or the known default PowerShell title is accepted as a legacy role
// hint.
fn terminal_role(
  title: &str,
  identity: Option<&LiveIdentity>,
) -> Option<bool> {
  if let Some(role) = identity.and_then(|i| i.elevated) {
    return Some(role);
  }
  let title = title.trim().to_lowercase();
  if title.starts_with("administrator:")
    || title.starts_with("администратор:")
  {
    Some(true)
  } else if title == "windows powershell" || title == "powershell" {
    Some(false)
  } else {
    None
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchQuality {
  Verified,
  Approximate,
  Ambiguous,
  Missing,
  Conflict,
}

struct LiveWindow {
  window: WindowContainer,
  candidate: Candidate,
}

struct Candidate {
  hwnd: i64,
  app: String,
  title: String,
  class_name: String,
  identity: Option<LiveIdentity>,
}

fn compatible(
  app: &str,
  title: &str,
  identity: Option<&LiveIdentity>,
  live: &Candidate,
) -> bool {
  app == live.app
    && identity.is_none_or(|saved| saved.class_name == live.class_name)
    && (app != "windowsterminal"
      || terminal_role(title, identity).is_some_and(|role| {
        live.identity.as_ref().and_then(|id| id.elevated) == Some(role)
      }))
}

fn classify(
  saved: &[&Node],
  live: &[&Candidate],
  allow_approx: bool,
) -> Vec<(Option<usize>, MatchQuality)> {
  use MatchQuality::*;
  let mut result = vec![(None, Missing); saved.len()];
  let mut used = vec![false; live.len()];
  let mut claims = vec![0; live.len()];
  let mut edges = vec![(None, 0, false); saved.len()];
  // Reserve mutually unique confirmed windows before evaluating any weaker
  // evidence.
  for stage in 0..if allow_approx { 3 } else { 2 } {
    claims.fill(0);
    edges.fill((None, 0, false));
    for (index, node) in saved.iter().enumerate() {
      if result[index].0.is_some() {
        continue;
      }
      let Node::Window {
        app,
        title,
        identity,
        ..
      } = node
      else {
        unreachable!("only leaves are matched")
      };
      if stage == 0 && identity.as_ref().and_then(|i| i.marker).is_none() {
        continue;
      }
      if stage == 2
        && !matches!(
          app.as_str(),
          "explorer"
            | "windowsterminal"
            | "zen"
            | "firefox"
            | "chrome"
            | "msedge"
        )
      {
        continue;
      }
      // An unresolved title collision must not turn into an app-only
      // match.
      if stage == 2 && result[index].1 == Ambiguous {
        continue;
      }
      let edge = &mut edges[index];
      for (j, w) in live.iter().enumerate() {
        if used[j] {
          continue;
        }
        let lifetime = identity.as_ref().zip(w.identity.as_ref());
        let eligible = compatible(app, title, identity.as_ref(), w);
        let contradiction =
          identity.as_ref().is_some_and(|id| id.hwnd == w.hwnd)
            && (!eligible
              || !lifetime.is_some_and(|(a, b)| {
                a.same_lifetime(b)
                  && (a.marker.is_none() || a.marker == b.marker)
              }));
        if contradiction {
          edge.2 = true;
          continue;
        }
        if !eligible
          || !(match stage {
            0 => lifetime.is_some_and(|(a, b)| a.verified(b)),
            1 => w.title == *title,
            _ => true,
          })
        {
          continue;
        }
        edge.0 = Some(j);
        edge.1 += 1;
        claims[j] += 1;
      }
    }
    for (index, &(candidate, total, conflict)) in edges.iter().enumerate()
    {
      if result[index].0.is_some() {
        continue;
      }
      match candidate {
        Some(j) if total == 1 && claims[j] == 1 => {
          result[index] =
            (Some(j), if stage == 0 { Verified } else { Approximate });
          used[j] = true;
        }
        Some(_) => result[index] = (None, Ambiguous),
        None if conflict && result[index].1 == Missing => {
          result[index] = (None, Conflict)
        }
        None => {}
      }
    }
  }
  result
}

fn live_windows(state: &WmState) -> Vec<LiveWindow> {
  let mut handles = HashSet::new();
  state
    .windows()
    .into_iter()
    .filter_map(|window| {
      let hwnd = window.native().id().0 as i64;
      if !handles.insert(hwnd) {
        return None;
      }
      let props = window.native_properties();
      let app = app_name(&props.process_name);
      let identity = live_identity(&window, &app, false);
      let class_name = identity
        .as_ref()
        .map_or(props.class_name, |i| i.class_name.clone());
      Some(LiveWindow {
        window,
        candidate: Candidate {
          hwnd,
          app,
          title: props.title,
          class_name,
          identity,
        },
      })
    })
    .collect()
}

#[link(name = "shell32")]
extern "system" {
  fn ShellExecuteW(
    hwnd: isize,
    operation: *const u16,
    file: *const u16,
    params: *const u16,
    dir: *const u16,
    show: i32,
  ) -> isize;
}
#[link(name = "ole32")]
extern "system" {
  fn CoInitializeEx(reserved: *mut std::ffi::c_void, coinit: u32) -> i32;
  fn CoUninitialize();
}
fn launch(app: &str, extra: bool) -> Result<()> {
  // Fixed allowlist: never execute a saved command or elevate
  // automatically.
  let (exe, args) = match app {
    "zen" => (
      "zen.exe",
      if extra { "-new-window about:blank" } else { "" },
    ),
    "firefox" => (
      "firefox.exe",
      if extra { "-new-window about:blank" } else { "" },
    ),
    "chrome" => (
      "chrome.exe",
      if extra {
        "--new-window about:blank"
      } else {
        ""
      },
    ),
    "msedge" => (
      "msedge.exe",
      if extra {
        "--new-window about:blank"
      } else {
        ""
      },
    ),
    "windowsterminal" => ("wt.exe", "-w new"),
    "code" => ("Code.exe", if extra { "--new-window" } else { "" }),
    "explorer" => ("explorer.exe", "/n"),
    _ => bail!("No launch rule for {app}; open the application manually"),
  };
  let home = home::home_dir().context("No home directory")?;
  // ShellExecute may involve slow DDE/COM. Never wait for it in the WM
  // loop.
  std::thread::Builder::new()
    .name("session-launch".into())
    .spawn(move || {
      let wide =
        |v: &str| v.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
      let (verb, file, params, dir) = (
        wide("open"),
        wide(exe),
        wide(args),
        wide(&home.to_string_lossy()),
      );
      unsafe {
        let hr = CoInitializeEx(std::ptr::null_mut(), 2); // STA
        if hr < 0 {
          tracing::warn!("Session launch COM initialization failed: {hr}");
          return;
        }
        let result = ShellExecuteW(
          0,
          verb.as_ptr(),
          file.as_ptr(),
          params.as_ptr(),
          dir.as_ptr(),
          1,
        );
        if result <= 32 {
          tracing::warn!("Session launch failed for {exe}: {result}");
        }
        CoUninitialize();
      }
    })?;
  Ok(())
}

fn link(parent: &Container, child: &Container) {
  *child.borrow_parent_mut() = Some(parent.clone());
  parent.borrow_children_mut().push_back(child.clone());
  parent.borrow_child_focus_order_mut().push_back(child.id());
}
// Rebuild the saved hierarchy directly, without simulated focus/move
// hotkeys. Caller has already preflighted identities and workspace
// membership.
fn build_nodes(
  parent: &Container,
  nodes: &[Node],
  matched: &Matches,
  config: &UserConfig,
) -> Result<()> {
  for n in nodes {
    match n {
      Node::Split {
        size,
        direction,
        children,
        ..
      } => {
        let s = SplitContainer::new(
          direction.clone(),
          config.value.gaps.clone(),
        );
        let c: Container = s.clone().into();
        link(parent, &c);
        s.set_tiling_size(*size);
        build_nodes(&c, children, matched, config)?;
      }
      Node::Window {
        slot,
        size,
        placement,
        ..
      } => {
        let w = matched.get(slot).context("Missing matched slot")?;
        let c: Container = w.clone().into();
        link(parent, &c);
        if let Some(v) = size {
          c.as_tiling_container()?.set_tiling_size(*v);
        }
        if size.is_none() {
          w.set_floating_placement(Rect::from_xy(
            placement[0],
            placement[1],
            placement[2],
            placement[3],
          ));
          w.set_has_custom_floating_placement(true);
        }
      }
    }
  }
  let mut ordered: Vec<_> = parent
    .children()
    .iter()
    .zip(nodes)
    .map(|(c, n)| {
      let rank = match n {
        Node::Split { focus_rank, .. }
        | Node::Window { focus_rank, .. } => *focus_rank,
      };
      (rank, c.id())
    })
    .collect();
  ordered.sort_by_key(|(rank, _)| *rank);
  *parent.borrow_child_focus_order_mut() =
    ordered.into_iter().map(|(_, id)| id).collect();
  Ok(())
}
fn verify_tree(
  parent: &Container,
  nodes: &[Node],
  matched: &Matches,
) -> bool {
  let children = parent.children();
  if children.len() != nodes.len() {
    return false;
  }
  children.iter().zip(nodes).all(|(c, n)| match n {
    Node::Split {
      direction,
      children,
      ..
    } => c.as_split().is_some_and(|s| {
      s.tiling_direction() == *direction
        && verify_tree(c, children, matched)
    }),
    Node::Window { slot, state, .. } => {
      c.as_window_container().ok().is_some_and(|w| {
        matched.get(slot).is_some_and(|m| m.id() == w.id())
          && w.state() == *state
      })
    }
  })
}
// Verify model geometry separately from container ordering and window
// identity.
fn verify_geometry(parent: &Container, nodes: &[Node]) -> bool {
  let children = parent.children();
  children.len() == nodes.len()
    && children.iter().zip(nodes).all(|(c, n)| match n {
      Node::Split { size, children, .. } => {
        c.as_split().is_some_and(|s| {
          (s.tiling_size() - size).abs() < 0.0001
            && verify_geometry(c, children)
        })
      }
      Node::Window {
        size: Some(size), ..
      } => c
        .as_tiling_container()
        .is_ok_and(|t| (t.tiling_size() - size).abs() < 0.0001),
      Node::Window { placement, .. } => {
        c.as_window_container().is_ok_and(|w| {
          let rect = w.floating_placement();
          [rect.x(), rect.y(), rect.width(), rect.height()] == *placement
        })
      }
    })
}
fn apply(
  s: &Session,
  mut matched: Matches,
  state: &mut WmState,
  config: &UserConfig,
) -> Result<()> {
  validate(s)?;
  if matched.len() != count(s) {
    bail!("Not all windows matched");
  }
  let ids: HashSet<_> = matched.values().map(CommonGetters::id).collect();
  let target_names: HashSet<_> =
    s.workspaces.iter().map(|w| w.name.as_str()).collect();
  // Do not close or rearrange unrelated windows.
  for w in state.windows() {
    if !ids.contains(&w.id())
      && w
        .workspace()
        .is_some_and(|ws| target_names.contains(ws.config().name.as_str()))
    {
      bail!(
        "Extra window '{}' on a target workspace; move it elsewhere first",
        w.native_properties().title
      );
    }
  }
  for w in &s.workspaces {
    if !config.value.workspaces.iter().any(|c| c.name == w.name) {
      bail!("Workspace '{}' absent from config", w.name);
    }
    if !state.monitors().iter().any(|m| m.index() == w.monitor) {
      bail!("Saved monitor missing");
    }
    if state.workspace_by_name(&w.name).is_some_and(|ws| {
      ws.monitor().is_none_or(|m| m.index() != w.monitor)
    }) {
      bail!("Workspace monitor differs; no rearrangement");
    }
  }
  for w in &s.workspaces {
    if state.workspace_by_name(&w.name).is_none() {
      let mon = state
        .monitors()
        .into_iter()
        .find(|m| m.index() == w.monitor);
      activate_workspace(Some(&w.name), mon, state, config)?;
    }
  }
  for ws in &s.workspaces {
    let mut nodes = Vec::new();
    leaves(&ws.children, &mut nodes);
    for n in nodes {
      if let Node::Window {
        slot,
        state: target,
        ..
      } = n
      {
        let w = matched[slot].clone();
        move_window_to_workspace(
          w.clone(),
          WorkspaceTarget::Name(ws.name.clone()),
          state,
          config,
        )?;
        let updated =
          update_window_state(w, target.clone(), state, config)?;
        matched.insert(*slot, updated);
      }
    }
  }
  // Flatten current splits using the WM's own cleanup (breaks Rc cycles).
  // Then unlink the root's children and construct the saved tree.
  for saved in &s.workspaces {
    let ws = state
      .workspace_by_name(&saved.name)
      .context("Workspace vanished")?;
    let parent: Container = ws.clone().into();
    while let Some(split) =
      ws.children().iter().find_map(|c| c.as_split().cloned())
    {
      flatten_split_container(split)?;
    }
    for c in ws.children() {
      *c.borrow_parent_mut() = None;
    }
    *ws.borrow_children_mut() = VecDeque::new();
    *ws.borrow_child_focus_order_mut() = VecDeque::new();
    ws.set_tiling_direction(saved.direction.clone());
    build_nodes(&parent, &saved.children, &matched, config)?;
    if !verify_tree(&parent, &saved.children, &matched) {
      bail!("Tree verification failed: {}", saved.name);
    }
  }
  // Restore the displayed workspace on each monitor, then global active
  // one.
  for saved in s.workspaces.iter().filter(|w| w.displayed) {
    if let Some(ws) = state.workspace_by_name(&saved.name) {
      let c = ws
        .descendant_focus_order()
        .next()
        .unwrap_or_else(|| ws.clone().into());
      set_focused_descendant(&c, None);
    }
  }
  if let Some(ws) = s
    .active
    .as_ref()
    .and_then(|name| state.workspace_by_name(name))
  {
    let c = ws
      .descendant_focus_order()
      .next()
      .unwrap_or_else(|| ws.clone().into());
    set_focused_descendant(&c, None);
  }
  state.pending_sync.clear();
  state
    .pending_sync
    .queue_container_to_redraw(state.root_container.clone())
    .queue_focus_change()
    .queue_all_effects_update();
  for ws in state.workspaces() {
    state.pending_sync.queue_workspace_to_reorder(ws);
  }
  platform_sync(state, config)?;
  for saved in &s.workspaces {
    let ws = state
      .workspace_by_name(&saved.name)
      .context("Workspace disappeared")?;
    let parent = ws.into();
    if !verify_tree(&parent, &saved.children, &matched) {
      bail!("Post-sync tree verification failed");
    }
    if !verify_geometry(&parent, &saved.children) {
      bail!("Post-sync model geometry verification failed");
    }
    log(&format!("TREE VERIFIED: {}", saved.name));
  }
  Ok(())
}

// Only use supported WM move operations when the complete tree cannot be
// built. Unmatched/extra windows are never closed, detached or reassigned.
fn has_extra(s: &Session, matched: &Matches, state: &WmState) -> bool {
  let ids: HashSet<_> = matched.values().map(CommonGetters::id).collect();
  state.windows().iter().any(|w| {
    !ids.contains(&w.id())
      && w.workspace().is_some_and(|ws| {
        s.workspaces
          .iter()
          .any(|saved| saved.name == ws.config().name)
      })
  })
}
// Track only verified placements; unsuccessful slots remain retryable even
// when their window identity has already been matched.
fn record_placements(
  applied: &mut HashMap<usize, Uuid>,
  assignments: &HashMap<usize, Uuid>,
  placed: HashMap<usize, Uuid>,
) {
  applied.retain(|slot, id| assignments.get(slot) == Some(&*id));
  applied.extend(
    placed
      .into_iter()
      .filter(|(slot, id)| assignments.get(slot) == Some(id)),
  );
}

fn apply_partial(
  s: &Session,
  matched: &Matches,
  state: &mut WmState,
  config: &UserConfig,
) -> Result<HashMap<usize, Uuid>> {
  validate(s)?;
  let mut placed = HashMap::new();
  for saved in &s.workspaces {
    let mut nodes = Vec::new();
    leaves(&saved.children, &mut nodes);
    if !nodes.iter().any(
      |n| matches!(n,Node::Window{slot,..} if matched.contains_key(slot)),
    ) {
      continue;
    }
    if !config.value.workspaces.iter().any(|c| c.name == saved.name)
      || !state.monitors().iter().any(|m| m.index() == saved.monitor)
    {
      continue;
    }
    if state.workspace_by_name(&saved.name).is_some_and(|ws| {
      ws.monitor().is_none_or(|m| m.index() != saved.monitor)
    }) {
      continue;
    }
    if state.workspace_by_name(&saved.name).is_none() {
      let mon = state
        .monitors()
        .into_iter()
        .find(|m| m.index() == saved.monitor);
      if let Err(e) =
        activate_workspace(Some(&saved.name), mon, state, config)
      {
        log(&format!("PARTIAL WORKSPACE FAILED {}: {e}", saved.name));
        continue;
      }
    }
    for n in nodes {
      if let Node::Window { slot, .. } = n {
        if let Some(w) = matched.get(slot) {
          match move_window_to_workspace(
            w.clone(),
            WorkspaceTarget::Name(saved.name.clone()),
            state,
            config,
          ) {
            Ok(())
              if w
                .workspace()
                .is_some_and(|ws| ws.config().name == saved.name) =>
            {
              placed.insert(*slot, w.id());
              log(&format!(
                "PARTIAL PLACED slot={slot} workspace={}",
                saved.name
              ));
            }
            Ok(()) => {
              log(&format!("PARTIAL MOVE NOT VERIFIED slot={slot}"))
            }
            Err(e) => {
              log(&format!("PARTIAL MOVE FAILED slot={slot}: {e}"))
            }
          }
        }
      }
    }
  }
  for saved in s.workspaces.iter().filter(|w| w.displayed) {
    if let Some(ws) = state.workspace_by_name(&saved.name).filter(|ws| {
      ws.monitor().is_some_and(|m| m.index() == saved.monitor)
    }) {
      let c = ws
        .descendant_focus_order()
        .next()
        .unwrap_or_else(|| ws.clone().into());
      set_focused_descendant(&c, None);
    }
  }
  if let Some(ws) = s
    .active
    .as_ref()
    .and_then(|name| state.workspace_by_name(name))
  {
    let c = ws
      .descendant_focus_order()
      .next()
      .unwrap_or_else(|| ws.clone().into());
    set_focused_descendant(&c, None);
  }
  state
    .pending_sync
    .queue_container_to_redraw(state.root_container.clone())
    .queue_focus_change()
    .queue_all_effects_update();
  for ws in state.workspaces() {
    state.pending_sync.queue_workspace_to_reorder(ws);
  }
  platform_sync(state, config)?;
  Ok(placed)
}

// Prune missing leaves while retaining direction, ordering and relative
// weights.
fn project_nodes(nodes: &[Node], matched: &HashSet<usize>) -> Vec<Node> {
  let mut out: Vec<Node> = nodes
    .iter()
    .filter_map(|n| match n {
      Node::Window { slot, .. } if matched.contains(slot) => {
        Some(n.clone())
      }
      Node::Window { .. } => None,
      Node::Split {
        size,
        direction,
        children,
        focus_rank,
      } => {
        let children = project_nodes(children, matched);
        (!children.is_empty()).then_some(Node::Split {
          size: *size,
          direction: direction.clone(),
          children,
          focus_rank: *focus_rank,
        })
      }
    })
    .collect();
  let sum: f32 = out
    .iter()
    .filter_map(|n| match n {
      Node::Split { size, .. } => Some(*size),
      Node::Window { size, .. } => *size,
    })
    .sum();
  if sum > 0.0 {
    for n in &mut out {
      match n {
        Node::Split { size, .. }
        | Node::Window {
          size: Some(size), ..
        } => *size /= sum,
        _ => {}
      }
    }
  }
  out
}
fn projected(s: &Session, matched: &Matches) -> Session {
  let mut result = s.clone();
  let slots: HashSet<usize> = matched.keys().copied().collect();
  for ws in &mut result.workspaces {
    ws.children = project_nodes(&ws.children, &slots);
  }
  // Keep the saved displayed and active workspaces even when their
  // apps are still starting. Otherwise the first projected commit can
  // display a different workspace before the saved active one arrives.
  let active = result.active.as_deref();
  result.workspaces.retain(|ws| {
    !ws.children.is_empty() || ws.displayed || active == Some(ws.name.as_str())
  });
  if !result
    .workspaces
    .iter()
    .any(|w| Some(&w.name) == result.active.as_ref())
  {
    result.active = None;
  }
  result
}
#[derive(Clone, Copy)]
struct LaunchBudget {
  attempts: usize,
  limit: usize,
  observed: usize,
  last: Instant,
}
struct Restore {
  snapshot: Session,
  started: Instant,
  launched: HashMap<String, LaunchBudget>,
  applied: HashMap<usize, Uuid>,
  from_backup: bool,
  launch_attempted: bool,
  last_check: Option<Instant>,
}

#[derive(Default, Debug, PartialEq, Eq)]
enum SnapshotState {
  #[default]
  Idle,
  Restoring,
  Partial,
  Approximate,
  Verified,
  UserConfirmed,
  Failed,
}
impl SnapshotState {
  fn permits_autosave(&self) -> bool {
    matches!(self, Self::Idle | Self::Verified | Self::UserConfirmed)
  }
  fn after_apply(
    verified: bool,
    from_backup: bool,
    launch_attempted: bool,
  ) -> Self {
    if verified && !from_backup && !launch_attempted {
      Self::Verified
    } else {
      Self::Approximate
    }
  }
}
type SaveTask = tokio::task::JoinHandle<Result<(Session, bool)>>;
#[derive(Default)]
pub struct NativeSession {
  previous: Option<Session>,
  restore: Option<Restore>,
  dirty: Option<Instant>,
  shrink: Option<Instant>,
  status: SnapshotState,
  pending: Option<SaveTask>,
  shutting_down: bool,
  shutdown_save_result: Option<bool>,
  enabled: bool,
  last_manual: Option<Instant>,
}
impl NativeSession {
  pub fn init(&mut self, config: &UserConfig) {
    // Opt-in: avoids changing behavior when running this build with stock
    // config.
    self.enabled = config
      .path
      .file_name()
      .is_some_and(|n| n == "config.native.yaml");
    if !self.enabled {
      return;
    }
    match storage::load(&directory(config)) {
      Ok(Some(s)) => self.begin(s),
      Ok(None) => self.dirty = Some(Instant::now()),
      Err(e) => {
        self.status = SnapshotState::Failed;
        log(&format!("LOAD FAILED: {e}"));
      }
    }
  }
  fn begin(&mut self, loaded: storage::Loaded) {
    self.previous = Some(loaded.session.clone());
    self.status = SnapshotState::Restoring;
    self.dirty = None;
    self.shrink = None;
    self.restore = Some(Restore {
      snapshot: loaded.session,
      started: Instant::now(),
      launched: HashMap::new(),
      applied: HashMap::new(),
      from_backup: loaded.fallback,
      launch_attempted: false,
      last_check: None,
    });
    log("RESTORE FAST START");
  }
  pub fn request_restore(&mut self, config: &UserConfig) -> Result<()> {
    if !self.enabled {
      bail!("Native session not enabled for this config");
    }

    if self.restore.is_some()
      || self.pending.is_some()
      || self.shutting_down
    {
      bail!("Session persistence is busy or stopping");
    }
    let s = match storage::load(&directory(config)) {
      Ok(Some(s)) => s,
      Ok(None) => bail!("No saved session"),
      Err(err) => {
        self.status = SnapshotState::Failed;
        self.dirty = None;
        return Err(err);
      }
    };
    self.begin(s);
    Ok(())
  }
  pub fn last_manual(&self) -> Option<Instant> {
    self.last_manual
  }
  pub fn mark_dirty(&mut self) {
    if self.enabled
      && (self.status.permits_autosave() || self.pending.is_some())
      && self.dirty.is_none()
    {
      self.dirty = Some(Instant::now());
    }
  }
  // Explicit user layout changes take precedence over unfinished restore.
  // Retain the last known-good snapshot until manual confirmation.
  pub(crate) fn cancel_restore_for_layout_change(&mut self) {
    if self.restore.take().is_some() {
      self.status = SnapshotState::Partial;
      self.dirty = None;
      self.shrink = None;
      log("RESTORE interrupted by explicit layout command; snapshot retained");
    }
  }
  pub fn restoring(&self) -> bool {
    self.enabled && self.restore.is_some()
  }
  pub fn active(&self, paused: bool) -> bool {
    self.pending.is_some()
      || (!self.shutting_down
        && !paused
        && self.enabled
        && (self.restoring()
          || (self.status.permits_autosave() && self.dirty.is_some())))
  }
  pub fn shutdown(&mut self) {
    self.shutting_down = true;
    self.dirty = None;
  }
  /// Give an already admitted write a bounded chance to finish. A blocking
  /// filesystem operation is not cancellable; on timeout keep its handle
  /// and report incomplete cleanup rather than claiming persistence.
  pub async fn drain_shutdown_save(&mut self) -> bool {
    self.shutdown();
    if let Some(result) = self.shutdown_save_result {
      return result;
    }
    let Some(mut task) = self.pending.take() else {
      self.shutdown_save_result = Some(true);
      return true;
    };
    let result = match tokio::time::timeout(
      Duration::from_secs(2),
      &mut task,
    )
    .await
    {
      Ok(result) => self.complete_save(result),
      Err(_) => {
        self.pending = Some(task);
        log("SAVE still pending during shutdown; persistence unconfirmed");
        false
      }
    };
    self.shutdown_save_result = Some(result);
    result
  }
  fn check_save_admission(&self) -> Result<()> {
    if self.shutting_down {
      bail!("Session save unavailable during shutdown");
    }
    if self.restore.is_some() {
      bail!("Restore still active; save after completion");
    }
    if self.pending.is_some() {
      bail!("Session write already in progress");
    }
    Ok(())
  }
  pub fn save(
    &mut self,
    state: &WmState,
    config: &UserConfig,
    manual: bool,
  ) -> Result<()> {
    if !self.enabled {
      bail!("Native session not enabled for this config");
    }
    self.check_save_admission()?;
    if !manual && !self.status.permits_autosave() {
      return Ok(());
    }
    let s = capture(state)?;
    if !manual && self.previous.as_ref() == Some(&s) {
      self.dirty = None;
      self.shrink = None;
      return Ok(());
    }
    if !manual
      && self.previous.as_ref().is_some_and(|p| count(&s) < count(p))
    {
      let start = *self.shrink.get_or_insert_with(Instant::now);
      if start.elapsed() < Duration::from_secs(90) {
        self.dirty = Some(Instant::now());
        return Ok(());
      }
    }
    self.shrink = None;
    if !manual && count(&s) == 0 {
      self.dirty = None;
      return Ok(());
    }
    self.queue_save(directory(config), s, manual);
    Ok(())
  }
  fn queue_save(&mut self, directory: PathBuf, s: Session, manual: bool) {
    self.dirty = None;
    self.pending = Some(tokio::task::spawn_blocking(move || {
      storage::save(&directory, &s, manual)?;
      Ok((s, manual))
    }));
  }
  fn finish_save(&mut self) {
    let mut task = self.pending.take().expect("pending task");
    let result = Future::poll(
      std::pin::Pin::new(&mut task),
      &mut TaskContext::from_waker(Waker::noop()),
    );
    match result {
      Poll::Ready(result) => {
        let _ = self.complete_save(result);
      }
      Poll::Pending => self.pending = Some(task),
    }
  }
  fn complete_save(
    &mut self,
    result: std::result::Result<
      Result<(Session, bool)>,
      tokio::task::JoinError,
    >,
  ) -> bool {
    match result {
      Ok(Ok((s, manual))) => {
        if manual {
          self.last_manual = Some(Instant::now());
          self.status = SnapshotState::UserConfirmed;
        }
        log(&format!(
          "SAVED {}: {} windows, {} workspaces",
          if manual { "manual" } else { "auto" },
          count(&s),
          s.workspaces.len()
        ));
        self.previous = Some(s);
        true
      }
      Ok(Err(err)) => {
        self.status = SnapshotState::Failed;
        self.dirty = None;
        log(&format!("SAVE FAILED: {err:#}"));
        false
      }
      Err(err) => {
        self.status = SnapshotState::Failed;
        self.dirty = None;
        log(&format!("SAVE TASK FAILED: {err}"));
        false
      }
    }
  }
  /// Resolve windows already known to the WM before the next OS layout
  /// commit. This path never launches an app or waits for the timer.
  pub(crate) fn before_sync(state: &mut WmState, config: &UserConfig) {
    if !state.native_session.restoring() || state.is_paused {
      return;
    }
    let mut session = std::mem::take(&mut state.native_session);
    session.tick_inner(state, config, true);
    state.native_session = session;
  }

  pub fn tick(&mut self, state: &mut WmState, config: &UserConfig) {
    self.tick_inner(state, config, false);
  }

  fn tick_inner(
    &mut self,
    state: &mut WmState,
    config: &UserConfig,
    before_sync: bool,
  ) {
    if self.pending.as_ref().is_some_and(|task| task.is_finished()) {
      self.finish_save();
    }
    if !self.enabled
      || state.is_paused
      || self.pending.is_some()
      || self.shutting_down
    {
      return;
    }
    if let Some(mut r) = self.restore.take() {
      // Shown/title events trigger this path; the existing 250 ms timer is
      // a fallback.
      if !before_sync && r
        .last_check
        .is_some_and(|t| t.elapsed() < Duration::from_millis(50))
      {
        self.restore = Some(r);
        return;
      }
      r.last_check = Some(Instant::now());
      let elapsed = r.started.elapsed();
      let timed_out = elapsed >= Duration::from_secs(25);
      let live = live_windows(state);
      let candidates: Vec<_> = live.iter().map(|w| &w.candidate).collect();
      let saved = all_leaves(&r.snapshot);
      let classified =
        classify(&saved, &candidates, elapsed >= Duration::from_secs(2));
      let matched: Matches = saved
        .iter()
        .zip(&classified)
        .filter_map(|(node, (index, _))| {
          let Node::Window { slot, .. } = node else {
            unreachable!()
          };
          Some((*slot, live[(*index)?].window.clone()))
        })
        .collect();
      let assignments: HashMap<_, _> =
        matched.iter().map(|(slot, w)| (*slot, w.id())).collect();
      let complete = matched.len() == saved.len();
      let verified = !timed_out
        && complete
        && !matched.is_empty()
        && classified.iter().all(|(_, q)| *q == MatchQuality::Verified);
      let extra = has_extra(&r.snapshot, &matched, state);
      if complete && !extra {
        self.dirty = None;
        match apply(&r.snapshot, matched, state, config) {
          Ok(()) => {
            self.status = SnapshotState::after_apply(
              verified,
              r.from_backup,
              r.launch_attempted,
            );
            log(&format!(
              "RESTORE tree applied in {} ms; identity={}; state={:?}",
              elapsed.as_millis(),
              if verified { "verified" } else { "approximate" },
              self.status
            ));
          }
          Err(e) => {
            self.status = SnapshotState::Failed;
            log(&format!("RESTORE NOT VERIFIED: {e}"));
          }
        }
        return;
      }
      // Place only new matches. Rebuild the projected tree whenever safe,
      // including missing elevated terminals, rather than waiting for a
      // global deadline.
      if !matched.is_empty() && assignments != r.applied {
        let projected = projected(&r.snapshot, &matched);
        if !has_extra(&projected, &matched, state) {
          match apply(&projected, matched.clone(), state, config) {
            Ok(()) => {
              r.applied = assignments.clone();
              log(&format!(
                "FAST TREE {}/{} in {} ms",
                matched.len(),
                count(&r.snapshot),
                elapsed.as_millis()
              ));
            }
            Err(e) => {
              log(&format!("FAST TREE FAILED: {e}; snapshot retained"));
              self.status = SnapshotState::Failed;
              return;
            }
          }
        } else {
          let fresh: Matches = matched
            .iter()
            .filter(|(slot, w)| r.applied.get(*slot) != Some(&w.id()))
            .map(|(slot, w)| (*slot, w.clone()))
            .collect();
          if !fresh.is_empty() {
            match apply_partial(&r.snapshot, &fresh, state, config) {
              Ok(placed) => {
                log(&format!(
                  "FAST PLACED {}/{} new windows in {} ms",
                  placed.len(),
                  fresh.len(),
                  elapsed.as_millis()
                ));
                record_placements(&mut r.applied, &assignments, placed);
              }
              Err(e) => {
                // No placement is recorded when platform sync failed.
                // Retry unmatched placements within the existing deadline.
                log(&format!("FAST PLACE RETRY: {e}; snapshot retained"));
              }
            }
          }
          r.applied
            .retain(|slot, id| assignments.get(slot) == Some(&*id));
        }
      }
      if timed_out || (complete && r.applied == assignments) {
        for (n, (_, quality)) in saved.iter().zip(&classified) {
          if let Node::Window { slot, app, .. } = n {
            if !matched.contains_key(slot) {
              log(&format!(
                "UNMATCHED slot={slot} app={app} quality={quality:?}"
              ));
            }
          }
        }
        log(&format!(
          "RESTORE PARTIAL: {}/{} matched, {} placed; snapshot retained",
          matched.len(),
          saved.len(),
          r.applied.len()
        ));
        self.status = SnapshotState::Partial;
        self.dirty = None;
        return;
      }
      // Short grace period for Windows' own restore, never a global 5 s
      // delay.
      if before_sync || elapsed < Duration::from_millis(750) {
        self.restore = Some(r);
        return;
      }
      let mut needed = HashMap::<String, usize>::new();
      for n in all_leaves(&r.snapshot) {
        if let Node::Window {
          app,
          title,
          identity,
          ..
        } = n
        {
          if app == "windowsterminal"
            && terminal_role(title, identity.as_ref()) != Some(false)
          {
            continue;
          }
          *needed.entry(app.clone()).or_default() += 1;
        }
      }
      let mut existing = HashMap::<String, usize>::new();
      for w in &candidates {
        if w.app == "windowsterminal"
          && w.identity.as_ref().and_then(|i| i.elevated) != Some(false)
        {
          continue;
        }
        *existing.entry(w.app.clone()).or_default() += 1;
      }
      for (app, num) in needed {
        let have = *existing.get(&app).unwrap_or(&0);
        if have >= num {
          continue;
        }
        let entry =
          r.launched.entry(app.clone()).or_insert(LaunchBudget {
            attempts: 0,
            limit: num.saturating_sub(have),
            observed: have,
            last: Instant::now(),
          });
        if entry.attempts >= entry.limit {
          continue;
        }
        // One in-flight request per app; proceed immediately once it
        // appears, otherwise use a bounded retry interval. Never launch
        // beyond initial deficit.
        if entry.attempts > 0
          && have <= entry.observed
          && entry.last.elapsed() < Duration::from_secs(2)
        {
          continue;
        }
        let extra = have > 0 || entry.attempts > 0;
        r.launch_attempted = true;
        match launch(&app, extra) {
          Ok(()) => {
            entry.attempts += 1;
            entry.observed = have;
            entry.last = Instant::now();
            log(&format!(
              "FAST LAUNCH {app}; missing={}; at={} ms",
              num - have,
              elapsed.as_millis()
            ));
          }
          Err(e) => {
            log(&format!("LAUNCH FAILED {app}: {e}"));
            entry.attempts = entry.limit;
          }
        }
      }
      self.restore = Some(r);
    } else if self
      .dirty
      .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
    {
      if let Err(e) = self.save(state, config, false) {
        self.status = SnapshotState::Failed;
        self.dirty = None;
        log(&format!("AUTOSAVE FAILED: {e}; manual save required"));
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  fn win(slot: usize, size: f32) -> Node {
    Node::Window {
      slot,
      app: "test".into(),
      title: slot.to_string(),
      size: Some(size),
      state: WindowState::Tiling,
      placement: [0; 4],
      focus_rank: slot,
      identity: None,
    }
  }
  #[test]
  fn phase1_user_layout_change_keeps_snapshot_protected() {
    let saved = Session {
      version: 1,
      active: None,
      workspaces: Vec::new(),
    };
    let mut session = NativeSession {
      previous: Some(saved.clone()),
      restore: Some(Restore {
        snapshot: saved.clone(),
        started: Instant::now(),
        launched: HashMap::new(),
        applied: HashMap::new(),
        from_backup: false,
        launch_attempted: false,
        last_check: None,
      }),
      status: SnapshotState::Restoring,
      enabled: true,
      ..NativeSession::default()
    };
    session.cancel_restore_for_layout_change();
    session.mark_dirty();
    assert!(!session.restoring());
    assert_eq!(session.previous.as_ref(), Some(&saved));
    assert_eq!(session.status, SnapshotState::Partial);
    assert!(session.dirty.is_none());
  }
  #[tokio::test]
  async fn phase1c_shutdown_drains_admitted_save_without_admitting_another(
  ) {
    let saved = Session {
      version: 1,
      active: None,
      workspaces: Vec::new(),
    };
    let expected = saved.clone();
    let mut session = NativeSession {
      pending: Some(tokio::spawn(async move { Ok((saved, true)) })),
      enabled: true,
      ..NativeSession::default()
    };
    assert!(session.drain_shutdown_save().await);
    assert_eq!(session.previous.as_ref(), Some(&expected));
    assert_eq!(session.status, SnapshotState::UserConfirmed);
    assert!(session.pending.is_none());
    assert!(session.check_save_admission().is_err());
    assert!(session.drain_shutdown_save().await);
  }
  #[tokio::test]
  async fn phase1c_shutdown_write_failure_is_not_success() {
    let mut session = NativeSession {
      pending: Some(tokio::spawn(async {
        Err(anyhow::anyhow!("injected write failure"))
      })),
      ..NativeSession::default()
    };
    assert!(!session.drain_shutdown_save().await);
    assert_eq!(session.status, SnapshotState::Failed);
    assert!(session.previous.is_none());
    assert!(session.check_save_admission().is_err());
    assert!(!session.drain_shutdown_save().await);
  }
  #[tokio::test]
  async fn phase1c_shutdown_pending_write_does_not_claim_success() {
    let mut session = NativeSession {
      pending: Some(tokio::spawn(std::future::pending::<
        Result<(Session, bool)>,
      >())),
      ..NativeSession::default()
    };
    assert!(!session.drain_shutdown_save().await);
    assert!(session.previous.is_none());
    assert!(!session.drain_shutdown_save().await);
    let task = session.pending.take().unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
  }
  #[test]
  fn legacy_terminal_roles() {
    assert_eq!(terminal_role("Windows PowerShell", None), Some(false));
    assert_eq!(
      terminal_role("Administrator: Windows PowerShell", None),
      Some(true)
    );
    assert_eq!(terminal_role("custom title", None), None);
    let old:LiveIdentity=serde_json::from_str(r#"{"hwnd":1,"pid":2,"process_created":3,"class_name":"CASCADIA_HOSTING_WINDOW_CLASS"}"#).unwrap();
    assert_eq!(old.elevated, None);
    let mut new = old.clone();
    new.elevated = Some(true);
    assert!(old.same_lifetime(&new));
    assert_eq!(
      terminal_role("Windows PowerShell", Some(&new)),
      Some(true)
    );
    new.process_created += 1;
    assert!(!old.same_lifetime(&new));
  }
  #[test]
  fn nested_roundtrip() {
    let s = Session {
      version: 1,
      active: Some("1".into()),
      workspaces: vec![SavedWorkspace {
        name: "1".into(),
        monitor: 0,
        displayed: true,
        direction: TilingDirection::Horizontal,
        children: vec![
          win(0, 0.5),
          Node::Split {
            size: 0.5,
            direction: TilingDirection::Vertical,
            children: vec![win(1, 0.5), win(2, 0.5)],
            focus_rank: 1,
          },
        ],
      }],
    };
    validate(&s).unwrap();
    assert_eq!(
      s,
      serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap()
    );
    assert_eq!(count(&s), 3);
  }
  #[test]
  fn direct_session_projection_keeps_saved_visible_empty_workspace() {
    let saved = Session {
      version: 1,
      active: Some("3".into()),
      workspaces: vec![
        SavedWorkspace { name: "1".into(), monitor: 0, displayed: false,
          direction: TilingDirection::Horizontal, children: vec![win(0, 1.0)] },
        SavedWorkspace { name: "3".into(), monitor: 0, displayed: true,
          direction: TilingDirection::Vertical, children: vec![win(1, 1.0)] },
      ],
    };
    let result = projected(&saved, &Matches::new());
    assert_eq!(result.workspaces.len(), 1);
    assert_eq!(result.workspaces[0].name, "3");
    assert!(result.workspaces[0].children.is_empty());
    assert_eq!(result.active.as_deref(), Some("3"));
    validate(&result).unwrap();
  }

  #[test]
  fn projected_layout_keeps_relative_weights_and_order() {
    let nodes = vec![
      win(0, 0.3),
      Node::Split {
        size: 0.4,
        direction: TilingDirection::Vertical,
        children: vec![win(1, 0.25), win(2, 0.75)],
        focus_rank: 1,
      },
      win(3, 0.3),
    ];
    let kept = HashSet::from([0usize, 2]);
    let projected = project_nodes(&nodes, &kept);
    validate_nodes(&projected, 0, &mut HashSet::new()).unwrap();
    assert_eq!(projected.len(), 2);
    assert!(
      matches!(&projected[0],Node::Window{slot:0,size:Some(v),..} if (*v-3.0/7.0).abs()<0.0001)
    );
    assert!(
      matches!(&projected[1],Node::Split{size,children,..} if (*size-4.0/7.0).abs()<0.0001 && matches!(&children[0],Node::Window{slot:2,size:Some(v),..} if (*v-1.0).abs()<0.0001))
    );
  }
  #[test]
  fn rejects_duplicate_slots() {
    assert!(validate_nodes(
      &[win(0, 0.5), win(0, 0.5)],
      0,
      &mut HashSet::new()
    )
    .is_err());
  }
  #[test]
  fn rejects_bad_sizes() {
    assert!(validate_nodes(
      &[win(0, 0.2), win(1, 0.2)],
      0,
      &mut HashSet::new()
    )
    .is_err());
  }
}

#[cfg(test)]
#[path = "session_a09_tests.rs"]
mod a09_tests;
