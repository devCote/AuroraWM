use anyhow::Context;
use wm_common::try_warn;

use crate::{
  commands::monitor::{
    add_monitor, move_bounded_workspaces_to_new_monitor, remove_monitor,
    sort_monitors, update_monitor,
  },
  models::{Monitor, NativeMonitorProperties},
  traits::{CommonGetters, PositionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn handle_display_settings_changed(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  tracing::info!("Display settings changed.");

  // Ignore the event if retrieval of the displays or their properties
  // fails (can happen transiently during sleep/wake).
  let displays = try_warn!(state
    .dispatcher
    .sorted_displays()
    .map_err(anyhow::Error::from)
    .and_then(|displays| {
      displays
        .into_iter()
        .map(|display| {
          let properties = NativeMonitorProperties::try_from(&display)?;
          Ok((display, properties))
        })
        .try_collect::<Vec<_>>()
    }));

  // A top AppBar reservation changes only work areas, not physical displays.
  // Keep floating placements and split ratios intact on this path.
  #[cfg(windows)]
  {
    let monitors = state.monitors();
    let same_topology = monitors.len() == displays.len() && displays.iter().all(|(display, props)| {
      monitors.iter().any(|m| {
        let old = m.native_properties();
        m.native() == *display && old.handle == props.handle && old.bounds == props.bounds
          && old.dpi == props.dpi && old.scale_factor == props.scale_factor
          && old.device_path == props.device_path && old.device_name == props.device_name
          && old.hardware_id == props.hardware_id
      })
    });
    if same_topology && displays.iter().any(|(d, p)| monitors.iter().any(|m| {
      m.native() == *d && m.native_properties().working_area != p.working_area
    })) {
      for (display, props) in displays {
        if let Some(monitor) = monitors.iter().find(|m| m.native() == display) {
          if monitor.native_properties().working_area != props.working_area {
            update_monitor(monitor, &display, props, state)?;
            state.pending_sync.queue_container_to_redraw(monitor.clone());
          }
        }
      }
      return Ok(());
    }
  }

  let mut pending_monitors = state.monitors();
  let mut unmatched_displays = Vec::new();

  // Match each display to an existing monitor and update it.
  for (display, properties) in displays {
    match find_matching_monitor(&pending_monitors, &properties) {
      Some((monitor, index)) => {
        update_monitor(monitor, &display, properties, state)?;
        pending_monitors.remove(index);
      }
      None => unmatched_displays.push((display, properties)),
    }
  }

  let mut new_monitors: Vec<Monitor> = Vec::new();

  // Pair unmatched displays with unmatched monitors, or add new ones.
  for (display, properties) in unmatched_displays {
    if pending_monitors.is_empty() {
      let monitor = add_monitor(display, properties, state)?;
      new_monitors.push(monitor);
    } else {
      let monitor = pending_monitors.remove(0);
      update_monitor(&monitor, &display, properties, state)?;
    }
  }

  // Remove monitors that no longer have a corresponding display and move
  // their workspaces to other monitors.
  //
  // Prevent removal of the last monitor (i.e. for when all monitors are
  // disconnected). This will cause the WM's monitors to temporarily
  // mismatch the OS monitor state, however, it'll be updated correctly
  // when a new monitor is connected again.
  for monitor in pending_monitors {
    if state.monitors().len() > 1 {
      remove_monitor(monitor, state, config)?;
    }
  }

  #[cfg(windows)]
  for monitor in state.monitors() {
    let bounds = monitor.native_properties().bounds;
    monitor.set_bar_hidden(state.bar_layout_hidden && bounds.left == 0 && bounds.top == 0);
  }

  // Sort monitors by position.
  sort_monitors(&state.root_container)?;

  for new_monitor in new_monitors {
    move_bounded_workspaces_to_new_monitor(&new_monitor, state, config)?;
  }

  for window in state.windows() {
    // Display setting changes can spread windows out sporadically, so mark
    // all windows as needing a DPI adjustment (just in case).
    window.set_has_pending_dpi_adjustment(true);

    // Need to update floating position of moved windows when a monitor is
    // disconnected or if the primary display is changed. The primary
    // display dictates the position of 0,0.
    let workspace = window.workspace().context("No workspace.")?;

    let should_recenter = if window.has_custom_floating_placement() {
      let workspace_rect = workspace.to_rect()?;

      // Keep the placement if it still intersects the workspace, since
      // `PlatformEvent::DisplaySettingsChanged` can be triggered by
      // non-monitor changes (e.g. unplugging a USB device).
      window
        .floating_placement()
        .intersection_area(&workspace_rect)
        == 0
    } else {
      true
    };

    if should_recenter {
      window.set_floating_placement(
        window
          .floating_placement()
          .translate_to_center(&workspace.to_rect()?),
      );
    }
  }

  // Redraw full container tree.
  state
    .pending_sync
    .queue_container_to_redraw(state.root_container.clone());

  Ok(())
}

/// Owner-thread acknowledgement of the actual AppBar reservation change.
/// Refresh only work areas and the bar-specific gap; do not recenter floats.
#[cfg(windows)]
pub fn refresh_bar_layout(state: &mut WmState, config: &UserConfig, hidden: bool) -> anyhow::Result<()> {
  state.bar_layout_hidden = hidden;
  for monitor in state.monitors() {
    let mut props = monitor.native_properties();
    let primary = props.bounds.left == 0 && props.bounds.top == 0;
    let gap_changed = monitor.set_bar_hidden(hidden && primary);
    let native = monitor.native();
    let area_changed = match native.working_area() {
      Ok(area) if area != props.working_area => {
        props.working_area = area;
        update_monitor(&monitor, &native, props, state)?;
        true
      }
      Ok(_) => false,
      Err(err) => { tracing::warn!("Unable to refresh monitor work area: {err}"); false }
    };
    if area_changed || gap_changed { state.pending_sync.queue_container_to_redraw(monitor); }
  }
  if !state.is_paused && state.pending_sync.has_changes() {
    crate::commands::general::platform_sync(state, config)?;
  }
  Ok(())
}

/// Finds the monitor matching the given display properties.
///
/// Returns the monitor and its index within the list of monitors.
fn find_matching_monitor<'a>(
  monitors: &'a [Monitor],
  properties: &NativeMonitorProperties,
) -> Option<(&'a Monitor, usize)> {
  monitors.iter().enumerate().find_map(|(index, monitor)| {
    let existing = monitor.native_properties();

    let is_match = {
      #[cfg(target_os = "macos")]
      {
        existing.device_uuid == properties.device_uuid
      }

      // On Windows, match the monitor by:
      // 1. Its handle
      // 2. Its device path
      // 3. Its hardware ID (if unique)
      //
      // Monitor handles and device paths are unique, but can change over
      // time. The hardware ID is not guaranteed to be unique, so we
      // match against that last.
      #[cfg(target_os = "windows")]
      {
        existing.handle == properties.handle
          || existing.device_path.as_deref().is_some_and(|device_path| {
            properties.device_path.as_deref() == Some(device_path)
          })
          || existing.hardware_id.as_deref().is_some_and(|hardware_id| {
            let is_unique = monitors
              .iter()
              .filter(|other_monitor| {
                other_monitor.native_properties().hardware_id.as_deref()
                  == Some(hardware_id)
              })
              .count()
              == 1;

            is_unique
              && properties.hardware_id.as_deref() == Some(hardware_id)
          })
      }
    };

    is_match.then_some((monitor, index))
  })
}
