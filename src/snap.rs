//! Window snapping geometry for the region overlay.
//!
//! The overlay enumerates top-level windows once, when it opens. This module turns that
//! top-to-bottom list into frame-local rectangles and answers "which window is under the
//! pointer" with a short linear scan, so pointer moves never allocate or call into Windows.

use crate::frame::{PhysicalPoint, PhysicalRect};

/// How far (in pixels) the pointer may move between press and release for the gesture to still
/// count as a click that snaps to the hovered window instead of a free drag.
pub const CLICK_SLOP: i32 = 4;

/// A window rectangle in frame-local pixels, already clipped to the captured area.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl SnapRect {
    fn contains(self, x: i32, y: i32) -> bool {
        let right = i64::from(self.x) + i64::from(self.width);
        let bottom = i64::from(self.y) + i64::from(self.height);
        x >= self.x && y >= self.y && i64::from(x) < right && i64::from(y) < bottom
    }
}

/// Visible top-level windows over one captured frame, topmost first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SnapTargets {
    rects: Vec<SnapRect>,
}

impl SnapTargets {
    /// No windows: snapping is off.
    #[must_use]
    pub const fn empty() -> Self {
        Self { rects: Vec::new() }
    }

    /// Clips `windows` (desktop coordinates, topmost first) to the frame at `origin` with the
    /// given size and converts them to frame-local coordinates. Windows that miss the frame are
    /// dropped; the order is kept so the first hit is the topmost window.
    #[must_use]
    pub fn from_windows(
        origin: PhysicalPoint,
        width: u32,
        height: u32,
        windows: &[PhysicalRect],
    ) -> Self {
        let frame_right = i64::from(width);
        let frame_bottom = i64::from(height);
        let rects = windows
            .iter()
            .filter_map(|window| {
                let left = (i64::from(window.x()) - i64::from(origin.x())).max(0);
                let top = (i64::from(window.y()) - i64::from(origin.y())).max(0);
                let right = (window.right() - i64::from(origin.x())).min(frame_right);
                let bottom = (window.bottom() - i64::from(origin.y())).min(frame_bottom);
                if right <= left || bottom <= top {
                    return None;
                }
                Some(SnapRect {
                    x: i32::try_from(left).ok()?,
                    y: i32::try_from(top).ok()?,
                    width: u32::try_from(right - left).ok()?,
                    height: u32::try_from(bottom - top).ok()?,
                })
            })
            .collect();
        Self { rects }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// The topmost window containing the frame-local point, if any.
    #[must_use]
    pub fn topmost_at(&self, x: i32, y: i32) -> Option<SnapRect> {
        self.rects.iter().copied().find(|rect| rect.contains(x, y))
    }
}

/// The hover and click state of window snapping during the selection phase.
///
/// Before the button goes down the window under the pointer is highlighted. Pressing on it
/// remembers that window; if the pointer then stays within CLICK_SLOP the release selects the
/// window, and once it moves farther the gesture becomes an ordinary free drag.
#[derive(Clone, Debug, Default)]
pub struct SnapState {
    targets: SnapTargets,
    hover: Option<SnapRect>,
    press: Option<SnapRect>,
}

impl SnapState {
    #[must_use]
    pub fn new(targets: SnapTargets) -> Self {
        Self {
            targets,
            hover: None,
            press: None,
        }
    }

    /// Feeds a pointer move. anchor is where the button went down, if it is down. Returns
    /// whether the highlighted window changed, so the caller knows to repaint.
    pub fn pointer_moved(&mut self, cursor: (i32, i32), anchor: Option<(i32, i32)>) -> bool {
        let before = self.highlighted(anchor.is_some());
        match anchor {
            Some(anchor) if !is_click(anchor, cursor) => self.press = None,
            Some(_) => {}
            None => self.hover = self.targets.topmost_at(cursor.0, cursor.1),
        }
        before != self.highlighted(anchor.is_some())
    }

    /// The button went down: a window under the pointer becomes the click candidate.
    pub fn pressed(&mut self) {
        self.press = self.hover;
    }

    /// The button came up. Returns the window to select when this was a click on one.
    pub fn released(&mut self) -> Option<SnapRect> {
        self.press.take()
    }

