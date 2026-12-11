//! Opt-in check that the delay-rendered file list outlives RustShot.
//!
//! A separate test binary because [`shutdown`] ends the clipboard thread for
//! the whole process. Run with:
//! `cargo test --locked --test clipboard_shutdown -- --ignored`

#![cfg(target_os = "windows")]
#![allow(unsafe_code)]

use rustshot::{
    frame::{Frame, PhysicalPoint},
    platform::windows::clipboard::{copy_to_clipboard, shutdown, CopyOptions},
};
use windows::Win32::{
    Foundation::HGLOBAL,
    System::{
        DataExchange::{CloseClipboard, GetClipboardData, GetClipboardOwner, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::CF_HDROP,
    },
};

#[test]
#[ignore = "replaces the current Windows clipboard contents"]
fn shutdown_renders_the_delayed_file_before_the_owner_goes_away() {
    let rgba = vec![10, 20, 30, 255, 40, 50, 60, 255];
    let frame = Frame::new(PhysicalPoint::default(), 2, 1, rgba.clone()).unwrap();
    copy_to_clipboard(&frame, CopyOptions { include_file: true }).expect("copy should succeed");
    shutdown();

    // SAFETY: open, read and close on this thread; the handle is only read
    // while locked.
    let hdrop = unsafe {
        OpenClipboard(None).expect("clipboard should open");
        assert!(GetClipboardOwner().is_err(), "the owner window is gone");
        let handle = GetClipboardData(u32::from(CF_HDROP.0))
            .expect("the delayed file list was rendered during shutdown");
        let memory = HGLOBAL(handle.0);
        let base = GlobalLock(memory).cast::<u8>();
        let bytes = std::slice::from_raw_parts(base, GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        CloseClipboard().expect("clipboard should close");
        bytes
    };
    let wide: Vec<u16> = hdrop[20..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .take_while(|unit| *unit != 0)
        .collect();
    let path = String::from_utf16(&wide).unwrap();
    let decoded = image::open(&path).unwrap().to_rgba8();
    assert_eq!(decoded.as_raw(), &rgba);

    let frame = Frame::new(PhysicalPoint::default(), 1, 1, vec![0, 0, 0, 255]).unwrap();
    assert!(copy_to_clipboard(&frame, CopyOptions::default()).is_err());
}
