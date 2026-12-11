//! Enumerates the visible top-level windows that the region overlay can snap to.
//!
//! `EnumWindows` walks windows in z-order, topmost first, which is exactly the order the
//! overlay needs for hit testing. The list is built once when a capture starts.

#![allow(unsafe_code)]

use std::mem::size_of;

use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetLayeredWindowAttributes, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
        WS_EX_TRANSPARENT,
    },
};

use crate::frame::{PhysicalPoint, PhysicalRect};

/// What decides whether a top-level window is a useful snap target.
#[derive(Clone, Copy, Debug, Default)]
struct Candidate {
    visible: bool,
    minimized: bool,
    /// Hidden by DWM: another virtual desktop, or a suspended UWP app.
    cloaked: bool,
    /// One of RustShot's own windows, such as the overlay.
    own_process: bool,
    /// `WS_EX_TRANSPARENT`: the window lets mouse input fall through to what is below.
    click_through: bool,
    /// A layered window with an alpha of zero.
    fully_transparent: bool,
    /// The desktop itself (`Progman` / `WorkerW`), which would snap to the whole screen.
    desktop: bool,
}

impl Candidate {
    fn is_snappable(self) -> bool {
        self.visible
            && !self.minimized
            && !self.cloaked
            && !self.own_process
            && !self.click_through
            && !self.fully_transparent
            && !self.desktop
    }
}

/// Visible top-level window rectangles in physical desktop pixels, topmost first.
///
/// Uses the DWM extended frame bounds, which exclude the invisible resize border Windows 10 and
/// 11 add around most windows, and falls back to `GetWindowRect` if DWM cannot answer.
#[must_use]
pub fn snap_window_rects() -> Vec<PhysicalRect> {
    unsafe extern "system" fn collect(hwnd: HWND, state: LPARAM) -> windows::core::BOOL {
        // SAFETY: `state` is the Vec pointer passed below, alive for the whole enumeration.
        let rects = unsafe { &mut *(state.0 as *mut Vec<PhysicalRect>) };
        if let Some(rect) = snappable_rect(hwnd) {
            rects.push(rect);
        }
        true.into()
    }

    let mut rects: Vec<PhysicalRect> = Vec::with_capacity(64);
    // SAFETY: the callback only touches `rects` through the LPARAM while this call runs.
    let _ = unsafe {
        EnumWindows(
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut rects) as isize),
        )
    };
    rects
}

fn snappable_rect(hwnd: HWND) -> Option<PhysicalRect> {
    // SAFETY: plain queries on a window handle supplied by EnumWindows.
    let candidate = unsafe { describe(hwnd) };
    if !candidate.is_snappable() {
        return None;
    }
    // SAFETY: as above; the RECT is a valid out pointer.
    let rect = unsafe { frame_bounds(hwnd) }?;
    let width = u32::try_from(i64::from(rect.right) - i64::from(rect.left)).ok()?;
    let height = u32::try_from(i64::from(rect.bottom) - i64::from(rect.top)).ok()?;
    PhysicalRect::new(PhysicalPoint::new(rect.left, rect.top), width, height).ok()
}

/// # Safety
/// `hwnd` must be a window handle (it may be stale; the calls then simply fail).
unsafe fn describe(hwnd: HWND) -> Candidate {
    // SAFETY: each call takes the handle by value and only writes to the locals passed in.
    unsafe {
        let visible = IsWindowVisible(hwnd).as_bool();
        if !visible {
            return Candidate::default();
        }
        let mut process = 0_u32;
        GetWindowThreadProcessId(hwnd, Some(&mut process));
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut cloaked = 0_u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        let mut fully_transparent = false;
        if style & WS_EX_LAYERED.0 != 0 {
            let mut alpha = 255_u8;
            let mut flags = Default::default();
            if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok() {
                fully_transparent = flags & LWA_ALPHA == LWA_ALPHA && alpha == 0;
            }
        }
        let mut class = [0_u16; 16];
        let length = usize::try_from(GetClassNameW(hwnd, &mut class)).unwrap_or(0);
        Candidate {
            visible,
            minimized: IsIconic(hwnd).as_bool(),
            cloaked: cloaked != 0,
            own_process: process == GetCurrentProcessId(),
            click_through: style & WS_EX_TRANSPARENT.0 != 0,
            fully_transparent,
            desktop: is_desktop_class(&class[..length.min(class.len())]),
        }
    }
}

fn is_desktop_class(class: &[u16]) -> bool {
    ["Progman", "WorkerW"]
        .iter()
        .any(|name| name.encode_utf16().eq(class.iter().copied()))
}

/// # Safety
/// `hwnd` must be a window handle.
unsafe fn frame_bounds(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a writable RECT of the size passed.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_ok() {
        return Some(rect);
    }
    // SAFETY: as above.
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible() -> Candidate {
        Candidate {
            visible: true,
            ..Candidate::default()
        }
    }

    #[test]
    fn ordinary_visible_windows_are_snappable() {
        assert!(visible().is_snappable());
    }

    #[test]
    fn hidden_minimized_cloaked_own_and_click_through_windows_are_skipped() {
        assert!(!Candidate::default().is_snappable());
        for broken in [
            Candidate {
                minimized: true,
                ..visible()
            },
            Candidate {
                cloaked: true,
                ..visible()
            },
            Candidate {
                own_process: true,
                ..visible()
            },
            Candidate {
                click_through: true,
                ..visible()
            },
            Candidate {
                fully_transparent: true,
                ..visible()
            },
            Candidate {
                desktop: true,
                ..visible()
            },
        ] {
            assert!(!broken.is_snappable(), "{broken:?}");
        }
    }

    #[test]
    fn desktop_classes_are_recognized_exactly() {
        let wide = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        assert!(is_desktop_class(&wide("Progman")));
        assert!(is_desktop_class(&wide("WorkerW")));
        assert!(!is_desktop_class(&wide("Progma")));
        assert!(!is_desktop_class(&wide("Notepad")));
    }

    #[test]
    fn the_enumeration_runs_and_returns_valid_rectangles() {
        for rect in snap_window_rects() {
            assert!(rect.width() > 0 && rect.height() > 0);
        }
    }
}
