//! Pin to screen: a borderless, always-on-top window that shows a finished
//! screenshot where it was taken.
//!
//! Each pin is one plain Win32 window on the UI thread, painted with GDI from a
//! single top-down 32-bit DIB section: the pixels exist once per pin, with no
//! second copy of the frame. A pin has no timer, thread or message of its own
//! while it sits there, so it costs no CPU when idle. The only timer is a
//! one-shot after a zoom below 100%, which repaints once with the smoother
//! (slower) filter and is gone again.
//!
//! The window is in physical pixels, so the image appears at the size and place
//! it was captured on any DPI setting, and 100% always means one image pixel
//! per screen pixel.

#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    ptr::NonNull,
    rc::Rc,
    slice,
    sync::Once,
};

use anyhow::{bail, Context, Result};
use windows::{
    core::{w, Error as WindowsError, PCWSTR},
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
            EndPaint, InvalidateRect, RestoreDC, SaveDC, SelectClipRgn, SelectObject,
            SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO, BI_RGB, COLORONCOLOR,
            DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::GetKeyState,
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                DestroyWindow, GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
                KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SetCursor,
                SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, TrackPopupMenu, CS_DBLCLKS, CS_DROPSHADOW, GWLP_USERDATA,
                GWL_EXSTYLE, HMENU, HTCAPTION, IDC_SIZEALL, LWA_ALPHA, MF_CHECKED, MF_GRAYED,
                MF_POPUP, MF_SEPARATOR, MF_STRING, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER,
                SW_SHOWNOACTIVATE, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_CLOSE, WM_COMMAND,
                WM_CONTEXTMENU, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
                WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCRBUTTONDOWN,
                WM_NCRBUTTONUP, WM_NULL, WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW,
                WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
};

use crate::frame::{Frame, PhysicalPoint};

/// What a pin asks of the app, which owns the clipboard, the settings and the
/// save dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PinAction {
    Copy,
    Save,
}

/// The app side of the pins. Both closures run on the UI thread.
pub struct PinHost {
    /// Receives the original image, without zoom or opacity.
    pub on_action: Box<dyn Fn(PinAction, Frame)>,
    /// Called just before the context menu opens, so it can follow the theme.
    pub prepare_menu: Box<dyn Fn()>,
}

const CLASS_NAME: PCWSTR = w!("RustShotPin");
const WINDOW_TITLE: PCWSTR = w!("RustShot pinned screenshot");

const MENU_COPY: usize = 1;
const MENU_SAVE: usize = 2;
const MENU_ACTUAL_SIZE: usize = 3;
const MENU_CLOSE: usize = 4;
/// Opacity items are numbered `MENU_OPACITY_BASE + percent`.
const MENU_OPACITY_BASE: usize = 1000;

/// Opacity choices in percent, the first being the default.
pub const OPACITY_CHOICES: [u8; 5] = [100, 90, 75, 50, 25];
const MIN_OPACITY: u8 = 10;
const OPACITY_STEP: u8 = 5;

const QUALITY_TIMER: usize = 1;
/// How long the wheel must rest before the smooth filter repaints.
const QUALITY_DELAY_MS: u32 = 150;

/// Largest smoothed copy kept per pin, in bytes. Above it (very high zoom of a large
/// image) the pin stretches on every repaint instead, as it did before the cache.
const MAX_CACHE_BYTES: usize = 64 << 20;

const MK_CONTROL: usize = 0x0008;
const WHEEL_DELTA: f64 = 120.0;

/// Zoom factor of one wheel notch.
const ZOOM_PER_NOTCH: f64 = 1.1;
const MIN_ZOOM: f64 = 0.1;
const MAX_ZOOM: f64 = 8.0;
/// Windows reject windows much larger than this.
const MAX_WINDOW_SIDE: i32 = 16_384;
/// The smaller side of a shrunken pin stays at least this long, so it can still be grabbed.
const MIN_SHORT_SIDE: i32 = 16;
/// A wheel step that crosses 100% stops there when it lands this close.
const SNAP_RANGE: f64 = 0.06;

/// The pure geometry of a pin: where it goes when the zoom changes.
pub mod view {
    use super::{MAX_WINDOW_SIDE, MAX_ZOOM, MIN_SHORT_SIDE, MIN_ZOOM, SNAP_RANGE};

    /// The smallest and largest zoom allowed for an image of this size.
    #[must_use]
    pub fn zoom_limits(width: u32, height: u32) -> (f64, f64) {
        let short = f64::from(width.min(height).max(1));
        let long = f64::from(width.max(height).max(1));
        let lowest = MIN_ZOOM.max(f64::from(MIN_SHORT_SIDE) / short).min(1.0);
        let highest = MAX_ZOOM.min(f64::from(MAX_WINDOW_SIDE) / long).max(1.0);
        (lowest, highest)
    }

