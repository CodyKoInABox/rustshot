//! One-shot Windows monitor capture with optional native cursor compositing.
//!
//! Each monitor is copied with one GDI `BitBlt`; `GetDIBits` then writes the
//! pixels straight into the frame buffer, which is converted to opaque RGBA in
//! place.

#![allow(unsafe_code)]

use std::{mem::size_of, ptr::NonNull, slice};

use anyhow::{bail, Context, Result};
use windows::{
    core::Error as WindowsError,
    Win32::{
        Foundation::{LPARAM, POINT, RECT},
        Graphics::Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC,
            DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC, GetDIBits, GetMonitorInfoW,
            GetObjectW, MonitorFromPoint, PatBlt, ReleaseDC, SelectObject, BITMAP, BITMAPINFO,
            BI_RGB, BLACKNESS, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
            MONITOR_DEFAULTTONULL, SRCCOPY,
        },
        UI::WindowsAndMessaging::{
            DrawIconEx, GetCursorInfo, GetCursorPos, GetIconInfo, CURSORINFO, CURSOR_SHOWING,
            DI_NORMAL, HICON, ICONINFO,
        },
    },
};

use crate::frame::{Frame, PhysicalPoint, PhysicalRect};

const RGBA_CHANNELS: usize = 4;

/// Captures the complete monitor containing the mouse cursor.
pub fn capture_cursor_monitor() -> Result<Frame> {
    capture_cursor_monitor_with_cursor(false)
}

/// Captures the monitor under the cursor and optionally includes the pointer.
pub fn capture_cursor_monitor_with_cursor(include_cursor: bool) -> Result<Frame> {
    let cursor = current_cursor_position()?;
    capture_monitor_at_with_cursor(cursor.x(), cursor.y(), include_cursor)
}

/// Compatibility name for callers that describe the same operation in UI terms.
pub fn capture_monitor_under_cursor() -> Result<Frame> {
    capture_cursor_monitor()
}

/// Reads the current physical desktop cursor position.
pub fn current_cursor_position() -> Result<PhysicalPoint> {
    let cursor = cursor_position()?;
    Ok(PhysicalPoint::new(cursor.x, cursor.y))
}

/// Captures the complete monitor containing the supplied physical desktop point.
pub fn capture_monitor_at(x: i32, y: i32) -> Result<Frame> {
    capture_monitor_at_with_cursor(x, y, false)
}

/// Captures the monitor containing a previously sampled desktop point.
pub fn capture_monitor_at_with_cursor(x: i32, y: i32, include_cursor: bool) -> Result<Frame> {
    // SAFETY: MonitorFromPoint has no pointer arguments.
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        bail!("no capturable monitor contains ({x}, {y})");
    }
    let bounds = monitor_rect(monitor)?;
    let frame = capture_desktop_rects(bounds, &[bounds])?;
    include_cursor_if_requested(frame, include_cursor)
}

/// Captures one rectangle of the desktop, in physical desktop pixels, without any overlay.
///
/// Fails when the rectangle is no longer inside the virtual desktop, for example after a monitor
/// was unplugged or the layout changed since the region was selected.
pub fn capture_region(region: PhysicalRect, include_cursor: bool) -> Result<Frame> {
    let desktop =
        union_bounds(&monitor_rects()?).context("Windows reported no capturable monitors")?;
    if !region_within(desktop, region) {
        bail!("the region is no longer on screen; capture a new one");
    }
    let bounds = RECT {
        left: region.x(),
        top: region.y(),
        right: i32::try_from(region.right()).context("region right edge is not representable")?,
        bottom: i32::try_from(region.bottom())
            .context("region bottom edge is not representable")?,
    };
    let frame = capture_desktop_rects(bounds, &[bounds])?;
    include_cursor_if_requested(frame, include_cursor)
}

