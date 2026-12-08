use std::path::PathBuf;

use tokio::sync::mpsc;
use uuid::Uuid;
use wm_common::{
  FloatingStateConfig, GapsConfig, TilingDirection, WindowState,
  WorkspaceConfig,
};
use wm_platform::{
  Direction, Display, EventLoop, NativeWindow, NativeWindowWindowsExt,
  Rect, RectDelta,
};

use super::focus_in_direction;
use crate::{
  commands::{
    container::{attach_container, set_focused_descendant},
    workspace::focus_workspace,
  },
  models::{
    Container, Monitor, NativeMonitorProperties, NativeWindowProperties,
    SplitContainer, TilingWindow, Workspace, WorkspaceTarget,
  },
  traits::{CommonGetters, TilingDirectionGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

fn workspace(name: &str, direction: TilingDirection) -> Workspace {
  Workspace::new(
    WorkspaceConfig {
      name: name.into(),
      display_name: None,
      bind_to_monitor: None,
      keep_alive: true,
    },
    GapsConfig::default(),
    direction,
  )
}

fn window() -> TilingWindow {
  let frame = Rect::from_xy(0, 0, 100, 100);
  TilingWindow::new(
    None,
    NativeWindow::from_handle(0),
    NativeWindowProperties {
      title: String::new(),
      class_name: String::new(),
      process_name: String::new(),
      frame: frame.clone(),
      is_minimized: false,
      is_maximized: false,
      is_resizable: true,
      shadow_borders: RectDelta::zero(),
      recovery: None,
    },
    None,
    RectDelta::zero(),
    frame,
    false,
    GapsConfig::default(),
    Vec::new(),
    None,
  )
}

fn floating_window() -> Container {
  window()
    .to_non_tiling(
      WindowState::Floating(FloatingStateConfig::default()),
      None,
    )
    .into()
}

// Remove links from the fixture before WmState::drop can sync test windows
// with the OS. This also breaks the Rc cycles on assertion failure.
struct TestTree(Container);

impl Drop for TestTree {
  fn drop(&mut self) {
    fn clear_children(parent: &Container) {
      for child in parent.borrow_children_mut().drain(..) {
        *child.borrow_parent_mut() = None;
        clear_children(&child);
      }
      parent.borrow_child_focus_order_mut().clear();
    }

    clear_children(&self.0);
  }
}

// Check the iterator within a fixed budget before invoking code that
// searches to exhaustion. A future loss of progress fails instead of
// hanging.
fn assert_finite_history(parent: &impl CommonGetters) {
  let limit = parent.borrow_child_focus_order().len() + 1;
  assert!(parent.child_focus_order().take(limit).count() < limit);
}

#[test]
fn perpendicular_focus_skips_stale_ids_and_consecutive_floating_windows() {
  let workspace = workspace("1", TilingDirection::Vertical);
  let tree = TestTree(workspace.clone().into());
  attach_container(&floating_window(), &tree.0, None).unwrap();
  attach_container(&floating_window(), &tree.0, None).unwrap();
  let tiled: Container = window().into();
  attach_container(&tiled, &tree.0, None).unwrap();
  workspace
    .borrow_child_focus_order_mut()
    .push_front(Uuid::nil());

  assert_finite_history(&workspace);
  assert_eq!(
    workspace
      .descendant_in_direction(&Direction::Left)
      .map(|w| w.id()),
    Some(tiled.id()),
  );
}

#[test]
fn perpendicular_focus_returns_none_for_a_floating_only_workspace() {
  let workspace = workspace("1", TilingDirection::Vertical);
  let tree = TestTree(workspace.clone().into());
  for _ in 0..2 {
    attach_container(&floating_window(), &tree.0, None).unwrap();
  }

  assert_finite_history(&workspace);
  assert!(workspace
    .descendant_in_direction(&Direction::Right)
    .is_none());
}

#[test]
fn nested_splits_keep_edge_order_and_perpendicular_focus_history() {
  for (outer, inner) in [
    (TilingDirection::Horizontal, TilingDirection::Horizontal),
    (TilingDirection::Vertical, TilingDirection::Vertical),
    (TilingDirection::Horizontal, TilingDirection::Vertical),
    (TilingDirection::Vertical, TilingDirection::Horizontal),
  ] {
    let workspace = workspace("1", outer.clone());
    let tree = TestTree(workspace.clone().into());
    let split: Container =
      SplitContainer::new(outer.clone(), GapsConfig::default()).into();
    let nested: Container =
      SplitContainer::new(inner.clone(), GapsConfig::default()).into();
    let first: Container = window().into();
    let last: Container = window().into();
    attach_container(&split, &tree.0, None).unwrap();
    attach_container(&nested, &split, None).unwrap();
    attach_container(&first, &nested, None).unwrap();
    attach_container(&last, &nested, None).unwrap();
    set_focused_descendant(&last, None);

    for direction in [
      Direction::Left,
      Direction::Right,
      Direction::Up,
      Direction::Down,
    ] {
      let target = match (&inner, &direction) {
        (TilingDirection::Horizontal, Direction::Left)
        | (TilingDirection::Vertical, Direction::Up) => first.id(),
        _ => last.id(),
      };
      assert_eq!(
        workspace
          .descendant_in_direction(&direction)
          .map(|w| w.id()),
        Some(target),
        "{outer:?} / {inner:?} / {direction:?}",
      );
    }
  }
}

fn monitor(display: &Display, name: &str, x: i32, y: i32) -> Container {
  let bounds = Rect::from_xy(x, y, 1000, 800);
  Monitor::new(
    display.clone(),
    NativeMonitorProperties {
      handle: 0,
      hardware_id: None,
      device_path: None,
      device_name: name.into(),
      working_area: bounds.clone(),
      bounds,
      dpi: 96,
      scale_factor: 1.0,
    },
  )
  .into()
}

#[test]
fn directional_focus_crosses_monitors_and_workspace_focus_restores_history(
) {
  // Creates only this test process's hidden message window. No WM loop,
  // IPC listener, WinEvent hook, or platform_sync is started.
  let (_event_loop, dispatcher) = EventLoop::new().unwrap();
  let display = dispatcher.primary_display().unwrap();
  let mut state = WmState::new(
    dispatcher,
    mpsc::unbounded_channel().0,
    mpsc::unbounded_channel().0,
  );
  let tree = TestTree(state.root_container.clone().into());

  let origin_monitor = monitor(&display, "origin", 0, 0);
  let origin: Container =
    workspace("1", TilingDirection::Horizontal).into();
  let origin_window: Container = window().into();
  attach_container(&origin_monitor, &tree.0, None).unwrap();
  attach_container(&origin, &origin_monitor, None).unwrap();
  attach_container(&origin_window, &origin, None).unwrap();
  let alternate: Container =
    workspace("2", TilingDirection::Vertical).into();
  let remembered: Container = floating_window();
  attach_container(&alternate, &origin_monitor, None).unwrap();
  attach_container(&remembered, &alternate, None).unwrap();

  for (name, direction, x, y, axis) in [
    ("3", Direction::Left, -1000, 0, TilingDirection::Vertical),
    ("4", Direction::Right, 1000, 0, TilingDirection::Vertical),
    ("5", Direction::Up, 0, -800, TilingDirection::Horizontal),
    ("6", Direction::Down, 0, 800, TilingDirection::Horizontal),
  ] {
    let target_monitor = monitor(&display, name, x, y);
    let target_workspace: Container = workspace(name, axis).into();
    let floating = floating_window();
    let tiled: Container = window().into();
    attach_container(&target_monitor, &tree.0, None).unwrap();
    attach_container(&target_workspace, &target_monitor, None).unwrap();
    attach_container(&floating, &target_workspace, None).unwrap();
    attach_container(&tiled, &target_workspace, None).unwrap();
    for _ in 0..2 {
      set_focused_descendant(&floating, None);
      set_focused_descendant(&origin_window, None);
      assert_finite_history(&target_workspace);
      focus_in_direction(&origin_window, &direction, &mut state).unwrap();
      assert_eq!(
        state.focused_container().map(|c| c.id()),
        Some(tiled.id())
      );
      focus_in_direction(&tiled, &direction.inverse(), &mut state)
        .unwrap();
      assert_eq!(
        state.focused_container().map(|c| c.id()),
        Some(origin_window.id())
      );
    }
  }

  let split: Container =
    SplitContainer::new(TilingDirection::Vertical, GapsConfig::default())
      .into();
  let first: Container = window().into();
  let last: Container = window().into();
  attach_container(&split, &origin, None).unwrap();
  attach_container(&first, &split, None).unwrap();
  attach_container(&last, &split, None).unwrap();
  set_focused_descendant(&last, None);
  set_focused_descendant(&origin_window, None);
  focus_in_direction(&origin_window, &Direction::Right, &mut state)
    .unwrap();
  assert_eq!(state.focused_container().map(|c| c.id()), Some(last.id()));
  focus_in_direction(&last, &Direction::Left, &mut state).unwrap();
  assert_eq!(
    state.focused_container().map(|c| c.id()),
    Some(origin_window.id()),
  );

  let sample = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    .join("../../resources/assets/sample-config.yaml");
  assert!(sample.is_file(), "The existing sample config is required");
  let config = UserConfig::new(Some(sample)).unwrap();
  for (name, expected) in [
    ("2", remembered.id()),
    ("1", origin_window.id()),
    ("2", remembered.id()),
  ] {
    focus_workspace(
      WorkspaceTarget::Name(name.into()),
      &mut state,
      &config,
    )
    .unwrap();
    assert_eq!(state.focused_container().map(|c| c.id()), Some(expected));
    let monitor = origin_monitor.as_monitor().unwrap();
    assert_eq!(monitor.displayed_workspace().unwrap().config().name, name);
  }
}

#[test]
fn focus_mode_preserves_nested_layout_and_reconciles_focus() {
  use crate::traits::PositionGetters;
  let (_event_loop, dispatcher) = EventLoop::new().unwrap();
  let display = dispatcher.primary_display().unwrap();
  let mut state = WmState::new(dispatcher, mpsc::unbounded_channel().0, mpsc::unbounded_channel().0);
  let tree = TestTree(state.root_container.clone().into());
  let monitor = monitor(&display, "focus-test", 0, 0);
  let ws = workspace("1", TilingDirection::Horizontal);
  let workspace: Container = ws.clone().into();
  let split: Container = SplitContainer::new(TilingDirection::Vertical, GapsConfig::default()).into();
  let target: Container = window().into();
  let sibling: Container = window().into();
  let side: Container = window().into();
  attach_container(&monitor, &tree.0, None).unwrap();
  attach_container(&workspace, &monitor, None).unwrap();
  attach_container(&side, &workspace, None).unwrap();
  attach_container(&split, &workspace, None).unwrap();
  attach_container(&target, &split, None).unwrap();
  attach_container(&sibling, &split, None).unwrap();
  set_focused_descendant(&target, None);
  let layout = || [target.clone(), sibling.clone(), side.clone()].map(|c| (c.id(), c.parent().unwrap().id(), c.to_rect().unwrap()));
  let before = layout();
  state.enter_focus_mode(ws.clone(), target.id());
  assert_eq!(state.focus_mode, Some((ws.id(), target.id())));
  assert_eq!(layout(), before);
  assert!(!state.reconcile_focus_mode());
  assert!(state.focus_owns_geometry(target.id(), false));
  assert!(state.leave_focus_mode());
  assert_eq!(layout(), before);
  assert!(state.focus_owns_geometry(target.id(), false));
  state.enter_focus_mode(ws, target.id());
  set_focused_descendant(&sibling, None);
  assert!(state.reconcile_focus_mode());
  assert!(state.focus_mode.is_none());
  assert_eq!(layout(), before);
}