    /// The zoom after multiplying by `factor`, kept within the limits and stopping at
    /// 100% when a step crosses it.
    #[must_use]
    pub fn next_zoom(zoom: f64, factor: f64, width: u32, height: u32) -> f64 {
        let (lowest, highest) = zoom_limits(width, height);
        let next = (zoom * factor).clamp(lowest, highest);
        let crosses = (zoom - 1.0) * (next - 1.0) < 0.0 && (next - 1.0).abs() < SNAP_RANGE;
        if crosses {
            1.0
        } else {
            next
        }
    }

    /// The window size in pixels for an image shown at `zoom`.
    #[must_use]
    pub fn window_size(width: u32, height: u32, zoom: f64) -> (i32, i32) {
        let side =
            |length: u32| ((f64::from(length) * zoom).round() as i32).clamp(1, MAX_WINDOW_SIDE);
        (side(width), side(height))
    }

    /// The window's top-left corner after it changes from `old` to `new` pixels, so
    /// the image point under `anchor` stays under it.
    #[must_use]
    pub fn anchored_origin(
        left: i32,
        top: i32,
        old: (i32, i32),
        new: (i32, i32),
        anchor: (i32, i32),
    ) -> (i32, i32) {
        let along = |origin: i32, old: i32, new: i32, anchor: i32| {
            let ratio = f64::from(new) / f64::from(old.max(1));
            (f64::from(anchor) - f64::from(anchor - origin) * ratio).round() as i32
        };
        (
            along(left, old.0, new.0, anchor.0),
            along(top, old.1, new.1, anchor.1),
        )
    }

    /// The opacity after `notches` wheel notches (positive makes it more opaque).
    #[must_use]
    pub fn next_opacity(percent: u8, notches: i32) -> u8 {
        let step = i32::from(super::OPACITY_STEP) * notches;
        let next = (i32::from(percent) + step).clamp(i32::from(super::MIN_OPACITY), 100);
        u8::try_from(next).unwrap_or(100)
    }
}

/// Straight-alpha RGBA to the opaque BGRX a DIB section wants.
pub fn rgba_to_bgrx(rgba: &[u8], bgrx: &mut [u8]) {
    let (source, _) = rgba.as_chunks::<4>();
    let (target, _) = bgrx.as_chunks_mut::<4>();
    for (source, target) in source.iter().zip(target) {
        *target = [source[2], source[1], source[0], 255];
    }
}

/// The opposite conversion, for handing the original image back out.
pub fn bgrx_to_rgba(bgrx: &[u8], rgba: &mut [u8]) {
    let (source, _) = bgrx.as_chunks::<4>();
    let (target, _) = rgba.as_chunks_mut::<4>();
    for (source, target) in source.iter().zip(target) {
        *target = [source[2], source[1], source[0], 255];
    }
}

/// The one copy of the image: a memory DC holding a top-down DIB section.
struct Pixels {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: NonNull<u8>,
    len: usize,
}

impl Pixels {
    fn from_frame(frame: &Frame) -> Result<Self> {
        let width = i32::try_from(frame.width()).context("image is too wide to pin")?;
        let height = i32::try_from(frame.height()).context("image is too tall to pin")?;
        let mut pixels = Self::blank(width, height)?;
        rgba_to_bgrx(frame.rgba(), pixels.bytes_mut());
        Ok(pixels)
    }