/// Whether the whole of region lies inside the desktop bounding box.
fn region_within(desktop: RECT, region: PhysicalRect) -> bool {
    i64::from(region.x()) >= i64::from(desktop.left)
        && i64::from(region.y()) >= i64::from(desktop.top)
        && region.right() <= i64::from(desktop.right)
        && region.bottom() <= i64::from(desktop.bottom)
}

/// Captures every attached monitor and composites them into one virtual-desktop
/// frame. Gaps between monitors are opaque black.
pub fn capture_virtual_desktop() -> Result<Frame> {
    capture_virtual_desktop_with_cursor(false)
}

/// Captures the virtual desktop and optionally composites the native pointer.
pub fn capture_virtual_desktop_with_cursor(include_cursor: bool) -> Result<Frame> {
    let monitors = monitor_rects()?;
    let Some(bounds) = union_bounds(&monitors) else {
        bail!("Windows reported no capturable monitors");
    };
    let frame = capture_desktop_rects(bounds, &monitors)?;
    include_cursor_if_requested(frame, include_cursor)
}

/// The smallest rectangle containing every monitor. Monitors left of or above the primary one
/// have negative coordinates, so the result can start at a negative origin.
fn union_bounds(monitors: &[RECT]) -> Option<RECT> {
    let (first, rest) = monitors.split_first()?;
    Some(rest.iter().fold(*first, |union, rect| RECT {
        left: union.left.min(rect.left),
        top: union.top.min(rect.top),
        right: union.right.max(rect.right),
        bottom: union.bottom.max(rect.bottom),
    }))
}

