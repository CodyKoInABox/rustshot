//! Windows clipboard export.
//!
//! One clipboard session publishes, in order of preference:
//!
//! 1. `CF_DIB`: a bottom-up, 32-bit `BI_RGB` bitmap with opaque alpha (see
//!    [`crate::dib`]). Every Windows app that accepts images reads it, and
//!    Windows synthesizes `CF_DIBV5` and `CF_BITMAP` from it on request.
//! 2. The registered `"PNG"` format: browsers, chat apps, Office, GIMP,
//!    Photoshop, and Paint.NET prefer it because it is unambiguous.
//!
//! The PNG is encoded on a scoped worker thread while the DIB is built and
//! handed to Windows, so it adds little to copy latency.

#![allow(unsafe_code)]

use std::{slice, sync::OnceLock, thread, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use windows::{
    core::{w, Error as WindowsError},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Ole::CF_DIB,
        },
    },
};

use crate::{dib, encode::encode_clipboard_png, frame::Frame};

const OPEN_ATTEMPTS: usize = 10;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

/// The registered clipboard format named "PNG", or `None` if registration failed.
#[must_use]
pub fn png_clipboard_format() -> Option<u32> {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    // SAFETY: the argument is a static, null-terminated UTF-16 string.
    let format = *FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("PNG")) });
    (format != 0).then_some(format)
}

/// Copies a frame to the Windows clipboard using a real Rustshot owner window.
pub fn copy_to_clipboard_with_owner(frame: &Frame, owner: HWND) -> Result<()> {
    if owner.is_invalid() {
        bail!("clipboard owner window is invalid");
    }
    let png_format = png_clipboard_format();

    thread::scope(|scope| {
        let png_worker =
            png_format.map(|format| (format, scope.spawn(|| encode_clipboard_png(frame))));
        let mut dib = create_dib(frame)?;

        let _clipboard = ClipboardGuard::open(owner)?;
        // SAFETY: the guard proves that this thread currently has the clipboard open.
        unsafe { EmptyClipboard() }.context("failed to empty the Windows clipboard")?;

        // SAFETY: the handle is movable global memory holding a packed CF_DIB.
        // On success Windows owns it, and `release` prevents a second free.
        unsafe { SetClipboardData(u32::from(CF_DIB.0), Some(HANDLE(dib.handle().0))) }
            .context("failed to place the screenshot on the Windows clipboard")?;
        dib.release();

        // The PNG finishes encoding while Windows copies the DIB. It is an
        // extra: if it cannot be produced, the DIB alone still pastes.
        let Some((format, worker)) = png_worker else {
            return Ok(());
        };
        let png = worker.join().ok().and_then(Result::ok).and_then(|bytes| {
            global_memory_from(bytes.len(), |output| {
                output.copy_from_slice(&bytes);
                Ok(())
            })
            .ok()
        });
        if let Some(mut png) = png {
            // SAFETY: as above, for movable global memory holding a PNG stream.
            if unsafe { SetClipboardData(format, Some(HANDLE(png.handle().0))) }.is_ok() {
                png.release();
            }
        }
        Ok(())
    })
}

fn create_dib(frame: &Frame) -> Result<OwnedGlobalMemory> {
    let length = dib::packed_len(frame)?;
    global_memory_from(length, |output| Ok(dib::write_packed(frame, output)?))
}

/// Allocates movable global memory of `length` bytes and lets `fill` write it.
fn global_memory_from(
    length: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<OwnedGlobalMemory> {
    if length == 0 {
        return Err(anyhow!("clipboard payload is empty"));
    }
    // SAFETY: the returned handle is managed by `OwnedGlobalMemory` until
    // Windows takes ownership.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, length) }
        .context("failed to allocate clipboard memory")?;
    let memory = OwnedGlobalMemory::new(memory);

    // SAFETY: the handle is valid movable global memory allocated above.
    let base = unsafe { GlobalLock(memory.handle()) }.cast::<u8>();
    if base.is_null() {
        return Err(WindowsError::from_thread()).context("failed to lock clipboard memory");
    }
    // SAFETY: `base` addresses at least `length` writable bytes while locked,
    // and nothing else aliases the fresh allocation.
    let result = fill(unsafe { slice::from_raw_parts_mut(base, length) });
    // GlobalUnlock reports zero both for a successful final unlock and for an
    // error, so the windows-rs Result is intentionally ignored here.
    // SAFETY: this balances the successful `GlobalLock` above.
    let _ = unsafe { GlobalUnlock(memory.handle()) };
    result.map(|()| memory)
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: HWND) -> Result<Self> {
        let mut last_error = None;
        for attempt in 0..OPEN_ATTEMPTS {
            // SAFETY: `owner` is the live Rustshot overlay HWND.
            match unsafe { OpenClipboard(Some(owner)) } {
                Ok(()) => return Ok(Self),
                Err(error) => last_error = Some(error),
            }
            if attempt + 1 < OPEN_ATTEMPTS {
                thread::sleep(OPEN_RETRY_DELAY);
            }
        }

        let error = last_error.unwrap_or_else(WindowsError::from_thread);
        Err(error).context("the Windows clipboard is busy")
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is created only after OpenClipboard succeeds and is
        // neither cloneable nor movable across threads.
        let _ = unsafe { CloseClipboard() };
    }
}

struct OwnedGlobalMemory {
    handle: Option<HGLOBAL>,
}

impl OwnedGlobalMemory {
    const fn new(handle: HGLOBAL) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn handle(&self) -> HGLOBAL {
        self.handle
            .expect("global memory handle must exist while owned")
    }

    fn release(&mut self) {
        self.handle = None;
    }
}

impl Drop for OwnedGlobalMemory {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: this object has unique ownership unless `release` was called.
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PhysicalPoint;

    #[test]
    fn rejects_a_null_owner_without_touching_the_clipboard() {
        let frame = Frame::new(PhysicalPoint::default(), 1, 1, vec![0, 0, 0, 255]).unwrap();
        let error = copy_to_clipboard_with_owner(&frame, HWND::default()).unwrap_err();
        assert!(error.to_string().contains("owner window is invalid"));
    }

    #[test]
    fn registers_the_png_format() {
        let format = png_clipboard_format().expect("PNG format should register");
        // Registered formats live in 0xC000..=0xFFFF.
        assert!(format >= 0xC000);
        assert_eq!(png_clipboard_format(), Some(format));
    }
}
