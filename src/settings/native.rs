//! Native Win32 realization of a [layout](rustshot::layout) description:
//! control creation, message font, DPI scaling, and placement.

#![allow(unsafe_code)]

use std::{ffi::c_void, mem::size_of};

use anyhow::{Context as _, Result};
use rustshot::layout::{self, Item, Kind, Layout, Spec};
use windows::{
    core::{s, w, PCWSTR},
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            DeleteObject, GetDC, GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W,
            GetTextMetricsW, MonitorFromPoint, MonitorFromWindow, ReleaseDC, SelectObject,
            DEFAULT_GUI_FONT, HFONT, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            TEXTMETRICW,
        },
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::{
            Controls::SetScrollInfo,
            HiDpi::{
                AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi,
                SystemParametersInfoForDpi,
            },
            WindowsAndMessaging::{
                CreateWindowExW, GetClientRect, GetCursorPos, GetScrollInfo, GetWindowLongPtrW,
                MoveWindow, ScrollWindowEx, SendMessageW, SetWindowLongPtrW, SetWindowPos,
                GWL_EXSTYLE, GWL_STYLE, HMENU, NONCLIENTMETRICSW, SB_VERT, SCROLLINFO, SIF_PAGE,
                SIF_POS, SIF_RANGE, SIF_TRACKPOS, SM_CXVSCROLL, SPI_GETNONCLIENTMETRICS,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SW_ERASE, SW_INVALIDATE,
                SW_SCROLLCHILDREN, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT,
            },
        },
    },
};

const WS_POPUP: u32 = 0x8000_0000;
const WS_CAPTION: u32 = 0x00c0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_GROUP: u32 = 0x0002_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
const DS_MODALFRAME: u32 = 0x80;
const BS_PUSHBUTTON: u32 = 0x0;
const BS_DEFPUSHBUTTON: u32 = 0x1;
const BS_AUTOCHECKBOX: u32 = 0x3;
const BS_NOTIFY: u32 = 0x4000;
const BS_GROUPBOX: u32 = 0x7;
const ES_AUTOHSCROLL: u32 = 0x80;
const ES_READONLY: u32 = 0x800;
const ES_NUMBER: u32 = 0x2000;
const CBS_DROPDOWNLIST: u32 = 0x3;
const SS_NOPREFIX: u32 = 0x80;
const CB_SETITEMHEIGHT: u32 = 0x0153;
const SB_LINEUP: u32 = 0;
const SB_LINEDOWN: u32 = 1;
const SB_PAGEUP: u32 = 2;
const SB_PAGEDOWN: u32 = 3;
const SB_THUMBPOSITION: u32 = 4;
const SB_THUMBTRACK: u32 = 5;
const SB_TOP: u32 = 6;
const SB_BOTTOM: u32 = 7;

/// Height of the drop-down list of a combo box, in dialog units.
const COMBO_LIST_HEIGHT: i32 = 90;
/// Space the visual-styles combo box adds around its selection field, in pixels.
const COMBO_FIELD_CHROME: i32 = 6;
const FALLBACK_DPI: u32 = 96;

/// Builds an empty, DWORD-aligned dialog template. Controls are added at
/// runtime so their geometry can follow the font and monitor DPI.
#[must_use]
pub fn dialog_template(title: &str) -> Vec<u32> {
    let mut words: Vec<u16> = Vec::new();
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | DS_MODALFRAME;
    for value in [style, WS_EX_APPWINDOW] {
        words.push((value & 0xffff) as u16);
        words.push((value >> 16) as u16);
    }
    // Item count, x, y, cx, cy, menu, window class.
    words.extend([0, 0, 0, 0, 0, 0, 0]);
    words.extend(title.encode_utf16());
    words.push(0);
    if words.len() % 2 == 1 {
        words.push(0);
    }
    words
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u32::from(pair[0]) | (u32::from(pair[1]) << 16))
        .collect()
}

/// Pixel size of one dialog unit pair, derived from the current font.
#[derive(Clone, Copy)]
struct Units {
    base_x: i32,
    base_y: i32,
}