/// Copies each monitor rectangle of the desktop into one frame covering
/// `bounds`. Pixels outside every monitor stay opaque black.
fn capture_desktop_rects(bounds: RECT, monitors: &[RECT]) -> Result<Frame> {
    let width = u32::try_from(i64::from(bounds.right) - i64::from(bounds.left))
        .ok()
        .filter(|width| *width > 0)
        .context("capture area has no width")?;
    let height = u32::try_from(i64::from(bounds.bottom) - i64::from(bounds.top))
        .ok()
        .filter(|height| *height > 0)
        .context("capture area has no height")?;
    let len = rgba_len(width, height)?;
    let gdi_width = i32::try_from(width).context("capture width exceeds the GDI limit")?;
    let gdi_height = i32::try_from(height).context("capture height exceeds the GDI limit")?;
    let screen = ScreenDc::acquire()?;
    let target = CompatibleBitmap::new(&screen, gdi_width, gdi_height)?;
    if monitors.len() > 1 {
        // Gaps between irregular monitor layouts must be opaque black.
        // SAFETY: the memory DC is valid and has the bitmap selected.
        unsafe { PatBlt(target.dc, 0, 0, gdi_width, gdi_height, BLACKNESS) }
            .ok()
            .context("failed to clear the virtual desktop capture")?;
    }
    for monitor in monitors {
        // SAFETY: both DCs are valid for the call; GDI clips the copy to the
        // destination bitmap and reads physical desktop coordinates.
        unsafe {
            BitBlt(
                target.dc,
                monitor.left - bounds.left,
                monitor.top - bounds.top,
                monitor.right - monitor.left,
                monitor.bottom - monitor.top,
                Some(screen.0),
                monitor.left,
                monitor.top,
                SRCCOPY,
            )
        }
        .with_context(|| {
            format!(
                "failed to capture the monitor at ({}, {})",
                monitor.left, monitor.top
            )
        })?;
    }

    // GetDIBits writes top-down BGRA rows straight into the frame's buffer.
    let mut pixels = vec![0_u8; len];
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = u32::try_from(size_of_val(&info.bmiHeader))
        .expect("BITMAPINFOHEADER structure size always fits u32");
    info.bmiHeader.biWidth = gdi_width;
    info.bmiHeader.biHeight = -gdi_height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB.0;
    // SAFETY: `pixels` holds exactly height rows of width 32-bit pixels, as
    // described by `info`, and the bitmap is not selected for drawing elsewhere.
    let rows = unsafe {
        GetDIBits(
            target.dc,
            target.bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if u32::try_from(rows).ok() != Some(height) {
        return Err(WindowsError::from_thread()).context("failed to read the captured pixels");
    }
    drop(target);
    drop(screen);
    // Screen captures do not reliably fill the alpha byte; zero alpha would
    // make PNG files and clipboard consumers treat the screenshot as transparent.
    bgra_to_opaque_rgba_in_place(&mut pixels);
    Frame::new(
        PhysicalPoint::new(bounds.left, bounds.top),
        width,
        height,
        pixels,
    )
    .context("screen capture produced an invalid frame")
}

/// Converts BGRA to RGBA in place and forces an opaque alpha byte.
fn bgra_to_opaque_rgba_in_place(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = [pixel[2], pixel[1], pixel[0], u8::MAX];
    }
}

/// A screen-compatible bitmap selected into its own memory DC.
struct CompatibleBitmap {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl CompatibleBitmap {
    fn new(screen: &ScreenDc, width: i32, height: i32) -> Result<Self> {
        // SAFETY: `screen.0` is a valid screen DC.
        let dc = unsafe { CreateCompatibleDC(Some(screen.0)) };
        if dc.is_invalid() {
            return Err(WindowsError::from_thread()).context("failed to create a capture DC");
        }
        // SAFETY: `screen.0` is a valid screen DC and the size is positive.
        let bitmap = unsafe { CreateCompatibleBitmap(screen.0, width, height) };
        if bitmap.is_invalid() {
            // SAFETY: `dc` was created above and owns no selection.
            let _ = unsafe { DeleteDC(dc) };
            return Err(WindowsError::from_thread()).context("failed to create a capture bitmap");
        }
        // SAFETY: both handles are valid and the bitmap is not selected elsewhere.
        let previous = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        if previous.is_invalid() {
            // SAFETY: selection failed, so both objects are still independently owned.
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            let _ = unsafe { DeleteDC(dc) };
            return Err(WindowsError::from_thread()).context("failed to select the capture bitmap");
        }
        Ok(Self {
            dc,
            bitmap,
            previous,
        })
    }
}

impl Drop for CompatibleBitmap {
    fn drop(&mut self) {
        // SAFETY: restores the original selection before deleting owned objects.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

fn monitor_rect(monitor: HMONITOR) -> Result<RECT> {
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).expect("MONITORINFO size fits u32"),
        ..Default::default()
    };
    // SAFETY: `info` is a writable MONITORINFO with its size set.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err(WindowsError::from_thread()).context("failed to read the monitor bounds");
    }
    Ok(info.rcMonitor)
}

/// Bounds of every attached monitor in physical desktop pixels.
fn monitor_rects() -> Result<Vec<RECT>> {
    unsafe extern "system" fn collect(
        _monitor: HMONITOR,
        _dc: HDC,
        rect: *mut RECT,
        state: LPARAM,
    ) -> windows::core::BOOL {
        // SAFETY: `state` is the Vec pointer passed below, alive for the whole
        // enumeration, and Windows passes a valid monitor rectangle.
        unsafe {
            let rects = &mut *(state.0 as *mut Vec<RECT>);
            if let Some(rect) = rect.as_ref() {
                rects.push(*rect);
            }
        }
        true.into()
    }

    let mut rects: Vec<RECT> = Vec::new();
    // SAFETY: the callback only touches `rects` through the LPARAM pointer
    // while EnumDisplayMonitors runs synchronously on this thread.
    unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut rects) as isize),
        )
    }
    .ok()
    .context("failed to enumerate monitors")?;
    rects.retain(|rect| rect.right > rect.left && rect.bottom > rect.top);
    Ok(rects)
}

/// The screen device context, released on drop.
struct ScreenDc(HDC);

