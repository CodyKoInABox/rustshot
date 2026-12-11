//! Windows app theme: dark mode for the Settings dialog and the tray menu.
//!
//! The choice of look is made by the pure [resolve]; everything else is thin glue over
//! documented and semi-documented Windows calls, each of which fails soft: if a call or an
//! export is missing the window simply keeps the standard look. Nothing here runs unless
//! Settings opens or the tray menu is shown, and the standard (light) look touches nothing.

#![allow(unsafe_code)]

use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicI32, Ordering},
        OnceLock,
    },
};

use windows::{
    core::{w, BOOL, PCSTR, PCWSTR},
    Win32::{
        Foundation::{COLORREF, ERROR_SUCCESS, HMODULE, HWND, LPARAM, RECT},
        Graphics::{
            Dwm::DwmSetWindowAttribute,
            Gdi::{
                CreateSolidBrush, DeleteObject, RedrawWindow, SetBkColor, SetTextColor, HBRUSH,
                HDC, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
            },
        },
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW},
            Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
            SystemInformation::OSVERSIONINFOW,
        },
        UI::{
            Controls::SetWindowTheme,
            WindowsAndMessaging::{
                EnumChildWindows, GetClassNameW, GetWindowLongPtrW, SystemParametersInfoW,
                GWL_STYLE, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
                WM_CTLCOLORDLG, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
            },
        },
    },
};

use crate::config::ThemeMode;

/// First Windows 10 build (1809) with a dark mode for classic controls and menus.
pub const MIN_DARK_BUILD: u32 = 17_763;
/// First build (1903) with SetPreferredAppMode, which can also force light.
const SET_PREFERRED_APP_MODE_BUILD: u32 = 18_362;

/// The look a window actually gets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Appearance {
    /// Untouched system look: light, or whatever a high-contrast theme says.
    Standard,
    Dark,
}

/// Chooses the look from the setting and the state of the system.
///
/// High contrast always wins and keeps the system colours. Windows before 1809 have no dark
/// mode for classic controls, so they stay standard.
#[must_use]
pub const fn resolve(
    mode: ThemeMode,
    system_prefers_dark: bool,
    high_contrast: bool,
    build: u32,
) -> Appearance {
    if high_contrast || build < MIN_DARK_BUILD {
        return Appearance::Standard;
    }
    match mode {
        ThemeMode::Light => Appearance::Standard,
        ThemeMode::Dark => Appearance::Dark,
        ThemeMode::System => {
            if system_prefers_dark {
                Appearance::Dark
            } else {
                Appearance::Standard
            }
        }
    }
}

/// Resolves [resolve] against the live system.
#[must_use]
pub fn appearance(mode: ThemeMode) -> Appearance {
    resolve(
        mode,
        system_prefers_dark(),
        high_contrast_active(),
        windows_build(),
    )
}

/// Whether a WM_SETTINGCHANGE broadcast announces a new colour theme: its parameter is the
/// string "ImmersiveColorSet". The slice is the NUL-terminated text the message points to.
#[must_use]
pub fn is_immersive_color_change(text: &[u16]) -> bool {
    let end = text
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end]) == "ImmersiveColorSet"
}

/// Reads the NUL-terminated string a WM_SETTINGCHANGE LPARAM may point to.
///
/// # Safety
/// An LPARAM that is not zero must point to a NUL-terminated UTF-16 string, as Windows
/// guarantees for WM_SETTINGCHANGE.
#[must_use]
pub unsafe fn is_immersive_color_change_message(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    let pointer = lparam.0 as *const u16;
    // "ImmersiveColorSet" is 17 units. Reading up to 19 covers any string that could match
    // (and one longer, which then differs); a shorter string stops at its own NUL.
    let mut buffer = [0_u16; 20];
    for (index, slot) in buffer.iter_mut().enumerate() {
        // SAFETY: the string is NUL-terminated and reading stops at the first NUL below.
        let unit = unsafe { *pointer.add(index) };
        *slot = unit;
        if unit == 0 {
            break;
        }
    }
    buffer[19] = 0;
    is_immersive_color_change(&buffer)
}

/// The Windows "app mode" setting; false when the value is missing (light is the default).
#[must_use]
pub fn system_prefers_dark() -> bool {
    let mut data = 1_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the key and value names are static, and data/size describe a DWORD buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast::<c_void>()),
            Some(&raw mut size),
        )
    };
    status == ERROR_SUCCESS && data == 0
}

