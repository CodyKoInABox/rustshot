//! Opt-in tests that exercise an interactive Windows desktop.
//!
//! Run with:
//! `cargo test --locked --test windows_native -- --ignored --test-threads=1`

#![cfg(target_os = "windows")]
#![allow(unsafe_code)]

use rustshot::{
    frame::{Frame, PhysicalPoint},
    platform::windows::{
        capture::{capture_cursor_monitor, capture_virtual_desktop},
        clipboard::{copy_to_clipboard_with_owner, png_clipboard_format},
    },
};
use windows::Win32::{
    Foundation::HGLOBAL,
    System::{
        DataExchange::{CloseClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_DIB, CF_DIBV5},
    },
    UI::WindowsAndMessaging::GetDesktopWindow,
};

#[test]
#[ignore = "requires an unlocked interactive Windows desktop"]
fn cursor_monitor_capture_returns_a_nonempty_valid_frame() {
    let frame = capture_cursor_monitor().expect("cursor monitor capture should succeed");

    assert!(frame.width() > 0);
    assert!(frame.height() > 0);
    assert_eq!(
        frame.rgba().len(),
        frame.width() as usize * frame.height() as usize * 4
    );
}

#[test]
#[ignore = "requires an unlocked interactive Windows desktop"]
fn virtual_desktop_capture_returns_a_nonempty_valid_frame() {
    let frame = capture_virtual_desktop().expect("virtual desktop capture should succeed");

    assert!(frame.width() > 0);
    assert!(frame.height() > 0);
    assert_eq!(
        frame.rgba().len(),
        frame.width() as usize * frame.height() as usize * 4
    );
}

/// Reads one clipboard format as bytes. The clipboard must be open.
fn clipboard_bytes(format: u32) -> Vec<u8> {
    // SAFETY: the caller holds the clipboard open; the returned handle is
    // owned by the clipboard and only read while locked.
    unsafe {
        let handle = GetClipboardData(format).expect("format should be available");
        let memory = HGLOBAL(handle.0);
        let size = GlobalSize(memory);
        let base = GlobalLock(memory).cast::<u8>();
        assert!(!base.is_null());
        let bytes = std::slice::from_raw_parts(base, size).to_vec();
        let _ = GlobalUnlock(memory);
        bytes
    }
}

/// Converts a 32-bit bottom-up DIB pixel array into top-down RGBA.
fn bottom_up_bgra_to_rgba(pixels: &[u8], width: usize, height: usize) -> Vec<u8> {
    let stride = width * 4;
    let mut rgba = Vec::with_capacity(stride * height);
    for row in pixels[..stride * height].chunks_exact(stride).rev() {
        for bgra in row.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], bgra[3]]);
        }
    }
    rgba
}

fn le_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn le_i32(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[test]
#[ignore = "replaces the current Windows clipboard contents"]
fn clipboard_export_round_trips_dib_png_and_synthesized_dibv5() {
    let (width, height) = (5_usize, 3_usize);
    let rgba: Vec<u8> = (0..width * height)
        .flat_map(|index| {
            let value = u8::try_from(index * 16).unwrap();
            [value, 255 - value, value / 2, 255]
        })
        .collect();
    let frame = Frame::new(PhysicalPoint::default(), 5, 3, rgba.clone())
        .expect("test frame should be valid");
    // SAFETY: GetDesktopWindow returns a process-independent, always-valid desktop HWND.
    let owner = unsafe { GetDesktopWindow() };

    copy_to_clipboard_with_owner(&frame, owner).expect("clipboard copy should succeed");
    let png_format = png_clipboard_format().expect("PNG format should register");

    // SAFETY: opened and closed on this thread around the reads below.
    unsafe { OpenClipboard(None) }.expect("clipboard should open");
    // SAFETY: the clipboard is open on this thread.
    let first = unsafe { EnumClipboardFormats(0) };
    let second = unsafe { EnumClipboardFormats(first) };
    let dib = clipboard_bytes(u32::from(CF_DIB.0));
    let png = clipboard_bytes(png_format);
    let dibv5 = clipboard_bytes(u32::from(CF_DIBV5.0));
    // SAFETY: balances OpenClipboard above.
    unsafe { CloseClipboard() }.expect("clipboard should close");

    assert_eq!(first, u32::from(CF_DIB.0), "CF_DIB is offered first");
    assert_eq!(second, png_format, "PNG is offered second");

    assert_eq!(le_u32(&dib, 0), 40);
    assert_eq!((le_i32(&dib, 4), le_i32(&dib, 8)), (5, 3));
    assert_eq!(le_u32(&dib, 16), 0, "BI_RGB");
    assert_eq!(bottom_up_bgra_to_rgba(&dib[40..], width, height), rgba);

    let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .expect("clipboard PNG should decode")
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (5, 3));
    assert_eq!(decoded.as_raw(), &rgba);

    let header_size = le_u32(&dibv5, 0) as usize;
    assert_eq!(header_size, 124, "synthesized CF_DIBV5 uses BITMAPV5HEADER");
    assert_eq!((le_i32(&dibv5, 4), le_i32(&dibv5, 8)), (5, 3));
    let compression = le_u32(&dibv5, 16);
    let color_table = if compression == 3 && header_size == 40 {
        12
    } else {
        0
    };
    assert_eq!(
        bottom_up_bgra_to_rgba(&dibv5[header_size + color_table..], width, height)
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect::<Vec<_>>(),
        rgba.as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect::<Vec<_>>()
    );
}