impl Units {
    fn x(self, dlu: i32) -> i32 {
        layout::to_pixels(dlu, self.base_x, 4)
    }

    fn y(self, dlu: i32) -> i32 {
        layout::to_pixels(dlu, self.base_y, 8)
    }
}

/// Owns the controls built from a [Layout] and keeps them scaled.
pub struct DialogFrame {
    layout: Layout,
    controls: Vec<HWND>,
    font: Option<HFONT>,
    units: Option<Units>,
    /// Total layout height and visible client height in pixels. The dialog
    /// scrolls vertically only when the first is larger than the second.
    content_px: i32,
    page_px: i32,
    scroll_y: i32,
}

impl DialogFrame {
    #[must_use]
    pub fn new(spec: &Spec) -> Self {
        Self {
            layout: layout::compute(spec),
            controls: Vec::new(),
            font: None,
            units: None,
            content_px: 0,
            page_px: 0,
            scroll_y: 0,
        }
    }

    /// Whether every control exists, so DPI changes can be applied.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        !self.controls.is_empty() && self.controls.len() == self.layout.items.len()
    }

    /// Creates every control in tab order. Sizes are applied by [Self::place_initially].
    ///
    /// # Safety
    /// `dialog` must be the live dialog window.
    pub unsafe fn create(&mut self, dialog: HWND) -> Result<()> {
        // SAFETY: a null module name returns this executable's module.
        let module = unsafe { GetModuleHandleW(None) }.context("could not locate this program")?;
        for item in &self.layout.items {
            let (class, text, style, ex_style, id) = match item {
                Item::Frame { title, .. } => (
                    "BUTTON",
                    *title,
                    WS_CHILD | WS_VISIBLE | BS_GROUPBOX | WS_GROUP,
                    0,
                    0,
                ),
                Item::Control(placed) => {
                    let cell = placed.cell;
                    let base = WS_CHILD | WS_VISIBLE;
                    match cell.kind {
                        Kind::Label => ("STATIC", cell.text, base, 0, cell.id),
                        Kind::Hint(_) => ("STATIC", cell.text, base | SS_NOPREFIX, 0, cell.id),
                        Kind::Edit(style) => {
                            let flavour = match style {
                                layout::EditStyle::Normal => 0,
                                layout::EditStyle::Number => ES_NUMBER,
                                layout::EditStyle::ReadOnly => ES_READONLY,
                            };
                            (
                                "EDIT",
                                cell.text,
                                base | WS_TABSTOP | ES_AUTOHSCROLL | flavour,
                                WS_EX_CLIENTEDGE,
                                cell.id,
                            )
                        }
                        Kind::Combo => (
                            "COMBOBOX",
                            cell.text,
                            base | WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST,
                            0,
                            cell.id,
                        ),
                        Kind::Check => (
                            "BUTTON",
                            cell.text,
                            base | WS_TABSTOP | BS_AUTOCHECKBOX | BS_NOTIFY,
                            0,
                            cell.id,
                        ),
                        Kind::Button => (
                            "BUTTON",
                            cell.text,
                            base | WS_TABSTOP | BS_PUSHBUTTON | BS_NOTIFY,
                            0,
                            cell.id,
                        ),
                        Kind::DefaultButton => (
                            "BUTTON",
                            cell.text,
                            base | WS_TABSTOP | BS_DEFPUSHBUTTON | BS_NOTIFY,
                            0,
                            cell.id,
                        ),
                        Kind::Spacer => continue,
                    }
                }
            };
            let class = wide(class);
            let text = wide(text);
            // SAFETY: both strings are NUL-terminated and outlive the call; the
            // parent is the live dialog.
            let control = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(ex_style),
                    PCWSTR(class.as_ptr()),
                    PCWSTR(text.as_ptr()),
                    WINDOW_STYLE(style),
                    0,
                    0,
                    0,
                    0,
                    Some(dialog),
                    Some(HMENU(id as isize as *mut c_void)),
                    Some(HINSTANCE(module.0)),
                    None,
                )
            }
            .context("Windows could not create a settings control")?;
            self.controls.push(control);
        }
        Ok(())
    }

    /// Moves the dialog to the monitor under the cursor, scales it for that
    /// monitor, and centers it in the work area.
    ///
    /// # Safety
    /// `dialog` must be the live dialog window.
    pub unsafe fn place_initially(&mut self, dialog: HWND) -> Result<()> {
        opt_out_of_system_dialog_scaling(dialog);
        let work = cursor_work_area();
        // Touch the target monitor first so the window reports that monitor's DPI.
        // SAFETY: plain window positioning of the live dialog.
        let _ = unsafe {
            SetWindowPos(
                dialog,
                None,
                work.left,
                work.top,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        // SAFETY: the dialog handle is valid.
        let dpi = match unsafe { GetDpiForWindow(dialog) } {
            0 => FALLBACK_DPI,
            dpi => dpi,
        };
        let (width, height) = unsafe { self.apply(dialog, dpi, None)? };
        let x = work.left + ((work.right - work.left - width) / 2).max(0);
        let y = work.top + ((work.bottom - work.top - height) / 2).max(0);
        // SAFETY: plain window positioning of the live dialog.
        let _ = unsafe {
            SetWindowPos(
                dialog,
                None,
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        Ok(())
    }

    /// Rescales for a new DPI and moves to the system-suggested position.
    ///
    /// # Safety
    /// `dialog` must be the live dialog window.
    pub unsafe fn dpi_changed(&mut self, dialog: HWND, dpi: u32, suggested: RECT) -> Result<()> {
        unsafe { self.apply(dialog, dpi.max(1), Some((suggested.left, suggested.top))) }?;
        Ok(())
    }

    /// Whether the content is taller than the window, so it scrolls.
    fn scrollable(&self) -> bool {
        self.content_px > self.page_px
    }

    /// Handles a WM_VSCROLL request code from the scroll bar.
    ///
    /// # Safety
    /// `dialog` must be the live dialog window.
    pub unsafe fn scroll_command(&mut self, dialog: HWND, code: u32) {
        let Some(units) = self.units else { return };
        if !self.scrollable() {
            return;
        }
        let line = units.y(14);
        let target = match code {
            SB_LINEUP => self.scroll_y - line,
            SB_LINEDOWN => self.scroll_y + line,
            SB_PAGEUP => self.scroll_y - self.page_px + line,
            SB_PAGEDOWN => self.scroll_y + self.page_px - line,
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                let mut info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                let _ = unsafe { GetScrollInfo(dialog, SB_VERT, &raw mut info) };
                info.nTrackPos
            }
            SB_TOP => 0,
            SB_BOTTOM => self.content_px,
            _ => return,
        };
        unsafe { self.scroll_to(dialog, target) };
    }

    /// Scrolls for a mouse wheel notch count (120 per notch, positive = up).
    ///
    /// # Safety
    /// `dialog` must be the live dialog window.
    pub unsafe fn scroll_wheel(&mut self, dialog: HWND, delta: i16) -> bool {
        let Some(units) = self.units else {
            return false;
        };
        if !self.scrollable() {
            return false;
        }
        let step = i32::from(delta) * units.y(14) * 3 / 120;
        unsafe { self.scroll_to(dialog, self.scroll_y - step) };
        true
    }

    /// Scrolls just enough to show `control`, for keyboard navigation.
    ///
    /// # Safety
    /// `dialog` must be the live dialog window.
    pub unsafe fn ensure_visible(&mut self, dialog: HWND, control: HWND) {
        let Some(units) = self.units else { return };
        if !self.scrollable() {
            return;
        }
        let Some(index) = self
            .controls
            .iter()
            .position(|candidate| *candidate == control)
        else {
            return;
        };
        let rect = self.layout.items[index].rect();
        let margin = units.y(4);
        let top = units.y(rect.y) - self.scroll_y;
        let bottom = units.y(rect.bottom()) - self.scroll_y;
        if top < 0 {
            unsafe { self.scroll_to(dialog, self.scroll_y + top - margin) };
        } else if bottom > self.page_px {
            unsafe { self.scroll_to(dialog, self.scroll_y + bottom - self.page_px + margin) };
        }
    }

    unsafe fn scroll_to(&mut self, dialog: HWND, target: i32) {
        let target = target.clamp(0, (self.content_px - self.page_px).max(0));
        let delta = self.scroll_y - target;
        if delta == 0 {
            return;
        }
        self.scroll_y = target;
        let _ = unsafe {
            ScrollWindowEx(
                dialog,
                0,
                delta,
                None,
                None,
                None,
                None,
                SW_SCROLLCHILDREN | SW_INVALIDATE | SW_ERASE,
            )
        };
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_POS,
            nPos: target,
            ..Default::default()
        };
        let _ = unsafe { SetScrollInfo(dialog, SB_VERT, &raw const info, true) };
    }

    /// Releases the font. Call once after the dialog closes.
    pub fn release(&mut self) {
        if let Some(font) = self.font.take() {
            // SAFETY: the font was created by this frame and no window uses it anymore.
            let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
        }
    }

    /// Applies font, geometry, and window size for `dpi`. Returns the outer size.
    unsafe fn apply(
        &mut self,
        dialog: HWND,
        dpi: u32,
        position: Option<(i32, i32)>,
    ) -> Result<(i32, i32)> {
        let font = create_message_font(dpi);
        let units = unsafe { measure_units(dialog, font) };
        let font_handle = WPARAM(font.0 as usize);
        let _ = unsafe { SendMessageW(dialog, WM_SETFONT, Some(font_handle), Some(LPARAM(0))) };
        for (item, control) in self.layout.items.iter().zip(&self.controls) {
            let rect = item.rect();
            let left = units.x(rect.x);
            let top = units.y(rect.y);
            let right = units.x(rect.right());
            let mut bottom = units.y(rect.bottom());
            let is_combo = matches!(item, Item::Control(placed) if placed.cell.kind == Kind::Combo);
            if is_combo {
                bottom = top + units.y(rect.h + COMBO_LIST_HEIGHT);
            }
            let _ =
                unsafe { SendMessageW(*control, WM_SETFONT, Some(font_handle), Some(LPARAM(0))) };
            // SAFETY: the control belongs to the live dialog.
            let _ = unsafe { MoveWindow(*control, left, top, right - left, bottom - top, true) };
            if is_combo {
                // Make the closed combo as tall as the text fields beside it.
                let field = (units.y(rect.h) - COMBO_FIELD_CHROME).max(1);
                let _ = unsafe {
                    SendMessageW(
                        *control,
                        CB_SETITEMHEIGHT,
                        Some(WPARAM(usize::MAX)),
                        Some(LPARAM(field as isize)),
                    )
                };
            }
        }
        if let Some(old) = self.font.replace(font) {
            // SAFETY: every window now uses the new font.
            let _ = unsafe { DeleteObject(HGDIOBJ(old.0)) };
        }

        self.units = Some(units);
        let content_w = units.x(self.layout.width);
        let content_h = units.y(self.layout.height);
        let work = work_area_of(dialog);
        let max_w = (work.right - work.left).max(1);
        let max_h = (work.bottom - work.top).max(1);
        // SAFETY: reads the live dialog's window styles.
        let base_style = (unsafe { GetWindowLongPtrW(dialog, GWL_STYLE) } as u32) & !WS_VSCROLL;
        let ex_style = unsafe { GetWindowLongPtrW(dialog, GWL_EXSTYLE) } as u32;
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: content_w,
            bottom: content_h,
        };
        let _ = unsafe {
            AdjustWindowRectExForDpi(
                &raw mut frame,
                WINDOW_STYLE(base_style),
                false,
                WINDOW_EX_STYLE(ex_style),
                dpi,
            )
        };
        let mut width = frame.right - frame.left;
        let mut height = frame.bottom - frame.top;
        // Large text or a small screen: keep the dialog inside the work area
        // and let the content scroll instead of cutting buttons off.
        let scrollable = height > max_h;
        let mut style = base_style;
        if scrollable {
            style |= WS_VSCROLL;
            width += unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
            height = max_h;
        }
        width = width.min(max_w);
        unsafe { SetWindowLongPtrW(dialog, GWL_STYLE, style as isize) };
        let (x, y) = position.unwrap_or((0, 0));
        let _ = unsafe {
            SetWindowPos(
                dialog,
                None,
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        };
        self.scroll_y = 0;
        self.content_px = content_h;
        self.page_px = content_h;
        if scrollable {
            let mut client = RECT::default();
            let _ = unsafe { GetClientRect(dialog, &raw mut client) };
            self.page_px = client.bottom.max(1);
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                nMin: 0,
                nMax: content_h - 1,
                nPage: self.page_px as u32,
                nPos: 0,
                nTrackPos: 0,
            };
            let _ = unsafe { SetScrollInfo(dialog, SB_VERT, &raw const info, true) };
        }
        Ok((width, height))
    }
}