#[repr(C)]
struct HighContrastW {
    size: u32,
    flags: u32,
    default_scheme: *mut u16,
}

/// Whether a high-contrast theme is active (SPI_GETHIGHCONTRAST, HCF_HIGHCONTRASTON).
#[must_use]
pub fn high_contrast_active() -> bool {
    const SPI_GETHIGHCONTRAST: u32 = 0x0042;
    const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;
    let mut contrast = HighContrastW {
        size: size_of::<HighContrastW>() as u32,
        flags: 0,
        default_scheme: std::ptr::null_mut(),
    };
    // SAFETY: the structure matches HIGHCONTRASTW and its size is passed in both places.
    let result = unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETHIGHCONTRAST),
            contrast.size,
            Some((&raw mut contrast).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.is_ok() && contrast.flags & HCF_HIGHCONTRASTON != 0
}

/// The Windows build number, read once through RtlGetVersion (GetVersionEx lies without a
/// manifest). Zero when it cannot be read, which keeps the standard look.
#[must_use]
pub fn windows_build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
        // SAFETY: ntdll is always loaded; the export has the declared signature.
        unsafe {
            let Ok(ntdll) = GetModuleHandleW(w!("ntdll.dll")) else {
                return 0;
            };
            let Some(function) = GetProcAddress(ntdll, PCSTR(c"RtlGetVersion".as_ptr().cast()))
            else {
                return 0;
            };
            let function: RtlGetVersion = std::mem::transmute(function);
            let mut info = OSVERSIONINFOW {
                dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            if function(&raw mut info) == 0 {
                info.dwBuildNumber
            } else {
                0
            }
        }
    })
}

/// Colours of the dark look (COLORREF is 0x00BBGGRR).
const DARK_BACKGROUND: COLORREF = COLORREF(0x0020_2020);
const DARK_FIELD: COLORREF = COLORREF(0x002b_2b2b);
const DARK_TEXT: COLORREF = COLORREF(0x00f0_f0f0);

/// Text colour for warnings: dark red on light, a lighter red on dark.
#[must_use]
pub const fn warning_color(appearance: Appearance) -> COLORREF {
    match appearance {
        Appearance::Standard => COLORREF(0x0020_20b0),
        Appearance::Dark => COLORREF(0x0080_80ff),
    }
}

/// The theme state of one dialog: the current look and the brushes the dark look needs.
pub struct DialogTheme {
    appearance: Appearance,
    background: HBRUSH,
    field: HBRUSH,
}

impl Default for DialogTheme {
    fn default() -> Self {
        Self {
            appearance: Appearance::Standard,
            background: HBRUSH::default(),
            field: HBRUSH::default(),
        }
    }
}

impl DialogTheme {
    #[must_use]
    pub fn appearance(&self) -> Appearance {
        self.appearance
    }

