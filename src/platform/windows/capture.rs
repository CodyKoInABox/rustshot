//! One-shot Windows monitor capture with optional native cursor compositing.

#![allow(unsafe_code)]

use std::{mem::size_of, ptr::NonNull, slice};

use anyhow::{bail, Context, Result};
use windows::{
    core::Error as WindowsError,
    Win32::{
        Foundation::POINT,
        Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetObjectW,
            SelectObject, BITMAP, BITMAPINFO, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
        },
        UI::WindowsAndMessaging::{
            DrawIconEx, GetCursorInfo, GetCursorPos, GetIconInfo, CURSORINFO, CURSOR_SHOWING,
            DI_NORMAL, HICON, ICONINFO,
        },
    },
};
use xcap::Monitor;

use crate::frame::{Frame, PhysicalPoint};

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
    let monitor = Monitor::from_point(x, y)
        .with_context(|| format!("no capturable monitor contains ({x}, {y})"))?;
    let frame = capture_monitor(&monitor)?;
    include_cursor_if_requested(frame, include_cursor)
}

/// Captures every attached monitor and composites them into one virtual-desktop
/// frame. Gaps between monitors are opaque black.
pub fn capture_virtual_desktop() -> Result<Frame> {
    capture_virtual_desktop_with_cursor(false)
}