impl ScreenDc {
    fn acquire() -> Result<Self> {
        // SAFETY: a null window requests the DC for the entire screen.
        let dc = unsafe { GetDC(None) };
        if dc.is_invalid() {
            return Err(WindowsError::from_thread()).context("failed to open the screen");
        }
        Ok(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: the DC came from GetDC(None) and is released exactly once.
        let _ = unsafe { ReleaseDC(None, self.0) };
    }
}

fn cursor_position() -> Result<POINT> {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid, writable POINT for the duration of the call.
    unsafe { GetCursorPos(&mut point) }.context("failed to read cursor position")?;
    Ok(point)
}

fn include_cursor_if_requested(frame: Frame, include_cursor: bool) -> Result<Frame> {
    if include_cursor {
        composite_cursor(frame)
    } else {
        Ok(frame)
    }
}

fn composite_cursor(frame: Frame) -> Result<Frame> {
    let mut cursor = CURSORINFO {
        cbSize: u32::try_from(size_of::<CURSORINFO>())
            .expect("CURSORINFO structure size always fits u32"),
        ..Default::default()
    };
    // SAFETY: `cursor` has the documented size and remains writable for the call.
    // The pointer is a nicety: when Windows cannot describe it, capture without it.
    if unsafe { GetCursorInfo(&mut cursor) }.is_err() {
        return Ok(frame);
    }
    if cursor.flags.0 & CURSOR_SHOWING.0 == 0 || cursor.hCursor.is_invalid() {
        return Ok(frame);
    }

    draw_cursor(frame, HICON(cursor.hCursor.0), cursor.ptScreenPos)
}

/// Draws `cursor` with its hotspot at `screen` (physical desktop pixels).
///
/// Only the pixels under the cursor bitmap go through a GDI surface, so the
/// cost no longer scales with the monitor size.
fn draw_cursor(frame: Frame, cursor: HICON, screen: POINT) -> Result<Frame> {
    let mut icon = ICONINFO::default();
    // SAFETY: the cursor handle is valid for this call and `icon` is writable.
    // Hidden or custom pointers sometimes cannot be inspected; that must not
    // fail the whole capture.
    if unsafe { GetIconInfo(cursor, &mut icon) }.is_err() {
        return Ok(frame);
    }
    let icon = OwnedIconInfo(icon);

    let hotspot_x = i64::from(icon.0.xHotspot);
    let hotspot_y = i64::from(icon.0.yHotspot);
    let draw_x = i64::from(screen.x) - i64::from(frame.origin().x()) - hotspot_x;
    let draw_y = i64::from(screen.y) - i64::from(frame.origin().y()) - hotspot_y;
    let (Ok(draw_x), Ok(draw_y)) = (i32::try_from(draw_x), i32::try_from(draw_y)) else {
        return Ok(frame);
    };

    let full = PatchRect {
        x: 0,
        y: 0,
        width: frame.width(),
        height: frame.height(),
    };
    let patch = match icon.bitmap_size() {
        Some((width, height)) => {
            match PatchRect::clipped(draw_x, draw_y, width, height, frame.width(), frame.height()) {
                Some(patch) => patch,
                // Entirely outside this monitor: nothing to draw.
                None => return Ok(frame),
            }
        }
        // Unknown size: fall back to compositing over the whole frame.
        None => full,
    };
    composite_cursor_patch(frame, cursor, draw_x, draw_y, patch)
}

/// A non-empty pixel rectangle inside a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PatchRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PatchRect {
    fn clipped(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        frame_width: u32,
        frame_height: u32,
    ) -> Option<Self> {
        let clip = |value: i64, limit: u32| -> u32 {
            u32::try_from(value.clamp(0, i64::from(limit))).unwrap_or(limit)
        };
        let left = clip(i64::from(x), frame_width);
        let top = clip(i64::from(y), frame_height);
        let right = clip(i64::from(x) + i64::from(width), frame_width);
        let bottom = clip(i64::from(y) + i64::from(height), frame_height);
        (right > left && bottom > top).then_some(Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }
}

/// Copies `patch` into a BGRA DIB, draws the cursor there, and copies it back.
fn composite_cursor_patch(
    frame: Frame,
    cursor: HICON,
    draw_x: i32,
    draw_y: i32,
    patch: PatchRect,
) -> Result<Frame> {
    let origin = frame.origin();
    let width = frame.width();
    let height = frame.height();
    let mut rgba = frame.into_rgba();
    let frame_stride = usize::try_from(width).context("frame width does not fit")? * RGBA_CHANNELS;
    let patch_stride =
        usize::try_from(patch.width).context("cursor width does not fit")? * RGBA_CHANNELS;
    let patch_x = usize::try_from(patch.x).context("cursor x does not fit")? * RGBA_CHANNELS;
    let patch_y = usize::try_from(patch.y).context("cursor y does not fit")?;
    let rows = usize::try_from(patch.height).context("cursor height does not fit")?;
    let mut dib = DibSurface::new(
        patch.width,
        patch.height,
        rgba_len(patch.width, patch.height)?,
    )?;

    for (row, destination) in dib
        .pixels_mut()
        .chunks_exact_mut(patch_stride)
        .take(rows)
        .enumerate()
    {
        let start = (patch_y + row) * frame_stride + patch_x;
        swap_red_blue_opaque(&rgba[start..start + patch_stride], destination);
    }

    let offset_x = i32::try_from(patch.x).context("cursor x exceeds the GDI limit")?;
    let offset_y = i32::try_from(patch.y).context("cursor y exceeds the GDI limit")?;
    // SAFETY: the memory DC has a selected 32-bit DIB, the cursor handle is
    // valid for this call, and GDI clips drawing outside the DIB bounds.
    unsafe {
        DrawIconEx(
            dib.dc,
            draw_x - offset_x,
            draw_y - offset_y,
            cursor,
            0,
            0,
            0,
            None,
            DI_NORMAL,
        )
    }
    .context("failed to composite the native cursor")?;
    // SAFETY: flushes this thread's queued GDI drawing before direct DIB access.
    if !unsafe { GdiFlush() }.as_bool() {
        return Err(WindowsError::from_thread()).context("failed to flush cursor drawing");
    }

    for (row, source) in dib
        .pixels_mut()
        .chunks_exact(patch_stride)
        .take(rows)
        .enumerate()
    {
        let start = (patch_y + row) * frame_stride + patch_x;
        swap_red_blue_opaque(source, &mut rgba[start..start + patch_stride]);
    }
    Frame::new(origin, width, height, rgba).context("cursor compositing produced an invalid frame")
}

/// Converts RGBA to BGRA (or back) with an opaque alpha byte.
fn swap_red_blue_opaque(source: &[u8], destination: &mut [u8]) {
    for (source, destination) in source
        .as_chunks::<4>()
        .0
        .iter()
        .zip(destination.as_chunks_mut::<4>().0.iter_mut())
    {
        *destination = [source[2], source[1], source[0], u8::MAX];
    }
}

fn rgba_len(width: u32, height: u32) -> Result<usize> {
    usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(RGBA_CHANNELS))
        .context("capture buffer size overflow")
}

