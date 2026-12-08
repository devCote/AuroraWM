use wm_platform::Rect;

/// Represents the corner of a monitor that a window should be hidden in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HideCorner {
  BottomLeft,
  BottomRight,
}

const VISIBLE_SLIVER_PX: i32 = 1;

impl HideCorner {
  /// Positions a frame with a one-pixel intersection at the working-area corner.
  #[must_use]
  pub fn hidden_frame(self, work_area: &Rect, frame: &Rect) -> Rect {
    let x = match self {
      Self::BottomLeft => {
        work_area.left + VISIBLE_SLIVER_PX - frame.width()
      }
      Self::BottomRight => work_area.right - VISIBLE_SLIVER_PX,
    };
    Rect::from_xy(
      x,
      work_area.bottom - VISIBLE_SLIVER_PX,
      frame.width(),
      frame.height(),
    )
  }

  /// Recognizes hidden frames, allowing OS adjustments to the position.
  #[must_use]
  pub fn contains_hidden_frame(work_area: &Rect, frame: &Rect) -> bool {
    let left =
      frame.right.abs_diff(work_area.left + VISIBLE_SLIVER_PX) <= 1;
    let right =
      frame.left.abs_diff(work_area.right - VISIBLE_SLIVER_PX) <= 1;
    // macOS may clamp the title bar to the work area.
    (left || right) && frame.top.abs_diff(work_area.bottom) <= 55
  }
}