/// Captures the virtual desktop and optionally composites the native pointer.
pub fn capture_virtual_desktop_with_cursor(include_cursor: bool) -> Result<Frame> {
    let monitors = Monitor::all().context("failed to enumerate monitors")?;
    if monitors.is_empty() {
        bail!("Windows reported no capturable monitors");
    }

    let mut captures = Vec::with_capacity(monitors.len());
    let mut left = i64::MAX;
    let mut top = i64::MAX;
    let mut right = i64::MIN;
    let mut bottom = i64::MIN;

    for monitor in monitors {
        let x = monitor.x().context("failed to read monitor x coordinate")?;
        let y = monitor.y().context("failed to read monitor y coordinate")?;
        let image = monitor
            .capture_image()
            .with_context(|| format!("failed to capture monitor at physical origin ({x}, {y})"))?;
        let width = image.width();
        let height = image.height();
        if width == 0 || height == 0 {
            bail!("monitor at ({x}, {y}) returned an empty capture");
        }

        let monitor_right = i64::from(x) + i64::from(width);
        let monitor_bottom = i64::from(y) + i64::from(height);
        left = left.min(i64::from(x));
        top = top.min(i64::from(y));
        right = right.max(monitor_right);
        bottom = bottom.max(monitor_bottom);
        captures.push(CapturedMonitor {
            x,
            y,
            width,
            height,
            rgba: image.into_raw(),
        });
    }

    let width =
        u32::try_from(right - left).context("virtual desktop width is not representable")?;
    let height =
        u32::try_from(bottom - top).context("virtual desktop height is not representable")?;
    let origin = PhysicalPoint::new(
        i32::try_from(left).context("virtual desktop x origin is not representable")?,
        i32::try_from(top).context("virtual desktop y origin is not representable")?,
    );
    let byte_len = rgba_len(width, height)?;
    let mut rgba = vec![0_u8; byte_len];

    let destination_stride = usize::try_from(width)
        .context("virtual desktop width does not fit this platform")?
        .checked_mul(RGBA_CHANNELS)
        .context("virtual desktop row size overflow")?;

    for capture in captures {
        composite_monitor(&capture, left, top, destination_stride, &mut rgba)?;
    }
    // Runs after compositing: monitor pixels carry the capture's alpha, and gaps
    // between irregular monitor layouts must stay visible black, not transparent.
    force_opaque_alpha(&mut rgba);

    let frame = Frame::new(origin, width, height, rgba).context("invalid virtual desktop frame")?;
    include_cursor_if_requested(frame, include_cursor)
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

fn capture_monitor(monitor: &Monitor) -> Result<Frame> {
    let x = monitor.x().context("failed to read monitor x coordinate")?;
    let y = monitor.y().context("failed to read monitor y coordinate")?;
    let image = monitor
        .capture_image()
        .with_context(|| format!("failed to capture monitor at ({x}, {y})"))?;

    let width = image.width();
    let height = image.height();
    let mut rgba = image.into_raw();
    force_opaque_alpha(&mut rgba);
    Frame::new(PhysicalPoint::new(x, y), width, height, rgba)
        .context("monitor capture returned an invalid frame")
}

/// Screen captures do not reliably fill the alpha byte. Leaving it at zero makes
/// PNG files and clipboard consumers treat the screenshot as transparent.
fn force_opaque_alpha(rgba: &mut [u8]) {
    for alpha in rgba.iter_mut().skip(3).step_by(RGBA_CHANNELS) {
        *alpha = u8::MAX;
    }
}

fn composite_monitor(
    capture: &CapturedMonitor,
    virtual_left: i64,
    virtual_top: i64,
    destination_stride: usize,
    destination: &mut [u8],
) -> Result<()> {
    let source_stride = usize::try_from(capture.width)
        .context("monitor width does not fit this platform")?
        .checked_mul(RGBA_CHANNELS)
        .context("monitor row size overflow")?;
    let expected_source_len = rgba_len(capture.width, capture.height)?;
    if capture.rgba.len() != expected_source_len {
        bail!(
            "monitor capture buffer has {} bytes, expected {expected_source_len}",
            capture.rgba.len()
        );
    }

    let x_offset = usize::try_from(i64::from(capture.x) - virtual_left)
        .context("monitor has an invalid virtual-desktop x offset")?;
    let y_offset = usize::try_from(i64::from(capture.y) - virtual_top)
        .context("monitor has an invalid virtual-desktop y offset")?;
    let x_bytes = x_offset
        .checked_mul(RGBA_CHANNELS)
        .context("monitor destination x offset overflow")?;
    let row_count =
        usize::try_from(capture.height).context("monitor height does not fit this platform")?;

    for row in 0..row_count {
        let source_start = row
            .checked_mul(source_stride)
            .context("monitor source row offset overflow")?;
        let source_end = source_start
            .checked_add(source_stride)
            .context("monitor source row end overflow")?;
        let destination_start = y_offset
            .checked_add(row)
            .and_then(|row| row.checked_mul(destination_stride))
            .and_then(|row| row.checked_add(x_bytes))
            .context("monitor destination row offset overflow")?;
        let destination_end = destination_start
            .checked_add(source_stride)
            .context("monitor destination row end overflow")?;
        let output = destination
            .get_mut(destination_start..destination_end)
            .context("monitor lies outside the virtual desktop buffer")?;
        output.copy_from_slice(&capture.rgba[source_start..source_end]);
    }

    Ok(())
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

struct CapturedMonitor {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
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
        composite_cursor_patch, composite_monitor, force_opaque_alpha, rgba_len, CapturedMonitor,
        OwnedIconInfo, PatchRect,
    };
    use crate::frame::{Frame, PhysicalPoint};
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
    fn forced_alpha_makes_every_capture_pixel_opaque() {
        let mut rgba = vec![10, 20, 30, 0, 40, 50, 60, 0];

        force_opaque_alpha(&mut rgba);

        assert_eq!(rgba, [10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn composited_zero_alpha_monitor_pixels_become_opaque() {
        let capture = CapturedMonitor {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 0],
        };
        let mut destination = vec![0; 4];

        composite_monitor(&capture, 0, 0, 4, &mut destination)
            .expect("valid monitor should composite");
        force_opaque_alpha(&mut destination);

        assert_eq!(destination, [1, 2, 3, 255]);
    }

    #[test]
    fn monitor_pixels_are_composited_at_their_virtual_desktop_offset() {
        let capture = CapturedMonitor {
            x: -1,
            y: 2,
            width: 2,
            height: 1,
            rgba: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        let mut destination = vec![0; 4 * 2 * 4];

        composite_monitor(&capture, -2, 1, 4 * 4, &mut destination)
            .expect("valid monitor should composite");

        assert_eq!(&destination[20..28], capture.rgba.as_slice());
        assert!(destination[..20].iter().all(|byte| *byte == 0));
        assert!(destination[28..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn monitor_compositing_rejects_a_malformed_capture_buffer() {
        let capture = CapturedMonitor {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            rgba: vec![0; 3],
        };
        let mut destination = vec![0; 2 * 2 * 4];

        assert!(composite_monitor(&capture, 0, 0, 2 * 4, &mut destination).is_err());
    }

    #[test]
    fn rgba_length_checks_multiplication_overflow() {
        assert_eq!(rgba_len(2, 3).expect("small image should fit"), 24);
        assert!(rgba_len(u32::MAX, u32::MAX).is_err());
    }
}
