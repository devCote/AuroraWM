use anyhow::Context;
use wm_common::WindowState;
#[cfg(windows)]
use crate::traits::PositionGetters;

use crate::{
  commands::container::{
    detach_container, flatten_child_split_containers,
  },
  models::WindowContainer,
  traits::{CommonGetters, WindowGetters},
  wm_state::WmState,
};

#[allow(clippy::needless_pass_by_value)]
pub fn ignore_window(
  window: WindowContainer,
  state: &mut WmState,
) -> anyhow::Result<()> {
  #[cfg(windows)]
  if state.focus_mode.is_some_and(|(workspace, target)| target == window.id()
    || (window.workspace().is_some_and(|ws| ws.id() == workspace)
      && matches!(window.display_state(), wm_common::DisplayState::Hiding | wm_common::DisplayState::Hidden))) {
    // A rule can ignore a cloaked sibling. Uncloak before retiring its
    // recovery generation; do not strand an ignored window off-screen.
    if let Some(record) = window.native_properties().recovery {
      if !record.restore(&window.native(), window.to_rect().ok().as_ref()) {
        anyhow::bail!("Cannot safely release Focus Mode window before ignore");
      }
    } else {
      anyhow::bail!("Missing recovery record for Focus Mode window");
    }
    state.leave_focus_mode();
  }
  // Create iterator of parent, grandparent, and great-grandparent.
  let ancestors = window.ancestors().take(3).collect::<Vec<_>>();

  state.ignored_windows.push(window.native().clone());
  detach_container(window.clone().into())?;
  #[cfg(windows)]
  if let Some(record) = window.native_properties().recovery {
    if state.global_opacity.is_some() {
      crate::native_appearance::restore_window(&window, &record);
    }
    if !record.retire(&window.native())
      && record.same_generation(&window.native())
    {
      tracing::warn!("Failed to retire window recovery generation");
    }
  }

  // After detaching the container, flatten any redundant split containers.
  // For example, in the layout V[1 H[2]] where container 1 is detached to
  // become V[H[2]], this will then need to be flattened to V[2].
  for ancestor in ancestors.iter().rev() {
    flatten_child_split_containers(ancestor)?;
  }

  // Sibling containers need to be redrawn if the window was tiling.
  if window.state() == WindowState::Tiling {
    let ancestor_to_redraw = ancestors
      .into_iter()
      .find(|ancestor| !ancestor.is_detached())
      .context("No ancestor to redraw.")?;

    state
      .pending_sync
      .queue_containers_to_redraw(ancestor_to_redraw.tiling_children());
  }

  Ok(())
}
