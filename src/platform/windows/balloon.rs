//! One-off tray balloon notifications through Shell_NotifyIcon (NIF_INFO).
//!
//! The tray icon itself is owned by the tray-icon crate, which does not expose
//! balloons. It registers the icon on its hidden window with a small counter
//! as the icon id, so the id is found by asking Windows to modify that icon
//! with the balloon: only the real id succeeds. No WinRT toast is involved.

#![allow(unsafe_code)]

use std::{ffi::c_void, mem::size_of};

use windows::Win32::{
    Foundation::HWND,
    UI::Shell::{
        Shell_NotifyIconW, NIF_INFO, NIIF_ERROR, NIIF_INFO, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME,
        NIIF_WARNING, NIM_MODIFY, NOTIFYICONDATAW, NOTIFY_ICON_INFOTIP_FLAGS,
    },
};

/// How many icon ids to try. The tray crate counts up from one and this app
/// creates a single icon, so the real id is found almost immediately.
const MAX_ICON_ID: u32 = 16;
/// Capacities of the fixed Windows buffers, including the terminating NUL.
const TITLE_UNITS: usize = 64;
const TEXT_UNITS: usize = 256;

/// The icon Windows shows beside the balloon text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BalloonKind {
    Info,
    Warning,
    Error,
}

impl BalloonKind {
    fn flags(self) -> NOTIFY_ICON_INFOTIP_FLAGS {
        let icon = match self {
            Self::Info => NIIF_INFO,
            Self::Warning => NIIF_WARNING,
            Self::Error => NIIF_ERROR,
        };
        NOTIFY_ICON_INFOTIP_FLAGS(icon.0 | NIIF_NOSOUND.0 | NIIF_RESPECT_QUIET_TIME.0)
    }
}

/// Shows a balloon on the tray icon whose hidden window is `window`.
/// Returns false when Windows did not accept it, for example when no tray icon
/// is registered or notifications are turned off.
#[must_use]
pub fn show(window: isize, title: &str, text: &str, kind: BalloonKind) -> bool {
    (1..=MAX_ICON_ID).any(|icon_id| {
        let mut data = balloon_data(window, icon_id, title, text, kind);
        // SAFETY: the structure is fully initialized and lives across the call.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw mut data) }.as_bool()
    })
}

fn balloon_data(
    window: isize,
    icon_id: u32,
    title: &str,
    text: &str,
    kind: BalloonKind,
) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(window as *mut c_void),
        uID: icon_id,
        uFlags: NIF_INFO,
        dwInfoFlags: kind.flags(),
        ..Default::default()
    };
    copy_truncated(&mut data.szInfoTitle[..TITLE_UNITS], title);
    copy_truncated(&mut data.szInfo[..TEXT_UNITS], text);
    data
}

/// Copies `text` as UTF-16, cutting it so a final NUL always fits.
fn copy_truncated(target: &mut [u16], text: &str) {
    let capacity = target.len().saturating_sub(1);
    for (slot, unit) in target.iter_mut().zip(text.encode_utf16().take(capacity)) {
        *slot = unit;
    }
}

#[cfg(test)]
mod tests {
    use super::{balloon_data, BalloonKind, TEXT_UNITS, TITLE_UNITS};

    #[test]
    fn text_is_nul_terminated_and_truncated_to_the_windows_buffers() {
        let long_title = "t".repeat(200);
        let long_text = "x".repeat(1000);
        let data = balloon_data(1, 1, &long_title, &long_text, BalloonKind::Warning);
        assert_eq!(data.szInfoTitle[TITLE_UNITS - 1], 0);
        assert_eq!(data.szInfo[TEXT_UNITS - 1], 0);
        assert_eq!(data.szInfo[TEXT_UNITS - 2], u16::from(b'x'));
        assert_eq!(data.uID, 1);
    }

    #[test]
    fn short_text_is_copied_verbatim() {
        let data = balloon_data(1, 3, "Hi", "There", BalloonKind::Info);
        assert_eq!(&data.szInfoTitle[..3], &[72, 105, 0]);
        assert_eq!(data.szInfo[5], 0);
    }
}