    /// An uninitialized top-down 32-bit bitmap of this size, selected into its own memory DC.
    fn blank(width: i32, height: i32) -> Result<Self> {
        let len = usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4;
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize =
            u32::try_from(size_of_val(&info.bmiHeader)).expect("BITMAPINFOHEADER size fits u32");
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        info.bmiHeader.biSizeImage = u32::try_from(len).context("image is too large to pin")?;

        // SAFETY: a null source DC requests a memory DC compatible with the screen.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(WindowsError::from_thread()).context("could not create the pin's DC");
        }
        let mut bits = std::ptr::null_mut();
        // SAFETY: `info` describes a valid top-down 32-bit DIB; `bits` is a writable output.
        let bitmap = match unsafe {
            CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
        } {
            Ok(bitmap) => bitmap,
            Err(error) => {
                // SAFETY: the DC was created above and nothing is selected into it.
                let _ = unsafe { DeleteDC(dc) };
                return Err(error).context("could not allocate the pin's bitmap");
            }
        };
        let Some(bits) = NonNull::new(bits.cast::<u8>()) else {
            // SAFETY: both objects were created above and are not selected anywhere.
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            let _ = unsafe { DeleteDC(dc) };
            bail!("the pin's bitmap has no pixel storage");
        };
        // SAFETY: both handles are valid and the bitmap is selected into no other DC.
        let previous = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        Ok(Self {
            dc,
            bitmap,
            previous,
            bits,
            len,
        })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: CreateDIBSection allocated exactly `len` bytes, owned until Drop.
        unsafe { slice::from_raw_parts(self.bits.as_ptr(), self.len) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `bytes` and `&mut self` makes the access unique.
        unsafe { slice::from_raw_parts_mut(self.bits.as_ptr(), self.len) }
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        // SAFETY: the handles are owned here. The previous object is restored
        // before the bitmap and its DC are deleted.
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The state of one pin window. Methods take `&self` because Windows re-enters the
/// window procedure while they run (resizing sends messages).
struct Pin {
    pixels: Pixels,
    origin: PhysicalPoint,
    width: u32,
    height: u32,
    zoom: Cell<f64>,
    opacity: Cell<u8>,
    /// Whether the smooth filter may be used for a shrunken image. False
    /// while the wheel is still turning.
    smooth: Cell<bool>,
    /// The image smoothed to the current zoom, built once the wheel rests, so later
    /// repaints only copy it. Dropped when the zoom changes.
    cache: RefCell<Option<Pixels>>,
    host: Rc<PinHost>,
}

thread_local! {
    static PINS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// Opacity of the last change made to any pin, used for the next new pin. Lives only
    /// while the app runs and is not written to the configuration.
    static LAST_OPACITY: Cell<u8> = const { Cell::new(100) };
}

/// Pins the frame: shows it at its capture position in a new window and
/// returns that window's handle.
pub fn pin_frame(frame: &Frame, host: Rc<PinHost>) -> Result<isize> {
    register_class()?;
    let pin = Box::new(Pin {
        pixels: Pixels::from_frame(frame)?,
        origin: frame.origin(),
        width: frame.width(),
        height: frame.height(),
        zoom: Cell::new(1.0),
        opacity: Cell::new(LAST_OPACITY.with(Cell::get)),
        smooth: Cell::new(true),
        cache: RefCell::new(None),
        host,
    });
    let (width, height) = view::window_size(pin.width, pin.height, 1.0);
    // SAFETY: a null module name returns this executable's handle.
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null()) }?.0);
    // SAFETY: a plain top-level popup of the class registered above.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            WINDOW_TITLE,
            WS_POPUP,
            pin.origin.x(),
            pin.origin.y(),
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .context("could not create the pin window")?;
    let state = Box::into_raw(pin);
    // SAFETY: the pointer stays valid until WM_NCDESTROY reclaims it.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
    // Early messages (such as the size limits) ran before the state was
    // attached, so place the window once more now that it can answer them.
    // SAFETY: `hwnd` is the window created above.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            (*state).origin.x(),
            (*state).origin.y(),
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    PINS.with(|pins| pins.borrow_mut().push(hwnd.0 as isize));
    let opacity = LAST_OPACITY.with(Cell::get);
    if opacity != 100 {
        // SAFETY: the state was attached above and is freed only by WM_NCDESTROY.
        unsafe { &*state }.set_opacity(hwnd, opacity);
    }
    Ok(hwnd.0 as isize)
}

/// Top-left corner for a pin of this size placed at the mouse pointer, kept inside the work
/// area of the monitor under the pointer when it fits.
#[must_use]
pub fn pointer_placement(width: u32, height: u32) -> (i32, i32) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    let mut cursor = POINT::default();
    // SAFETY: a writable output.
    let _ = unsafe { GetCursorPos(&mut cursor) };
    // SAFETY: MonitorFromPoint always returns a monitor with this flag; the struct carries
    // its size as the API requires.
    let work = unsafe {
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcWork)
    };
    let Some(area) = work else {
        return (cursor.x, cursor.y);
    };
    let place = |start: i32, length: u32, low: i32, high: i32| {
        let length = i32::try_from(length).unwrap_or(i32::MAX);
        if length >= high - low {
            low
        } else {
            start.clamp(low, high - length)
        }
    };
    (
        place(cursor.x, width, area.left, area.right),
        place(cursor.y, height, area.top, area.bottom),
    )
}

/// Closes every pin. Returns how many there were.
pub fn close_all() -> usize {
    let handles = PINS.with(|pins| pins.borrow().clone());
    for handle in &handles {
        // SAFETY: handles of pins that are already gone make DestroyWindow fail harmlessly.
        let _ = unsafe { DestroyWindow(HWND(*handle as *mut _)) };
    }
    handles.len()
}

/// How many pins are open.
#[must_use]
pub fn open_count() -> usize {
    PINS.with(|pins| pins.borrow().len())
}

fn register_class() -> Result<()> {
    static REGISTER: Once = Once::new();
    let mut failure = None;
    REGISTER.call_once(|| {
        // SAFETY: a null module name returns this executable's handle.
        let instance = HINSTANCE(
            unsafe { GetModuleHandleW(PCWSTR::null()) }
                .map(|module| module.0)
                .unwrap_or_default(),
        );
        let class = WNDCLASSEXW {
            cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).expect("WNDCLASSEXW size fits u32"),
            style: CS_DBLCLKS | CS_DROPSHADOW,
            lpfnWndProc: Some(pin_window_proc),
            hInstance: instance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: the class is fully initialized and its name is static.
        if unsafe { RegisterClassExW(&class) } == 0 {
            failure = Some(WindowsError::from_thread());
        }
    });
    match failure {
        Some(error) => Err(error).context("could not register the pin window class"),
        None => Ok(()),
    }
}

impl Pin {
    fn window_rect(hwnd: HWND) -> RECT {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a writable output for a live window.
        let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
        rect
    }