struct OwnedIconInfo(ICONINFO);

impl OwnedIconInfo {
    /// The drawn cursor size: the color bitmap, or the top half of a
    /// monochrome AND/XOR mask.
    fn bitmap_size(&self) -> Option<(u32, u32)> {
        let (bitmap, monochrome) = if self.0.hbmColor.is_invalid() {
            (self.0.hbmMask, true)
        } else {
            (self.0.hbmColor, false)
        };
        if bitmap.is_invalid() {
            return None;
        }
        let mut info = BITMAP::default();
        // SAFETY: `bitmap` is a live GDI bitmap owned by this struct and `info`
        // is a writable BITMAP of the size passed.
        let written = unsafe {
            GetObjectW(
                HGDIOBJ(bitmap.0),
                i32::try_from(size_of::<BITMAP>()).ok()?,
                Some(std::ptr::from_mut(&mut info).cast()),
            )
        };
        if written == 0 {
            return None;
        }
        let height = if monochrome {
            info.bmHeight / 2
        } else {
            info.bmHeight
        };
        Some((
            u32::try_from(info.bmWidth)
                .ok()
                .filter(|width| *width > 0)?,
            u32::try_from(height).ok().filter(|height| *height > 0)?,
        ))
    }
}

impl Drop for OwnedIconInfo {
    fn drop(&mut self) {
        for bitmap in [self.0.hbmMask, self.0.hbmColor] {
            if !bitmap.is_invalid() {
                // SAFETY: GetIconInfo allocated these bitmaps for the caller.
                let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            }
        }
    }
}