    /// Moves the dialog and its controls to a new look. Does nothing when the look is
    /// unchanged, so the standard look costs one comparison.
    ///
    /// # Safety
    /// `dialog` must be a live window.
    pub unsafe fn apply(&mut self, dialog: HWND, appearance: Appearance) {
        if appearance == self.appearance {
            return;
        }
        self.appearance = appearance;
        let dark = appearance == Appearance::Dark;
        if dark && self.background.is_invalid() {
            // SAFETY: plain GDI object creation; freed in Drop.
            unsafe {
                self.background = CreateSolidBrush(DARK_BACKGROUND);
                self.field = CreateSolidBrush(DARK_FIELD);
            }
        }
        // SAFETY: the caller guarantees the window is live; the callback only reads it.
        unsafe {
            set_title_bar_dark(dialog, dark);
            theme_control(
                dialog,
                if dark {
                    Some(w!("DarkMode_Explorer"))
                } else {
                    None
                },
            );
            let _ = EnumChildWindows(Some(dialog), Some(theme_child), LPARAM(isize::from(dark)));
            let _ = RedrawWindow(
                Some(dialog),
                None::<*const RECT>,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
    }

    /// Answers a WM_CTLCOLOR* message for the dark look: sets the text and background colours
    /// on the device context and returns the brush. None means "use the default", which is
    /// always the case for the standard look.
    ///
    /// # Safety
    /// `control` must be the window the message came from.
    #[must_use]
    pub unsafe fn control_colors(&self, message: u32, dc: HDC, control: HWND) -> Option<isize> {
        if self.appearance != Appearance::Dark {
            return None;
        }
        let field = match message {
            WM_CTLCOLORDLG => false,
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => true,
            // Read-only edits report as statics; they should look like fields.
            // SAFETY: forwarded from the caller's guarantee.
            WM_CTLCOLORSTATIC => unsafe { class_name(control) == "Edit" },
            _ => return None,
        };
        let (background, brush) = if field {
            (DARK_FIELD, self.field)
        } else {
            (DARK_BACKGROUND, self.background)
        };
        // SAFETY: the DC belongs to the message being answered.
        unsafe {
            SetTextColor(dc, DARK_TEXT);
            SetBkColor(dc, background);
        }
        Some(brush.0 as isize)
    }
}

impl Drop for DialogTheme {
    fn drop(&mut self) {
        for brush in [self.background, self.field] {
            if !brush.is_invalid() {
                // SAFETY: the brushes were created here and are not selected anywhere.
                let _ = unsafe { DeleteObject(brush.into()) };
            }
        }
    }
}

/// DWMWA_USE_IMMERSIVE_DARK_MODE: 20 from Windows 10 2004, 19 in 1809 to 1909.
unsafe fn set_title_bar_dark(window: HWND, dark: bool) {
    let value = BOOL::from(dark);
    for attribute in [20_i32, 19] {
        // SAFETY: the value is a BOOL as the attribute requires.
        let result = unsafe {
            DwmSetWindowAttribute(
                window,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(attribute),
                (&raw const value).cast::<c_void>(),
                size_of::<BOOL>() as u32,
            )
        };
        if result.is_ok() {
            break;
        }
    }
}

unsafe fn theme_control(window: HWND, name: Option<PCWSTR>) {
    // Passing no name for both restores the default theme of the control.
    // SAFETY: both strings are static or null.
    let _ = unsafe { SetWindowTheme(window, name.unwrap_or(PCWSTR::null()), PCWSTR::null()) };
}

unsafe fn class_name(window: HWND) -> String {
    let mut buffer = [0_u16; 32];
    // SAFETY: the buffer is valid for its length.
    let length = unsafe { GetClassNameW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

/// Per-control theme: the dark explorer theme for push buttons, dark field themes for edits
/// and combo boxes, and the classic look for check boxes and group boxes, whose themed text
/// ignores the colours we set.
unsafe extern "system" fn theme_child(window: HWND, lparam: LPARAM) -> BOOL {
    const BS_TYPEMASK: isize = 0x0f;
    const BS_PUSHBUTTON: isize = 0;
    const BS_DEFPUSHBUTTON: isize = 1;
    let dark = lparam.0 != 0;
    // SAFETY: plain queries and theme calls on a live child window.
    unsafe {
        // (theme name, theme class); an empty pair turns visual styles off for the control.
        let theme = match class_name(window).as_str() {
            "Button" => {
                let kind = GetWindowLongPtrW(window, GWL_STYLE) & BS_TYPEMASK;
                if kind == BS_PUSHBUTTON || kind == BS_DEFPUSHBUTTON {
                    Some((w!("DarkMode_Explorer"), PCWSTR::null()))
                } else {
                    Some((w!(""), w!("")))
                }
            }
            "Edit" | "ComboBox" => Some((w!("DarkMode_CFD"), PCWSTR::null())),
            _ => None,
        };
        match theme {
            Some((name, class)) if dark => {
                let _ = SetWindowTheme(window, name, class);
            }
            Some(_) => theme_control(window, None),
            None => {}
        }
    }
    true.into()
}

/// Makes the tray menu follow the theme setting (uxtheme ordinals 135 and 136, undocumented
/// but stable since Windows 10 1809). Cheap to call before every menu: it only acts when
/// the setting or the system theme changed since the last call, and does nothing where the
/// exports are missing.
pub fn update_menu_theme(mode: ThemeMode) {
    static APPLIED: AtomicI32 = AtomicI32::new(-1);
    let build = windows_build();
    if build < MIN_DARK_BUILD {
        return;
    }
    let preferred: i32 = if high_contrast_active() {
        0
    } else {
        match mode {
            ThemeMode::System => 1,
            ThemeMode::Dark => 2,
            ThemeMode::Light => 3,
        }
    };
    // The system theme is part of the key so a change while System is selected is flushed.
    let key = preferred * 2 + i32::from(system_prefers_dark());
    if APPLIED.swap(key, Ordering::Relaxed) == key {
        return;
    }
    // SAFETY: the ordinals are looked up at runtime and only called with the documented-by-use
    // signatures; a missing export is skipped.
    unsafe {
        let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        if build >= SET_PREFERRED_APP_MODE_BUILD {
            if let Some(function) = ordinal(uxtheme, 135) {
                let function: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(function);
                function(preferred);
            }
        } else if let Some(function) = ordinal(uxtheme, 135) {
            // 1809 only has AllowDarkModeForApp(BOOL) at this ordinal.
            let function: unsafe extern "system" fn(BOOL) -> BOOL = std::mem::transmute(function);
            let _ = function(BOOL::from(preferred == 1 || preferred == 2));
        }
        if let Some(function) = ordinal(uxtheme, 136) {
            let function: unsafe extern "system" fn() = std::mem::transmute(function);
            function();
        }
    }
}

unsafe fn ordinal(module: HMODULE, number: usize) -> Option<unsafe extern "system" fn() -> isize> {
    // A pointer-sized integer in the name argument selects an export by ordinal.
    // SAFETY: GetProcAddress accepts ordinals this way.
    unsafe { GetProcAddress(module, PCSTR(number as *const u8)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODERN: u32 = 22_631;

    #[test]
    fn follows_the_system_unless_a_mode_is_forced() {
        assert_eq!(
            resolve(ThemeMode::System, true, false, MODERN),
            Appearance::Dark
        );
        assert_eq!(
            resolve(ThemeMode::System, false, false, MODERN),
            Appearance::Standard
        );
        assert_eq!(
            resolve(ThemeMode::Dark, false, false, MODERN),
            Appearance::Dark
        );
        assert_eq!(
            resolve(ThemeMode::Light, true, false, MODERN),
            Appearance::Standard
        );
    }

    #[test]
    fn high_contrast_always_keeps_the_system_colours() {
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            assert_eq!(resolve(mode, true, true, MODERN), Appearance::Standard);
        }
    }

    #[test]
    fn windows_without_a_classic_control_dark_mode_stay_standard() {
        assert_eq!(
            resolve(ThemeMode::Dark, true, false, 14_393),
            Appearance::Standard
        );
        assert_eq!(
            resolve(ThemeMode::Dark, true, false, 0),
            Appearance::Standard
        );
        assert_eq!(
            resolve(ThemeMode::Dark, true, false, MIN_DARK_BUILD),
            Appearance::Dark
        );
    }

    #[test]
    fn only_the_immersive_colour_set_broadcast_counts_as_a_theme_change() {
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
        assert!(is_immersive_color_change(&wide("ImmersiveColorSet")));
        assert!(!is_immersive_color_change(&wide("Environment")));
        assert!(!is_immersive_color_change(&wide("")));
        assert!(!is_immersive_color_change(&wide("ImmersiveColorSetX")));
        let text = wide("ImmersiveColorSet");
        // SAFETY: the vector is a NUL-terminated UTF-16 string.
        unsafe {
            assert!(is_immersive_color_change_message(LPARAM(
                text.as_ptr() as isize
            )));
            assert!(!is_immersive_color_change_message(LPARAM(0)));
        }
    }

    #[test]
    fn updating_the_menu_theme_is_harmless_whatever_the_exports_do() {
        // Looks up uxtheme ordinals 135/136 for real; an absent or odd export must not crash.
        for mode in [
            ThemeMode::Dark,
            ThemeMode::Light,
            ThemeMode::System,
            ThemeMode::System,
        ] {
            update_menu_theme(mode);
        }
    }

    #[test]
    fn the_live_system_can_be_queried() {
        // Values depend on the machine; the calls must simply work and agree with themselves.
        let build = windows_build();
        let _ = (system_prefers_dark(), high_contrast_active());
        assert_eq!(appearance(ThemeMode::Light), Appearance::Standard);
        assert_eq!(build, windows_build());
    }
}