    /// Resizes the window to `zoom`, keeping the image point under `anchor` (screen
    /// pixels) where it is.
    fn set_zoom(&self, hwnd: HWND, zoom: f64, anchor: Option<(i32, i32)>) {
        if (zoom - self.zoom.get()).abs() < f64::EPSILON {
            return;
        }
        let rect = Self::window_rect(hwnd);
        let old = (rect.right - rect.left, rect.bottom - rect.top);
        let new = view::window_size(self.width, self.height, zoom);
        let anchor = anchor.unwrap_or((rect.left + old.0 / 2, rect.top + old.1 / 2));
        let (x, y) = view::anchored_origin(rect.left, rect.top, old, new, anchor);
        self.zoom.set(zoom);
        self.smooth.set(false);
        self.cache.borrow_mut().take();
        // SAFETY: `hwnd` is this pin's live window.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                new.0,
                new.1,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
            if (zoom - 1.0).abs() > f64::EPSILON {
                // One repaint with the smooth filter once the wheel rests.
                SetTimer(Some(hwnd), QUALITY_TIMER, QUALITY_DELAY_MS, None);
            } else {
                let _ = KillTimer(Some(hwnd), QUALITY_TIMER);
            }
        }
    }

    fn set_opacity(&self, hwnd: HWND, percent: u8) {
        let percent = percent.clamp(MIN_OPACITY, 100);
        self.opacity.set(percent);
        LAST_OPACITY.with(|last| last.set(percent));
        // The layered style makes Windows composite the window separately, so it
        // is only on while the pin is see-through.
        // SAFETY: `hwnd` is this pin's live window.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let layered = WS_EX_LAYERED.0 as isize;
            if percent == 100 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !layered);
            } else {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | layered);
                let alpha = u8::try_from(u32::from(percent) * 255 / 100).unwrap_or(255);
                let _ = SetLayeredWindowAttributes(hwnd, Default::default(), alpha, LWA_ALPHA);
            }
        }
    }

    /// The image as it was pinned, for copy and save.
    fn original(&self) -> Option<Frame> {
        let mut rgba = vec![0_u8; self.pixels.len];
        bgrx_to_rgba(self.pixels.bytes(), &mut rgba);
        Frame::new(self.origin, self.width, self.height, rgba).ok()
    }

    fn command(&self, hwnd: HWND, id: usize) {
        match id {
            MENU_COPY | MENU_SAVE => {
                let action = if id == MENU_COPY {
                    PinAction::Copy
                } else {
                    PinAction::Save
                };
                if let Some(frame) = self.original() {
                    (self.host.on_action)(action, frame);
                }
            }
            MENU_ACTUAL_SIZE => self.set_zoom(hwnd, 1.0, None),
            // Closing frees this state, so it is queued instead of done here.
            // SAFETY: posting to this pin's own live window.
            MENU_CLOSE => unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            other if other > MENU_OPACITY_BASE && other <= MENU_OPACITY_BASE + 100 => {
                let percent = u8::try_from(other - MENU_OPACITY_BASE).unwrap_or(100);
                self.set_opacity(hwnd, percent);
            }
            _ => {}
        }
    }

    fn wheel(&self, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
        // The high word is the signed wheel delta, 120 per notch (less on high-resolution wheels).
        let delta = f64::from((wparam.0 >> 16) as u16 as i16);
        let notches = delta / WHEEL_DELTA;
        if wparam.0 & MK_CONTROL != 0 {
            let whole = notches.round() as i32;
            let steps = if whole == 0 {
                notches.signum() as i32
            } else {
                whole
            };
            self.set_opacity(hwnd, view::next_opacity(self.opacity.get(), steps));
            return;
        }
        // The position is in screen coordinates, one signed 16-bit value each.
        let x = i32::from(lparam.0 as u16 as i16);
        let y = i32::from((lparam.0 >> 16) as u16 as i16);
        let zoom = view::next_zoom(
            self.zoom.get(),
            ZOOM_PER_NOTCH.powf(notches),
            self.width,
            self.height,
        );
        self.set_zoom(hwnd, zoom, Some((x, y)));
    }

    fn key_down(&self, hwnd: HWND, key: u32) {
        // SAFETY: reads the state of the Ctrl key.
        let control = unsafe { GetKeyState(0x11) } < 0;
        match key {
            0x1B => self.command(hwnd, MENU_CLOSE),
            0x30 | 0x31 | 0x60 | 0x61 => self.command(hwnd, MENU_ACTUAL_SIZE),
            0x43 if control => self.command(hwnd, MENU_COPY),
            0x53 if control => self.command(hwnd, MENU_SAVE),
            // + and - (main row and keypad) zoom around the center.
            0x6B | 0xBB => self.zoom_by(hwnd, ZOOM_PER_NOTCH),
            0x6D | 0xBD => self.zoom_by(hwnd, 1.0 / ZOOM_PER_NOTCH),
            _ => {}
        }
    }

    fn zoom_by(&self, hwnd: HWND, factor: f64) {
        let zoom = view::next_zoom(self.zoom.get(), factor, self.width, self.height);
        self.set_zoom(hwnd, zoom, None);
    }

    /// Copies the cached smoothed image if there is one of this size. Returns false otherwise.
    fn blit_cached(&self, hdc: HDC, width: i32, height: i32) -> bool {
        let cache = self.cache.borrow();
        let Some(cached) = cache.as_ref() else {
            return false;
        };
        if cached.len
            != usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4
        {
            return false;
        }
        // SAFETY: both DCs are valid; the cached bitmap is exactly width x height.
        unsafe {
            let _ = BitBlt(hdc, 0, 0, width, height, Some(cached.dc), 0, 0, SRCCOPY);
        }
        true
    }

    /// Keeps a copy of the smoothed image just painted on the given DC. Skipped above the size
    /// cap; failure only means later repaints stretch as before.
    fn store_painted(&self, hdc: HDC, width: i32, height: i32) {
        if self.cache.borrow().is_some() {
            return;
        }
        let bytes = usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4;
        if width <= 0 || height <= 0 || bytes > MAX_CACHE_BYTES {
            return;
        }
        let Ok(cached) = Pixels::blank(width, height) else {
            return;
        };
        // SAFETY: both DCs are valid and the target is exactly width x height.
        unsafe {
            let _ = BitBlt(cached.dc, 0, 0, width, height, Some(hdc), 0, 0, SRCCOPY);
        }
        *self.cache.borrow_mut() = Some(cached);
    }

    fn paint(&self, hwnd: HWND) {
        let mut paint = PAINTSTRUCT::default();
        // SAFETY: BeginPaint and EndPaint bracket all drawing on a live window.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut paint);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let (width, height) = (client.right - client.left, client.bottom - client.top);
            let (image_width, image_height) = (
                i32::try_from(self.width).unwrap_or(i32::MAX),
                i32::try_from(self.height).unwrap_or(i32::MAX),
            );
            let mut cached = false;
            if width == image_width && height == image_height {
                let _ = BitBlt(
                    hdc,
                    0,
                    0,
                    width,
                    height,
                    Some(self.pixels.dc),
                    0,
                    0,
                    SRCCOPY,
                );
            } else {
                // Any zoom other than 100% is smoothed once the wheel rests (while it turns,
                // the cheaper nearest-neighbor filter keeps up). The smoothed result is kept,
                // so later repaints only copy it.
                let zoom = self.zoom.get();
                let smooth = (zoom - 1.0).abs() > f64::EPSILON && self.smooth.get();
                cached = smooth && self.blit_cached(hdc, width, height);
                if !cached {
                    SetStretchBltMode(hdc, if smooth { HALFTONE } else { COLORONCOLOR });
                    if smooth {
                        let _ = SetBrushOrgEx(hdc, 0, 0, None);
                    }
                    let _ = StretchBlt(
                        hdc,
                        0,
                        0,
                        width,
                        height,
                        Some(self.pixels.dc),
                        0,
                        0,
                        image_width,
                        image_height,
                        SRCCOPY,
                    );
                }
            }
            // Keep exactly what the first smooth repaint at a zoom drew, so later repaints
            // show the same pixels. A partial repaint only redraws part of the window, so the
            // clip is lifted and the whole client is drawn smoothly before it is copied.
            if width != image_width
                && (self.zoom.get() - 1.0).abs() > f64::EPSILON
                && self.smooth.get()
                && !cached
                && usize::try_from(width).unwrap_or(0) * usize::try_from(height).unwrap_or(0) * 4
                    <= MAX_CACHE_BYTES
            {
                // SAFETY: the paint DC is valid until EndPaint; the clip is restored after.
                let saved = SaveDC(hdc);
                let _ = SelectClipRgn(hdc, None);
                SetStretchBltMode(hdc, HALFTONE);
                let _ = SetBrushOrgEx(hdc, 0, 0, None);
                let _ = StretchBlt(
                    hdc,
                    0,
                    0,
                    width,
                    height,
                    Some(self.pixels.dc),
                    0,
                    0,
                    image_width,
                    image_height,
                    SRCCOPY,
                );
                self.store_painted(hdc, width, height);
                if saved != 0 {
                    let _ = RestoreDC(hdc, saved);
                }
            }
            let _ = EndPaint(hwnd, &paint);
        }
    }

    fn show_menu(&self, hwnd: HWND, at: Option<(i32, i32)>) {
        (self.host.prepare_menu)();
        let (x, y) = at.unwrap_or_else(|| {
            let rect = Self::window_rect(hwnd);
            ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2)
        });
        // SAFETY: the menus are created, shown and destroyed inside this call.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let opacity = CreatePopupMenu().unwrap_or_default();
            for percent in OPACITY_CHOICES {
                let flags = if percent == self.opacity.get() {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                append(
                    opacity,
                    flags,
                    MENU_OPACITY_BASE + usize::from(percent),
                    &format!("{percent}%"),
                );
            }
            append(
                menu,
                MF_STRING,
                MENU_COPY,
                crate::i18n::text(crate::i18n::Msg::PinCopy),
            );
            append(
                menu,
                MF_STRING,
                MENU_SAVE,
                crate::i18n::text(crate::i18n::Msg::PinSave),
            );
            append(menu, MF_SEPARATOR, 0, "");
            let at_actual = (self.zoom.get() - 1.0).abs() < f64::EPSILON;
            let flags = if at_actual {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            append(
                menu,
                flags,
                MENU_ACTUAL_SIZE,
                crate::i18n::text(crate::i18n::Msg::PinActualSize),
            );
            if !opacity.is_invalid() {
                append(
                    menu,
                    MF_STRING | MF_POPUP,
                    opacity.0 as usize,
                    crate::i18n::text(crate::i18n::Msg::PinOpacity),
                );
            }
            append(menu, MF_SEPARATOR, 0, "");
            append(
                menu,
                MF_STRING,
                MENU_CLOSE,
                crate::i18n::text(crate::i18n::Msg::PinClose),
            );
            // The window must be in front or the menu will not close on an outside click.
            let _ = SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                x,
                y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            // Destroying the parent menu destroys the submenu attached to it.
            let _ = DestroyMenu(menu);
            chosen.0
        };
        if chosen > 0 {
            self.command(hwnd, usize::try_from(chosen).unwrap_or_default());
        }
    }
}