struct DibSurface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: NonNull<u8>,
    len: usize,
}

impl DibSurface {
    fn new(width: u32, height: u32, len: usize) -> Result<Self> {
        let width = i32::try_from(width).context("capture width exceeds the GDI limit")?;
        let height = i32::try_from(height).context("capture height exceeds the GDI limit")?;
        let image_size = u32::try_from(len).context("capture is too large for a GDI bitmap")?;
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = u32::try_from(size_of_val(&info.bmiHeader))
            .expect("BITMAPINFOHEADER structure size always fits u32");
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        info.bmiHeader.biSizeImage = image_size;

        // SAFETY: a null source DC requests a memory DC compatible with the screen.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(WindowsError::from_thread()).context("failed to create a cursor memory DC");
        }

        let mut bits = std::ptr::null_mut();
        // SAFETY: `info` describes a valid top-down 32-bit DIB and `bits` is a
        // writable output pointer. No shared file mapping is used.
        let bitmap = match unsafe {
            CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        } {
            Ok(bitmap) => bitmap,
            Err(error) => {
                // SAFETY: `dc` was created above and is not selected elsewhere.
                let _ = unsafe { DeleteDC(dc) };
                return Err(error).context("failed to create a cursor compositing bitmap");
            }
        };
        let Some(bits) = NonNull::new(bits.cast::<u8>()) else {
            // SAFETY: these resources were created above and are still unselected.
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            let _ = unsafe { DeleteDC(dc) };
            bail!("cursor compositing bitmap returned no pixel storage");
        };

        // SAFETY: both handles are valid and the bitmap is not selected into
        // another DC. The returned previous object is restored by Drop.
        let previous = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        if previous.is_invalid() {
            // SAFETY: selection failed, so the bitmap and DC remain independently owned.
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            let _ = unsafe { DeleteDC(dc) };
            return Err(WindowsError::from_thread())
                .context("failed to select the cursor compositing bitmap");
        }