/// Work area of the monitor under the cursor, or a 1080p fallback.
fn cursor_work_area() -> RECT {
    let mut point = POINT::default();
    // SAFETY: reads the cursor position into a local.
    let _ = unsafe { GetCursorPos(&raw mut point) };
    // SAFETY: the monitor handle comes straight from Windows.
    work_area(unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) })
}

/// Work area of the monitor the dialog is on.
fn work_area_of(dialog: HWND) -> RECT {
    // SAFETY: the monitor handle comes straight from Windows.
    work_area(unsafe { MonitorFromWindow(dialog, MONITOR_DEFAULTTONEAREST) })
}

fn work_area(monitor: HMONITOR) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: cbSize is set and the struct is valid for writes.
    if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }
}

/// The system message font for `dpi`, falling back to the stock GUI font.
fn create_message_font(dpi: u32) -> HFONT {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: cbSize matches the buffer passed in.
    let loaded = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&raw mut metrics).cast::<c_void>()),
            0,
            dpi,
        )
    }
    .is_ok();
    if loaded {
        // SAFETY: lfMessageFont was filled by Windows.
        let font =
            unsafe { windows::Win32::Graphics::Gdi::CreateFontIndirectW(&metrics.lfMessageFont) };
        if !font.is_invalid() {
            return font;
        }
    }
    // SAFETY: stock objects need no cleanup.
    HFONT(unsafe { GetStockObject(DEFAULT_GUI_FONT) }.0)
}