/// Appends an item; `text` is ignored for separators.
unsafe fn append(
    menu: HMENU,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    text: &str,
) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call, which copies it.
    let _ = unsafe { AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr())) };
}

fn point_from_lparam(lparam: LPARAM) -> Option<(i32, i32)> {
    let x = i32::from(lparam.0 as u16 as i16);
    let y = i32::from((lparam.0 >> 16) as u16 as i16);
    // Shift+F10 and the menu key send (-1, -1).
    (lparam.0 != -1).then_some((x, y))
}

unsafe extern "system" fn pin_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Messages that never need the state.
    match message {
        WM_CLOSE => {
            // SAFETY: `hwnd` is the window this procedure belongs to.
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            // SAFETY: the pointer was stored by `pin_frame` and is reclaimed exactly once.
            let state = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Pin;
            if !state.is_null() {
                // SAFETY: see above; nothing refers to the state after this message.
                drop(unsafe { Box::from_raw(state) });
            }
            PINS.with(|pins| {
                pins.borrow_mut()
                    .retain(|handle| *handle != hwnd.0 as isize)
            });
            // SAFETY: the default handler finishes the destruction.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_ERASEBKGND => return LRESULT(1),
        // Dragged onto a monitor with another scale: the pin keeps its pixel size (100% is one
        // image pixel per screen pixel), so the suggested rectangle is ignored.
        WM_DPICHANGED => return LRESULT(0),
        WM_NCHITTEST => return LRESULT(HTCAPTION as isize),
        WM_SETCURSOR => {
            // SAFETY: loading and setting a stock cursor.
            unsafe {
                if let Ok(cursor) = LoadCursorW(None, IDC_SIZEALL) {
                    SetCursor(Some(cursor));
                }
            }
            return LRESULT(1);
        }
        // Double-clicking the draggable surface closes the pin.
        WM_NCLBUTTONDBLCLK => {
            // SAFETY: posting to this window.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            return LRESULT(0);
        }
        _ => {}
    }

    // SAFETY: the pointer is set after creation and cleared in WM_NCDESTROY.
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Pin;
    if state.is_null() {
        // SAFETY: default handling for messages sent while the window is created.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: non-null, and only freed by WM_NCDESTROY, which never runs inside a handler.
    let pin = unsafe { &*state };
    match message {
        WM_PAINT => pin.paint(hwnd),
        WM_MOUSEWHEEL => pin.wheel(hwnd, wparam, lparam),
        WM_KEYDOWN => pin.key_down(hwnd, wparam.0 as u32),
        WM_COMMAND => pin.command(hwnd, wparam.0 & 0xffff),
        // The press is swallowed so Windows does not start its own caption-bar handling.
        WM_NCRBUTTONDOWN => {}
        WM_NCRBUTTONUP => {
            let mut cursor = POINT::default();
            // SAFETY: a writable output.
            let _ = unsafe { GetCursorPos(&mut cursor) };
            pin.show_menu(hwnd, Some((cursor.x, cursor.y)));
        }
        WM_CONTEXTMENU => pin.show_menu(hwnd, point_from_lparam(lparam)),
        WM_TIMER if wparam.0 == QUALITY_TIMER => {
            // SAFETY: a one-shot timer of this window.
            let _ = unsafe { KillTimer(Some(hwnd), QUALITY_TIMER) };
            pin.smooth.set(true);
            // SAFETY: repaint request for this window.
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
        WM_GETMINMAXINFO => {
            // The default limits are about the screen size, which would stop a pin
            // being zoomed past it.
            // SAFETY: for this message lparam points at a MINMAXINFO.
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize = POINT { x: 1, y: 1 };
            info.ptMaxTrackSize = POINT {
                x: MAX_WINDOW_SIDE,
                y: MAX_WINDOW_SIDE,
            };
            info.ptMaxSize = info.ptMaxTrackSize;
        }
        // SAFETY: default handling.
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use windows::Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        UI::WindowsAndMessaging::{
            DispatchMessageW, GetWindowLongPtrW, GetWindowRect, IsWindow, IsWindowVisible,
            PeekMessageW, SendMessageW, GWL_EXSTYLE, MSG, PM_REMOVE, WM_KEYDOWN, WM_MOUSEWHEEL,
            WM_NCLBUTTONDBLCLK, WS_EX_LAYERED, WS_EX_TOPMOST,
        },
    };

    use super::{
        bgrx_to_rgba, close_all, open_count, pin_frame, rgba_to_bgrx, view, PinAction, PinHost,
        MENU_ACTUAL_SIZE, MENU_COPY, MENU_OPACITY_BASE, MENU_SAVE,
    };
    use crate::frame::{Frame, PhysicalPoint};

    fn sample(width: u32, height: u32) -> Frame {
        let mut rgba = Vec::new();
        for index in 0..width * height {
            let value = u8::try_from(index % 251).unwrap_or(0);
            rgba.extend_from_slice(&[value, value.wrapping_add(7), value.wrapping_add(31), 255]);
        }
        Frame::new(PhysicalPoint::new(120, 80), width, height, rgba).expect("frame")
    }

    #[test]
    fn zoom_stays_within_the_limits_and_stops_at_100_percent() {
        let (lowest, highest) = view::zoom_limits(800, 600);
        assert!((lowest - 0.1).abs() < 1e-9);
        assert!((highest - 8.0).abs() < 1e-9);
        assert!((view::next_zoom(1.0, 100.0, 800, 600) - 8.0).abs() < 1e-9);
        assert!((view::next_zoom(1.0, 0.0001, 800, 600) - 0.1).abs() < 1e-9);
        // A step that lands near 100% from either side snaps to it.
        assert!((view::next_zoom(0.95, 1.1, 800, 600) - 1.0).abs() < f64::EPSILON);
        assert!((view::next_zoom(1.05, 0.9, 800, 600) - 1.0).abs() < f64::EPSILON);
        // A step that leaves 100% does not snap back.
        assert!(view::next_zoom(1.0, 1.1, 800, 600) > 1.05);
        // A tiny image can still be grabbed, and a huge one stays inside the window limit.
        let (lowest, _) = view::zoom_limits(20, 20);
        assert!(lowest >= 0.8);
        let (_, highest) = view::zoom_limits(8000, 4000);
        assert!((highest - 2.048).abs() < 1e-9);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_fixed() {
        // 400x300 window at (100, 50), cursor at (300, 200): image point (200, 150) of 400x300.
        let (x, y) = view::anchored_origin(100, 50, (400, 300), (800, 600), (300, 200));
        // The cursor is still 400x300 of 800x600 into the window.
        assert_eq!((300 - x, 200 - y), (400, 300));
        let (x, y) = view::anchored_origin(100, 50, (400, 300), (200, 150), (300, 200));
        assert_eq!((300 - x, 200 - y), (100, 75));
        // Zooming around the window's own corner keeps it put.
        assert_eq!(
            view::anchored_origin(100, 50, (400, 300), (800, 600), (100, 50)),
            (100, 50)
        );
    }

    #[test]
    fn window_size_follows_the_zoom() {
        assert_eq!(view::window_size(640, 480, 1.0), (640, 480));
        assert_eq!(view::window_size(640, 480, 0.5), (320, 240));
        assert_eq!(view::window_size(641, 481, 0.5), (321, 241));
        assert_eq!(view::window_size(640, 480, 100.0), (16_384, 16_384));
    }

    #[test]
    fn opacity_steps_stay_between_the_minimum_and_opaque() {
        assert_eq!(view::next_opacity(100, 1), 100);
        assert_eq!(view::next_opacity(100, -1), 95);
        assert_eq!(view::next_opacity(15, -5), 10);
        assert_eq!(view::next_opacity(50, 2), 60);
    }

    #[test]
    fn pixel_conversion_round_trips_and_forces_opaque_alpha() {
        let rgba = [1, 2, 3, 255, 10, 20, 30, 0];
        let mut bgrx = [0_u8; 8];
        rgba_to_bgrx(&rgba, &mut bgrx);
        assert_eq!(bgrx, [3, 2, 1, 255, 30, 20, 10, 255]);
        let mut back = [0_u8; 8];
        bgrx_to_rgba(&bgrx, &mut back);
        assert_eq!(back, [1, 2, 3, 255, 10, 20, 30, 255]);
    }

    fn pump() {
        let mut message = MSG::default();
        // SAFETY: standard message pump over this thread's queue.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: the message was filled in by PeekMessageW.
            unsafe { DispatchMessageW(&message) };
        }
    }

    fn rect(handle: isize) -> RECT {
        let mut rect = RECT::default();
        // SAFETY: a writable output for a live window.
        unsafe { GetWindowRect(HWND(handle as *mut _), &mut rect) }.expect("rect");
        rect
    }

    fn wheel(handle: isize, notches: i32, keys: usize, x: i32, y: i32) {
        let delta = (notches * 120) as i16 as u16 as usize;
        let position = (x as u16 as isize) | ((y as u16 as isize) << 16);
        // SAFETY: a message to a live window on this thread.
        unsafe {
            SendMessageW(
                HWND(handle as *mut _),
                WM_MOUSEWHEEL,
                Some(WPARAM((delta << 16) | keys)),
                Some(LPARAM(position)),
            )
        };
    }

    fn host(log: &Rc<RefCell<Vec<(PinAction, Frame)>>>) -> Rc<PinHost> {
        let log = Rc::clone(log);
        Rc::new(PinHost {
            on_action: Box::new(move |action, frame| log.borrow_mut().push((action, frame))),
            prepare_menu: Box::new(|| {}),
        })
    }

    /// One window test so the pins of different tests never share the thread's pin list.
    #[test]
    fn a_pin_appears_in_place_zooms_hands_back_its_image_and_closes() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let frame = sample(200, 100);
        let first = pin_frame(&frame, host(&log)).expect("pin");
        let second = pin_frame(&sample(64, 64), host(&log)).expect("second pin");
        assert_eq!(open_count(), 2, "several pins can be open");

        let window = HWND(first as *mut _);
        // SAFETY: queries on a live window.
        assert!(unsafe { IsWindowVisible(window) }.as_bool());
        let exstyle = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
        assert_ne!(exstyle & WS_EX_TOPMOST.0, 0, "always on top");
        let at = rect(first);
        assert_eq!((at.left, at.top), (120, 80), "same position as the capture");
        assert_eq!((at.right - at.left, at.bottom - at.top), (200, 100));

        // Wheel up zooms in around the cursor, which stays over the same image point.
        wheel(first, 3, 0, 220, 130);
        let zoomed = rect(first);
        let width = zoomed.right - zoomed.left;
        assert!(width > 240 && width < 300, "3 notches of 10%: {width}");
        let ratio = f64::from(width) / 200.0;
        let expected_left = 220.0 - (220.0 - 120.0) * ratio;
        assert!((f64::from(zoomed.left) - expected_left).abs() <= 1.0);

        // 100% from the menu command restores the captured size around the center.
        // SAFETY: a command message to a live window.
        unsafe {
            SendMessageW(
                window,
                0x0111,
                Some(WPARAM(MENU_ACTUAL_SIZE)),
                Some(LPARAM(0)),
            );
        }
        let restored = rect(first);
        assert_eq!(
            (
                restored.right - restored.left,
                restored.bottom - restored.top
            ),
            (200, 100)
        );

        // Ctrl+wheel changes the opacity instead, and turns the layered style on only then.
        assert_eq!(
            unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_LAYERED.0,
            0
        );
        wheel(first, -2, 0x0008, 220, 130);
        assert_ne!(
            unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_LAYERED.0,
            0
        );
        let still = rect(first);
        assert_eq!(still.right - still.left, 200, "Ctrl+wheel does not zoom");
        // SAFETY: a command message to a live window.
        unsafe {
            SendMessageW(
                window,
                0x0111,
                Some(WPARAM(MENU_OPACITY_BASE + 100)),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(
            unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_LAYERED.0,
            0
        );

        // Copy and Save hand the original image back, whatever the zoom is.
        wheel(first, 2, 0, 220, 130);
        // SAFETY: command messages to a live window.
        unsafe {
            SendMessageW(window, 0x0111, Some(WPARAM(MENU_COPY)), Some(LPARAM(0)));
            SendMessageW(window, 0x0111, Some(WPARAM(MENU_SAVE)), Some(LPARAM(0)));
        }
        {
            let log = log.borrow();
            assert_eq!(log.len(), 2);
            assert_eq!(log[0].0, PinAction::Copy);
            assert_eq!(log[1].0, PinAction::Save);
            assert_eq!(log[0].1, frame, "pixels and position are unchanged");
        }

        // Double-click closes; Esc closes; neither disturbs the other pin.
        // SAFETY: messages to live windows.
        unsafe {
            SendMessageW(window, WM_NCLBUTTONDBLCLK, Some(WPARAM(2)), Some(LPARAM(0)));
        }
        pump();
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
        assert_eq!(open_count(), 1);
        let other = HWND(second as *mut _);
        assert!(unsafe { IsWindow(Some(other)) }.as_bool());
        // SAFETY: a key message to a live window.
        unsafe {
            SendMessageW(other, WM_KEYDOWN, Some(WPARAM(0x1B)), Some(LPARAM(0)));
        }
        pump();
        assert!(!unsafe { IsWindow(Some(other)) }.as_bool());
        assert_eq!(open_count(), 0);

        let third = pin_frame(&sample(10, 10), host(&log)).expect("third");
        let fourth = pin_frame(&sample(10, 10), host(&log)).expect("fourth");
        assert_eq!(close_all(), 2);
        pump();
        assert_eq!(open_count(), 0);
        assert!(!unsafe { IsWindow(Some(HWND(third as *mut _))) }.as_bool());
        assert!(!unsafe { IsWindow(Some(HWND(fourth as *mut _))) }.as_bool());
    }
}