        Ok(Self {
            dc,
            bitmap,
            previous,
            bits,
            len,
        })
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        // SAFETY: CreateDIBSection allocated exactly `len` bytes for this 32-bit
        // bitmap, and `self` uniquely owns access until it is dropped.
        unsafe { slice::from_raw_parts_mut(self.bits.as_ptr(), self.len) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        // SAFETY: all handles are owned by this guard; restoring the previous
        // selection is required before deleting the bitmap and its memory DC.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bgra_to_opaque_rgba_in_place, composite_cursor_patch, region_within, rgba_len,
        union_bounds, OwnedIconInfo, PatchRect,
    };
    use crate::frame::{Frame, PhysicalPoint, PhysicalRect};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetIconInfo, LoadCursorW, HICON, ICONINFO, IDC_ARROW, IDC_IBEAM,
    };

    fn sample_frame(width: u32, height: u32) -> Frame {
        let rgba = (0..width * height * 4)
            .map(|index| {
                if index % 4 == 3 {
                    255
                } else {
                    (index * 37 % 251) as u8
                }
            })
            .collect();
        Frame::new(PhysicalPoint::new(-7, 3), width, height, rgba).unwrap()
    }

    #[test]
    fn patch_rect_clips_to_the_frame() {
        assert_eq!(
            PatchRect::clipped(-5, 2, 32, 32, 20, 10),
            Some(PatchRect {
                x: 0,
                y: 2,
                width: 20,
                height: 8
            })
        );
        assert_eq!(PatchRect::clipped(20, 0, 32, 32, 20, 10), None);
        assert_eq!(PatchRect::clipped(-40, 0, 32, 32, 20, 10), None);
    }

    #[test]
    #[allow(unsafe_code)]
    fn cursor_patch_matches_compositing_over_the_whole_frame() {
        for id in [IDC_ARROW, IDC_IBEAM] {
            // SAFETY: loading a shared system cursor has no preconditions.
            let cursor = HICON(unsafe { LoadCursorW(None, id) }.unwrap().0);
            let mut info = ICONINFO::default();
            // SAFETY: `cursor` is a valid shared cursor and `info` is writable.
            unsafe { GetIconInfo(cursor, &mut info) }.unwrap();
            let (width, height) = OwnedIconInfo(info).bitmap_size().expect("cursor size");
            for (draw_x, draw_y) in [(10, 12), (-9, -4), (90, 50), (95, 2)] {
                let frame = sample_frame(100, 60);
                let full = PatchRect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 60,
                };
                let expected =
                    composite_cursor_patch(frame.clone(), cursor, draw_x, draw_y, full).unwrap();
                let actual = match PatchRect::clipped(draw_x, draw_y, width, height, 100, 60) {
                    Some(patch) => {
                        composite_cursor_patch(frame.clone(), cursor, draw_x, draw_y, patch)
                            .unwrap()
                    }
                    None => frame.clone(),
                };
                assert_eq!(actual, expected, "cursor at {draw_x},{draw_y}");
                if draw_x == 10 {
                    assert_ne!(actual, frame, "the cursor should change some pixels");
                }
            }
        }
    }

    #[test]
    fn region_must_lie_fully_inside_the_desktop_bounds() {
        let desktop = RECT {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let region = |x, y, width, height| {
            PhysicalRect::new(PhysicalPoint::new(x, y), width, height).unwrap()
        };
        assert!(region_within(desktop, region(-1920, 0, 3840, 1080)));
        assert!(region_within(desktop, region(-100, 10, 200, 20)));
        assert!(
            !region_within(desktop, region(-1921, 0, 10, 10)),
            "left of the desktop"
        );
        assert!(
            !region_within(desktop, region(1900, 0, 30, 10)),
            "past the right edge"
        );
        assert!(
            !region_within(desktop, region(0, 1075, 10, 10)),
            "below the bottom"
        );
    }

    #[test]
    fn union_bounds_spans_monitors_with_negative_origins_and_mixed_sizes() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        assert!(union_bounds(&[]).is_none());

        // A 4K monitor left of a 1080p primary, plus a portrait monitor above and to the right.
        let monitors = [
            rect(0, 0, 1920, 1080),
            rect(-3840, -540, 0, 1620),
            rect(1920, -1200, 2760, 720),
        ];
        let bounds = union_bounds(&monitors).unwrap();
        assert_eq!(
            (bounds.left, bounds.top, bounds.right, bounds.bottom),
            (-3840, -1200, 2760, 1620)
        );
        // Every monitor lands inside the frame at a non-negative offset.
        for monitor in &monitors {
            assert!(monitor.left - bounds.left >= 0 && monitor.top - bounds.top >= 0);
            assert!(monitor.right - bounds.left <= bounds.right - bounds.left);
            assert!(monitor.bottom - bounds.top <= bounds.bottom - bounds.top);
        }

        let single = union_bounds(&monitors[1..2]).unwrap();
        assert_eq!((single.left, single.top), (-3840, -540));
    }

    #[test]
    fn capture_conversion_swaps_red_and_blue_and_forces_opaque_alpha() {
        let mut pixels = [30, 20, 10, 0, 60, 50, 40, 7];

        bgra_to_opaque_rgba_in_place(&mut pixels);

        assert_eq!(pixels, [10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn rgba_length_checks_multiplication_overflow() {
        assert_eq!(rgba_len(2, 3).expect("small image should fit"), 24);
        assert!(rgba_len(u32::MAX, u32::MAX).is_err());
    }
}