/// Measures dialog base units for `font` the way `GetDialogBaseUnits` does for the system font.
unsafe fn measure_units(window: HWND, font: HFONT) -> Units {
    let alphabet: Vec<u16> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"
        .encode_utf16()
        .collect();
    // SAFETY: the DC is released before returning and the font stays selected only meanwhile.
    let dc = unsafe { GetDC(Some(window)) };
    let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    let mut metrics = TEXTMETRICW::default();
    let mut extent = SIZE::default();
    let _ = unsafe { GetTextMetricsW(dc, &raw mut metrics) };
    let _ = unsafe { GetTextExtentPoint32W(dc, &alphabet, &raw mut extent) };
    unsafe { SelectObject(dc, previous) };
    unsafe { ReleaseDC(Some(window), dc) };
    Units {
        base_x: ((extent.cx / 26 + 1) / 2).max(1),
        base_y: metrics.tmHeight.max(1),
    }
}

/// Asks Windows not to rescale this dialog itself, because it lays itself out
/// again on every DPI change. Absent before Windows 10 1703.
fn opt_out_of_system_dialog_scaling(dialog: HWND) {
    type SetBehavior = unsafe extern "system" fn(HWND, u32, u32) -> i32;
    // SAFETY: user32 is always loaded; the signature matches the documented API.
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return;
        };
        if let Some(function) = GetProcAddress(user32, s!("SetDialogDpiChangeBehavior")) {
            let function: SetBehavior = std::mem::transmute(function);
            // DDC_DISABLE_ALL for both mask and value.
            let _ = function(dialog, 1, 1);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::dialog_template;

    #[test]
    fn template_is_dword_aligned_and_titled() {
        let words = dialog_template("RustShot Settings");
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert_eq!(bytes.len() % 4, 0);
        // Style, extended style, then 7 zero words before the title.
        let title: Vec<u16> = bytes[8 + 14..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        assert_eq!(String::from_utf16(&title).unwrap(), "RustShot Settings");
    }
}
