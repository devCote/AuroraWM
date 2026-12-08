use tracing::info;
use wm_common::{DisplayState, HideMethod};
use wm_platform::NativeWindow;

use crate::{
  commands::window::manage_window, traits::WindowGetters,
  user_config::UserConfig, wm_state::WmState,
};

pub fn handle_window_shown(
  native_window: NativeWindow,
  state: &mut WmState,
  config: &mut UserConfig,
) -> anyhow::Result<()> {
  let found_window = state.window_from_native(&native_window);
  #[cfg(windows)]
  let found_window = match found_window {
    Some(window)
      if window
        .native_properties()
        .recovery
        .is_some_and(|record| !record.same_generation(&native_window)) =>
    {
      // A new window can reuse an HWND before the queued destroy arrives.
      // Detach the stale container before registering a new generation.
      crate::commands::window::unmanage_window(window, state)?;
      None
    }
    found => found,
  };

  if let Some(window) = found_window {
    info!("Window shown: {window}");

    // Update display state if window is already managed.
    if config.value.general.hide_method != HideMethod::PlaceInCorner
      && window.display_state() == DisplayState::Showing
    {
      window.set_display_state(DisplayState::Shown);
    } else {
      state.pending_sync.queue_container_to_redraw(window);
    }
  } else {
    // If the window is not managed, manage it.
    manage_window(native_window, None, state, config)?;
  }

  Ok(())
}