    /// The window to draw as the pending selection, if any.
    #[must_use]
    pub fn highlighted(&self, button_down: bool) -> Option<SnapRect> {
        if button_down {
            self.press
        } else {
            self.hover
        }
    }
}

/// Whether a press at `anchor` and release at `release` is a click rather than a drag.
#[must_use]
pub fn is_click(anchor: (i32, i32), release: (i32, i32)) -> bool {
    (i64::from(anchor.0) - i64::from(release.0)).abs() <= i64::from(CLICK_SLOP)
        && (i64::from(anchor.1) - i64::from(release.1)).abs() <= i64::from(CLICK_SLOP)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysicalRect {
        PhysicalRect::new(PhysicalPoint::new(x, y), width, height).unwrap()
    }

    #[test]
    fn topmost_window_wins_where_windows_overlap() {
        let windows = [rect(100, 100, 300, 200), rect(0, 0, 1000, 800)];
        let targets = SnapTargets::from_windows(PhysicalPoint::new(0, 0), 1000, 800, &windows);
        assert_eq!(targets.topmost_at(150, 150).unwrap().width, 300);
        assert_eq!(targets.topmost_at(50, 50).unwrap().width, 1000);
        assert_eq!(
            targets.topmost_at(400, 150).unwrap().width,
            1000,
            "right edge is exclusive"
        );
    }

    #[test]
    fn rectangles_are_clipped_to_the_frame_and_made_frame_local() {
        // A second monitor to the left of the primary: the frame starts at x = -1920.
        let windows = [
            rect(-2000, 10, 400, 300), // hangs off the left edge
            rect(-100, -50, 300, 100), // hangs off the top, extends past the frame's right edge
            rect(500, 500, 100, 100),  // on another monitor entirely
        ];
        let targets = SnapTargets::from_windows(PhysicalPoint::new(-1920, 0), 1920, 1080, &windows);
        assert_eq!(
            targets.topmost_at(0, 20),
            Some(SnapRect {
                x: 0,
                y: 10,
                width: 320,
                height: 300
            })
        );
        assert_eq!(
            targets.topmost_at(1900, 10),
            Some(SnapRect {
                x: 1820,
                y: 0,
                width: 100,
                height: 50
            })
        );
        assert_eq!(
            targets.topmost_at(1200, 600),
            None,
            "off-frame window is dropped"
        );
    }

    #[test]
    fn empty_targets_and_misses_return_nothing() {
        assert!(SnapTargets::empty().is_empty());
        assert_eq!(SnapTargets::empty().topmost_at(5, 5), None);
        let windows = [rect(10, 10, 20, 20)];
        let targets = SnapTargets::from_windows(PhysicalPoint::new(0, 0), 100, 100, &windows);
        assert_eq!(targets.topmost_at(9, 10), None);
        assert_eq!(targets.topmost_at(30, 29), None);
    }

    #[test]
    fn small_movement_is_a_click_and_large_movement_is_a_drag() {
        assert!(is_click((100, 100), (100, 100)));
        assert!(is_click((100, 100), (104, 96)));
        assert!(!is_click((100, 100), (105, 100)));
        assert!(!is_click((100, 100), (100, 80)));
    }

    #[test]
    fn click_on_a_hovered_window_selects_it_and_a_drag_does_not() {
        let windows = [rect(100, 100, 300, 200)];
        let targets = SnapTargets::from_windows(PhysicalPoint::new(0, 0), 800, 600, &windows);
        let mut state = SnapState::new(targets);

        assert!(!state.pointer_moved((50, 50), None), "no window yet");
        assert!(
            state.pointer_moved((150, 150), None),
            "entering a window highlights it"
        );
        assert!(
            !state.pointer_moved((160, 160), None),
            "same window, nothing to repaint"
        );
        assert_eq!(state.highlighted(false).unwrap().width, 300);

        // Press and release without moving: a click selects the window.
        state.pressed();
        assert_eq!(state.highlighted(true).unwrap().width, 300);
        assert!(!state.pointer_moved((162, 158), Some((160, 160))));
        assert_eq!(state.released().unwrap().height, 200);
        assert_eq!(state.released(), None, "consumed once");

        // Press, then drag far: the highlight goes away and release selects nothing.
        state.pointer_moved((150, 150), None);
        state.pressed();
        assert!(
            state.pointer_moved((300, 300), Some((150, 150))),
            "drag drops the highlight"
        );
        assert_eq!(state.highlighted(true), None);
        assert_eq!(state.released(), None);
    }

    #[test]
    fn pressing_outside_every_window_never_snaps() {
        let mut state = SnapState::new(SnapTargets::empty());
        state.pointer_moved((10, 10), None);
        state.pressed();
        assert_eq!(state.released(), None);
    }
}
