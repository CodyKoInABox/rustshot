//! Native, accessible Windows settings dialog.

#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    fmt,
    num::NonZeroIsize,
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        atomic::{AtomicIsize, Ordering},
        Arc, Mutex,
    },
};

use anyhow::{bail, Context as _, Result};
use rfd::FileDialog;
use rustshot::config::{
    Config, ConfigValidationError, LanguageSetting, MonitorScope, PngCompression, ScreenshotFormat,
    Shortcut, ShortcutBinding, ThemeMode, TrayLeftClick, CURRENT_CONFIG_VERSION,
};
use rustshot::i18n::{self, text as tr, Language, Msg};
use rustshot::layout::{Cell, EditStyle, Group, Kind, Row, Section, Spec, Width, COLUMN_GAP};
use rustshot::platform::windows::{
    autostart,
    theme::{self, DialogTheme},
};
use windows::{
    core::{Error as WindowsError, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            GetSysColorBrush, SetBkMode, SetTextColor, COLOR_3DFACE, HDC, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::NotifyWinEvent,
            Controls::{
                CheckDlgButton, IsDlgButtonChecked, BST_CHECKED, BST_UNCHECKED, EM_SETSEL,
                TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTS_ALWAYSTIP,
                TTS_NOPREFIX, TTTOOLINFOW,
            },
            Input::KeyboardAndMouse::{EnableWindow, GetFocus, GetKeyState, SetFocus},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                CreateWindowExW, DialogBoxIndirectParamW, EndDialog, GetDlgItem, GetWindowLongPtrW,
                GetWindowTextLengthW, GetWindowTextW, MessageBoxW, PostMessageW,
                SendDlgItemMessageW, SendMessageW, SetDlgItemTextW, SetForegroundWindow,
                SetWindowLongPtrW, ShowWindow, CBN_SELCHANGE, CB_ADDSTRING, CB_GETCURSEL,
                CB_SETCURSEL, CHILDID_SELF, CW_USEDEFAULT, DLGC_WANTALLKEYS,
                EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_VALUECHANGE, GWLP_USERDATA, IDYES,
                MB_DEFBUTTON2, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_YESNO, OBJID_CLIENT,
                SW_RESTORE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CTLCOLORDLG,
                WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_GETDLGCODE,
                WM_INITDIALOG, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_MOUSEWHEEL, WM_NCDESTROY,
                WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSCOLORCHANGE, WM_SYSKEYDOWN,
                WM_SYSKEYUP, WM_THEMECHANGED, WM_UPDATEUISTATE, WM_VSCROLL, WS_EX_TOPMOST,
                WS_POPUP,
            },
        },
    },
};
mod native;

use winit::raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};

const IDOK: i32 = 1;
const IDCANCEL: i32 = 2;
const IDC_FULLSCREEN_SHORTCUT: i32 = 1001;
const IDC_REGION_SHORTCUT: i32 = 1002;
const IDC_AUTOSAVE_DIRECTORY: i32 = 1003;
const IDC_BROWSE_DIRECTORY: i32 = 1004;
const IDC_IMAGE_FORMAT: i32 = 1005;
const IDC_JPEG_QUALITY: i32 = 1006;
const IDC_PNG_COMPRESSION: i32 = 1007;
const IDC_MONITOR_SCOPE: i32 = 1008;
const IDC_INCLUDE_CURSOR: i32 = 1009;
const IDC_RESTORE_DEFAULTS: i32 = 1010;
const IDC_SETTINGS_STATUS: i32 = 1011;
const IDC_JPEG_QUALITY_LABEL: i32 = 1012;
const IDC_PNG_COMPRESSION_LABEL: i32 = 1013;
const IDC_PNG_HELP: i32 = 1014;
const IDC_REGION_AUTO_COPY: i32 = 1015;
const IDC_REGION_AUTOSAVE: i32 = 1016;
const IDC_LAUNCH_AT_STARTUP: i32 = 1017;
const IDC_TRAY_LEFT_CLICK: i32 = 1018;
const IDC_FULLSCREEN_RESET: i32 = 1019;
const IDC_REGION_RESET: i32 = 1020;
const IDC_SHORTCUT_HINT: i32 = 1021;
const IDC_CLIPBOARD_FILE: i32 = 1022;
const IDC_SNAP_TO_WINDOWS: i32 = 1023;
const IDC_REPEAT_SHORTCUT: i32 = 1024;
const IDC_REPEAT_CLEAR: i32 = 1025;
const IDC_REGION_ALL_DISPLAYS: i32 = 1026;
const IDC_THEME: i32 = 1027;
const IDC_LANGUAGE: i32 = 1028;
const IDC_PIN_SHORTCUT: i32 = 1029;
const IDC_PIN_CLEAR: i32 = 1030;
const BN_CLICKED_CODE: u32 = 0;
const FOCUS_NOTIFICATIONS: [u32; 3] = [3, 6, 0x100];
const SPI_SETHIGHCONTRAST: usize = 0x0043;

const WM_SETTINGS_RESULT: u32 = WM_APP + 41;
const WM_SETTINGS_FOCUS: u32 = WM_APP + 42;
const WM_DPICHANGED: u32 = 0x02e0;
const DIALOG_PANIC_RESULT: isize = -2;
const KEY_WAS_DOWN_MASK: isize = 1 << 30;
const EXTENDED_KEY_MASK: isize = 1 << 24;

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0d;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_PAUSE: u32 = 0x13;
const VK_CAPITAL: u32 = 0x14;
const VK_ESCAPE: u32 = 0x1b;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_SNAPSHOT: u32 = 0x2c;
const VK_INSERT: u32 = 0x2d;
const VK_DELETE: u32 = 0x2e;
const VK_LWIN: u32 = 0x5b;
const VK_RWIN: u32 = 0x5c;
const VK_NUMPAD0: u32 = 0x60;
const VK_NUMPAD9: u32 = 0x69;
const VK_MULTIPLY: u32 = 0x6a;
const VK_ADD: u32 = 0x6b;
const VK_SUBTRACT: u32 = 0x6d;
const VK_DECIMAL: u32 = 0x6e;
const VK_DIVIDE: u32 = 0x6f;
const VK_F1: u32 = 0x70;
const VK_F4: u32 = 0x73;
const VK_F24: u32 = 0x87;
const VK_NUMLOCK: u32 = 0x90;
const VK_SCROLL: u32 = 0x91;
const VK_LSHIFT: u32 = 0xa0;
const VK_RSHIFT: u32 = 0xa1;
const VK_LCONTROL: u32 = 0xa2;
const VK_RCONTROL: u32 = 0xa3;
const VK_LMENU: u32 = 0xa4;
const VK_RMENU: u32 = 0xa5;
const VK_VOLUME_MUTE: u32 = 0xad;
const VK_VOLUME_DOWN: u32 = 0xae;
const VK_VOLUME_UP: u32 = 0xaf;
const VK_MEDIA_NEXT_TRACK: u32 = 0xb0;
const VK_MEDIA_PREV_TRACK: u32 = 0xb1;
const VK_MEDIA_STOP: u32 = 0xb2;
const VK_MEDIA_PLAY_PAUSE: u32 = 0xb3;
const VK_OEM_1: u32 = 0xba;
const VK_OEM_PLUS: u32 = 0xbb;
const VK_OEM_COMMA: u32 = 0xbc;
const VK_OEM_MINUS: u32 = 0xbd;
const VK_OEM_PERIOD: u32 = 0xbe;
const VK_OEM_2: u32 = 0xbf;
const VK_OEM_3: u32 = 0xc0;
const VK_OEM_4: u32 = 0xdb;
const VK_OEM_5: u32 = 0xdc;
const VK_OEM_6: u32 = 0xdd;
const VK_OEM_7: u32 = 0xde;
const VK_PLAY: u32 = 0xfa;

const INTERACTIVE_CONTROLS: [i32; 26] = [
    IDC_FULLSCREEN_SHORTCUT,
    IDC_FULLSCREEN_RESET,
    IDC_REGION_SHORTCUT,
    IDC_REGION_RESET,
    IDC_REPEAT_SHORTCUT,
    IDC_REPEAT_CLEAR,
    IDC_PIN_SHORTCUT,
    IDC_PIN_CLEAR,
    IDC_AUTOSAVE_DIRECTORY,
    IDC_BROWSE_DIRECTORY,
    IDC_IMAGE_FORMAT,
    IDC_JPEG_QUALITY,
    IDC_PNG_COMPRESSION,
    IDC_MONITOR_SCOPE,
    IDC_INCLUDE_CURSOR,
    IDC_REGION_AUTO_COPY,
    IDC_REGION_AUTOSAVE,
    IDC_CLIPBOARD_FILE,
    IDC_SNAP_TO_WINDOWS,
    IDC_REGION_ALL_DISPLAYS,
    IDC_LAUNCH_AT_STARTUP,
    IDC_TRAY_LEFT_CLICK,
    IDC_THEME,
    IDC_LANGUAGE,
    IDC_RESTORE_DEFAULTS,
    IDOK,
];

/// Why the application refused a settings change.
#[derive(Debug)]
pub enum ApplyError {
    /// Windows would not register the new shortcuts, usually because another
    /// program already owns one of them. Carries that shortcut when known.
    ShortcutsRejected(Option<Shortcut>),
    /// Any other failure, with a message for the user.
    Failed(String),
}

type ApplyResult = std::result::Result<(), ApplyError>;
type SubmitCallback = Arc<dyn Fn(Config, SettingsResponder) + Send>;

/// Thread-safe handle used to focus the single settings dialog instance.
#[derive(Clone, Default)]
pub struct SettingsWindowHandle {
    hwnd: Arc<AtomicIsize>,
}

impl SettingsWindowHandle {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn focus(&self) {
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: the dialog thread owns this HWND and validates the custom
            // message. Posting does not dereference the handle on this thread.
            let _ = unsafe {
                PostMessageW(
                    Some(hwnd_from_isize(hwnd)),
                    WM_SETTINGS_FOCUS,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }

    fn attach(&self, hwnd: HWND) {
        self.hwnd.store(hwnd_to_isize(hwnd), Ordering::Release);
    }

    fn detach(&self) {
        self.hwnd.store(0, Ordering::Release);
    }
}

/// One-shot response channel from the app event loop to the dialog thread.
pub struct SettingsResponder {
    hwnd: isize,
    result: Arc<Mutex<Option<ApplyResult>>>,
}

impl SettingsResponder {
    pub fn finish(self, result: ApplyResult) {
        let mut slot = self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(result);
        drop(slot);

        // SAFETY: the dialog disables cancellation while an application is in
        // flight, so its HWND remains live until this synchronous result message
        // is handled. SendMessage avoids a message-queue quota failure leaving
        // the form permanently disabled.
        let _ = unsafe {
            SendMessageW(
                hwnd_from_isize(self.hwnd),
                WM_SETTINGS_RESULT,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
        };
    }
}

/// Runs the settings window on its calling thread until the user closes it.
///
/// Valid candidates are sent to the application event loop through `submit`.
/// The dialog remains open until [`SettingsResponder::finish`] reports success.
pub fn run_settings_dialog(
    config: &Config,
    window_handle: SettingsWindowHandle,
    submit: impl Fn(Config, SettingsResponder) + Send + 'static,
) -> Result<()> {
    let feedback = Arc::new(Mutex::new(None));
    let mut state = DialogState {
        initial_config: config.clone(),
        initial_snapshot: None,
        initial_launch_at_startup: false,
        launch_at_startup_readable: true,
        frame: native::DialogFrame::new(&settings_spec(i18n::language())),
        submit: Arc::new(submit),
        feedback,
        pending: false,
        fatal_error: None,
        window_handle: window_handle.clone(),
        notice: None,
        warning: false,
        theme_mode: config.theme,
        theme: DialogTheme::default(),
    };
    // SAFETY: a null module name returns the module containing this executable.
    let module = unsafe { GetModuleHandleW(None) }
        .context("could not locate the RustShot module for the settings window")?;
    let template = native::dialog_template(tr(Msg::SettingsTitle));
    let state_pointer = (&raw mut state).cast::<()>() as isize;

    // SAFETY: the template is DWORD-aligned and stays alive for the call, and
    // `state` remains at a stable stack address for the synchronous
    // DialogBoxIndirectParamW lifetime.
    let dialog_result = unsafe {
        DialogBoxIndirectParamW(
            Some(HINSTANCE(module.0)),
            template
                .as_ptr()
                .cast::<windows::Win32::UI::WindowsAndMessaging::DLGTEMPLATE>(),
            None,
            Some(settings_dialog_proc),
            LPARAM(state_pointer),
        )
    };
    state.frame.release();
    window_handle.detach();

    if dialog_result == -1 {
        return Err(WindowsError::from_thread()).context("Windows could not create settings");
    }
    if dialog_result == DIALOG_PANIC_RESULT {
        bail!("the native settings window stopped after an unexpected error");
    }
    if let Some(error) = state.fatal_error {
        bail!(error);
    }
    Ok(())
}

struct DialogState {
    initial_config: Config,
    initial_snapshot: Option<ControlSnapshot>,
    /// Effective startup state read from the registry when the dialog opened.
    initial_launch_at_startup: bool,
    /// False when the registry could not be read; the checkbox is disabled then.
    launch_at_startup_readable: bool,
    /// Native controls, font, and DPI scaling for the layout.
    frame: native::DialogFrame,
    submit: SubmitCallback,
    feedback: Arc<Mutex<Option<ApplyResult>>>,
    pending: bool,
    fatal_error: Option<String>,
    window_handle: SettingsWindowHandle,
    /// A message about the shortcuts that stays until the next edit.
    notice: Option<String>,
    /// Whether the text under the shortcut fields is currently a warning.
    warning: bool,
    /// The theme chosen in the dialog (previewed live, saved with Save).
    theme_mode: ThemeMode,
    theme: DialogTheme,
}

unsafe extern "system" fn settings_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Windows invokes this callback with the dialog HWND and message
        // parameters documented for DLGPROC.
        unsafe { settings_dialog_proc_inner(hwnd, message, wparam, lparam) }
    })) {
        Ok(result) => result,
        Err(_) => {
            // SAFETY: best-effort termination prevents unwinding across FFI.
            let _ = unsafe { EndDialog(hwnd, DIALOG_PANIC_RESULT) };
            1
        }
    }
}

unsafe fn settings_dialog_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        let state = lparam.0 as *mut DialogState;
        if state.is_null() {
            let _ = EndDialog(hwnd, IDCANCEL as isize);
            return 1;
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0);
        (*state).window_handle.attach(hwnd);
        let initial_config = (*state).initial_config.clone();
        match (*state)
            .frame
            .create(hwnd)
            .and_then(|()| (*state).frame.place_initially(hwnd))
            .and_then(|()| initialize_controls(hwnd, &initial_config))
            .and_then(|()| initialize_launch_at_startup(hwnd, &mut *state))
            .and_then(|()| {
                make_keyboard_cues_visible(hwnd);
                add_tooltips(hwnd);
                apply_theme(hwnd, state);
                refresh_shortcut_hint(hwnd, state);
                read_snapshot(hwnd)
            }) {
            Ok(snapshot) => (*state).initial_snapshot = Some(snapshot),
            Err(error) => {
                (*state).fatal_error = Some(format!("{error:#}"));
                let _ = EndDialog(hwnd, IDCANCEL as isize);
            }
        }
        return 1;
    }

    let state = dialog_state(hwnd);
    if state.is_null() {
        return 0;
    }
    match message {
        WM_SYSKEYDOWN => {
            if let Some((edit, control_id)) = focused_shortcut_control(hwnd) {
                if record_shortcut_key(hwnd, edit, control_id, wparam.0 as u32, lparam) {
                    return 1;
                }
            }
            0
        }
        WM_SYSCHAR | WM_SYSKEYUP => {
            if focused_shortcut_control(hwnd).is_some() {
                1
            } else {
                0
            }
        }
        WM_COMMAND => {
            let command = low_word(wparam.0);
            let notification = high_word(wparam.0);
            if FOCUS_NOTIFICATIONS.contains(&notification) && lparam.0 != 0 {
                (*state)
                    .frame
                    .ensure_visible(hwnd, HWND(lparam.0 as *mut core::ffi::c_void));
                return 1;
            }
            // Buttons also report focus loss and similar; only clicks act.
            if notification != BN_CLICKED_CODE
                && command != IDC_IMAGE_FORMAT
                && command != IDC_THEME
            {
                return 1;
            }
            match command {
                IDOK => submit_settings(hwnd, state),
                IDCANCEL => request_cancel(hwnd, state),
                IDC_BROWSE_DIRECTORY => {
                    if let Err(error) = browse_for_directory(hwnd) {
                        show_native_error(hwnd, tr(Msg::ErrChooseFolder), &format!("{error:#}"));
                    }
                    1
                }
                IDC_FULLSCREEN_RESET | IDC_REGION_RESET => {
                    let defaults = Config::default();
                    let (edit, shortcut) = if command == IDC_REGION_RESET {
                        (IDC_REGION_SHORTCUT, defaults.region_shortcut)
                    } else {
                        (IDC_FULLSCREEN_SHORTCUT, defaults.fullscreen_shortcut)
                    };
                    let _ = set_text(hwnd, edit, &shortcut.display_label());
                    (*state).notice = None;
                    refresh_shortcut_hint(hwnd, state);
                    1
                }
                IDC_REPEAT_CLEAR | IDC_PIN_CLEAR => {
                    // These shortcuts are off by default: empty means unset.
                    let field = if command == IDC_PIN_CLEAR {
                        IDC_PIN_SHORTCUT
                    } else {
                        IDC_REPEAT_SHORTCUT
                    };
                    let _ = set_text(hwnd, field, "");
                    (*state).notice = None;
                    refresh_shortcut_hint(hwnd, state);
                    1
                }
                IDC_RESTORE_DEFAULTS => {
                    (*state).notice = None;
                    let restored = apply_config_to_controls(hwnd, &Config::default())
                        .and_then(|()| reset_launch_at_startup(hwnd, &*state));
                    refresh_shortcut_hint(hwnd, state);
                    preview_theme(hwnd, state);
                    if let Err(error) = restored {
                        show_native_error(hwnd, tr(Msg::ErrRestoreDefaults), &format!("{error:#}"));
                    }
                    1
                }
                IDC_THEME if notification == CBN_SELCHANGE => {
                    preview_theme(hwnd, state);
                    1
                }
                IDC_IMAGE_FORMAT if notification == CBN_SELCHANGE => {
                    if let Err(error) = normalize_hidden_quality(hwnd)
                        .and_then(|()| update_codec_control_state(hwnd))
                    {
                        show_native_error(hwnd, tr(Msg::ErrSettingsUi), &format!("{error:#}"));
                    }
                    1
                }
                _ => 0,
            }
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORDLG | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            let control = HWND(lparam.0 as *mut core::ffi::c_void);
            let dark_brush = (*state).theme.control_colors(message, dc, control);
            let hint = GetDlgItem(Some(hwnd), IDC_SHORTCUT_HINT).ok();
            if message == WM_CTLCOLORSTATIC
                && (*state).warning
                && hint.is_some_and(|hint| hint.0 as isize == lparam.0)
            {
                let _ = SetTextColor(dc, theme::warning_color((*state).theme.appearance()));
                SetBkMode(dc, TRANSPARENT);
                return dark_brush.unwrap_or(GetSysColorBrush(COLOR_3DFACE).0 as isize);
            }
            dark_brush.unwrap_or(0)
        }
        WM_SETTINGCHANGE => {
            // Windows broadcasts "ImmersiveColorSet" when the app colour mode changes, and
            // SPI_SETHIGHCONTRAST when a high-contrast theme is switched.
            if theme::is_immersive_color_change_message(lparam) || wparam.0 == SPI_SETHIGHCONTRAST {
                apply_theme(hwnd, state);
            }
            0
        }
        WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
            apply_theme(hwnd, state);
            0
        }
        WM_VSCROLL => {
            (*state)
                .frame
                .scroll_command(hwnd, (wparam.0 & 0xffff) as u32);
            1
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xffff) as u16 as i16;
            isize::from((*state).frame.scroll_wheel(hwnd, delta))
        }
        WM_CLOSE => request_cancel(hwnd, state),
        WM_SETTINGS_RESULT => handle_apply_result(hwnd, state),
        WM_SETTINGS_FOCUS => {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
            1
        }
        WM_DPICHANGED => {
            if (*state).frame.is_ready() && lparam.0 != 0 {
                let suggested = *(lparam.0 as *const RECT);
                let dpi = u32::from((wparam.0 & 0xffff) as u16);
                if let Err(error) = (*state).frame.dpi_changed(hwnd, dpi, suggested) {
                    show_native_error(hwnd, tr(Msg::ErrSettingsUi), &format!("{error:#}"));
                }
            }
            1
        }
        _ => 0,
    }
}

unsafe fn dialog_state(hwnd: HWND) -> *mut DialogState {
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState
}

unsafe fn submit_settings(hwnd: HWND, state: *mut DialogState) -> isize {
    if (*state).pending {
        return 1;
    }
    let values = match read_settings_values(hwnd, &(*state).initial_config) {
        Ok(values) => values,
        Err(error) => {
            show_native_error(hwnd, tr(Msg::InvalidSettings), &format!("{error:#}"));
            return 1;
        }
    };
    let candidate = match values.into_config() {
        Ok(candidate) => candidate,
        Err(error) => {
            if matches!(
                error.control_id,
                IDC_FULLSCREEN_SHORTCUT
                    | IDC_REGION_SHORTCUT
                    | IDC_REPEAT_SHORTCUT
                    | IDC_PIN_SHORTCUT
            ) {
                (*state).notice = Some(error.inline_message());
                refresh_shortcut_hint(hwnd, state);
            } else {
                show_native_error(hwnd, tr(Msg::InvalidSettings), &error.to_string());
            }
            let _ = focus_control(hwnd, error.control_id);
            return 1;
        }
    };

    (*state).pending = true;
    set_pending(hwnd, true);
    let responder = SettingsResponder {
        hwnd: hwnd_to_isize(hwnd),
        result: (*state).feedback.clone(),
    };
    let submit = (*state).submit.clone();
    submit(candidate, responder);
    1
}

unsafe fn handle_apply_result(hwnd: HWND, state: *mut DialogState) -> isize {
    let feedback = (*state).feedback.clone();
    let result = feedback
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let Some(result) = result else {
        return 1;
    };

    (*state).pending = false;
    set_pending(hwnd, false);
    match result {
        Ok(()) => {
            if let Err(error) = commit_launch_at_startup(hwnd, &*state) {
                // The other settings were saved; keep the dialog open so the
                // user sees why the startup option did not change.
                (*state).initial_snapshot = read_snapshot(hwnd)
                    .ok()
                    .or((*state).initial_snapshot.take());
                show_native_error(hwnd, tr(Msg::ErrStartupChange), &format!("{error:#}"));
                return 1;
            }
            let _ = EndDialog(hwnd, IDOK as isize);
        }
        Err(ApplyError::ShortcutsRejected(offender)) => {
            let (message, focus) = rejected_shortcut_notice(hwnd, offender.as_ref());
            (*state).notice = Some(message);
            refresh_shortcut_hint(hwnd, state);
            let _ = focus_control(hwnd, focus);
        }
        Err(ApplyError::Failed(error)) => {
            show_native_error(hwnd, tr(Msg::ErrSaveSettings), &error);
        }
    }
    1
}

unsafe fn request_cancel(hwnd: HWND, state: *mut DialogState) -> isize {
    if (*state).pending {
        return 1;
    }
    let initial_snapshot = (*state).initial_snapshot.clone();
    let dirty = read_snapshot(hwnd)
        .ok()
        .zip(initial_snapshot)
        .is_none_or(|(current, initial)| current != initial);
    if dirty && !confirm_discard(hwnd) {
        return 1;
    }
    let _ = EndDialog(hwnd, IDCANCEL as isize);
    1
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ShortcutModifiers {
    shift: bool,
    control: bool,
    alt: bool,
    super_key: bool,
}

impl ShortcutModifiers {
    fn union(self, other: Self) -> Self {
        Self {
            shift: self.shift || other.shift,
            control: self.control || other.control,
            alt: self.alt || other.alt,
            super_key: self.super_key || other.super_key,
        }
    }

    fn set_key(&mut self, virtual_key: u32, pressed: bool) -> bool {
        let modifier = match virtual_key {
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => &mut self.shift,
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => &mut self.control,
            VK_MENU | VK_LMENU | VK_RMENU => &mut self.alt,
            VK_LWIN | VK_RWIN => &mut self.super_key,
            _ => return false,
        };
        *modifier = pressed;
        true
    }
}

struct ShortcutRecorderState {
    dialog: isize,
    control_id: i32,
    held_modifiers: ShortcutModifiers,
}

unsafe extern "system" fn shortcut_edit_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    reference_data: usize,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: ComCtl32 invokes this callback only for the edit control on
        // which `install_shortcut_recorder` installed it.
        unsafe {
            shortcut_edit_proc_inner(hwnd, message, wparam, lparam, subclass_id, reference_data)
        }
    })) {
        Ok(result) => result,
        // SAFETY: never unwind through the Windows callback boundary.
        Err(_) => unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
    }
}

unsafe fn shortcut_edit_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    reference_data: usize,
) -> LRESULT {
    // SAFETY: `install_shortcut_recorder` owns this allocation until this
    // control receives WM_NCDESTROY and removes its subclass below.
    let state = unsafe { &mut *(reference_data as *mut ShortcutRecorderState) };
    let virtual_key = wparam.0 as u32;
    match message {
        WM_GETDLGCODE => {
            let modifiers = state.held_modifiers.union(current_shortcut_modifiers());
            if wants_all_dialog_keys(virtual_key, modifiers) {
                let default = DefSubclassProc(hwnd, message, wparam, lparam);
                return LRESULT(default.0 | DLGC_WANTALLKEYS as isize);
            }
        }
        WM_SETFOCUS => {
            state.held_modifiers = ShortcutModifiers::default();
            let result = DefSubclassProc(hwnd, message, wparam, lparam);
            let _ = SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            return result;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if state.held_modifiers.set_key(virtual_key, true) {
                return LRESULT(0);
            }
            let modifiers = state.held_modifiers.union(current_shortcut_modifiers());
            if record_shortcut_key_with_modifiers(
                hwnd_from_isize(state.dialog),
                hwnd,
                state.control_id,
                virtual_key,
                lparam,
                modifiers,
            ) {
                return LRESULT(0);
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let _ = state.held_modifiers.set_key(virtual_key, false);
            return LRESULT(0);
        }
        WM_CHAR | WM_SYSCHAR => return LRESULT(0),
        WM_KILLFOCUS => {
            state.held_modifiers = ShortcutModifiers::default();
        }
        WM_NCDESTROY => {
            let state = reference_data as *mut ShortcutRecorderState;
            let _ = RemoveWindowSubclass(hwnd, Some(shortcut_edit_proc), subclass_id);
            let result = DefSubclassProc(hwnd, message, wparam, lparam);
            // SAFETY: this is the single matching reclamation of the Box
            // allocated by `install_shortcut_recorder`.
            drop(unsafe { Box::from_raw(state) });
            return result;
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

/// Picks the text for the line under the shortcut fields: a sticky notice,
/// then a duplicate warning, then the normal instructions. The second value
/// says whether it is a warning.
fn shortcut_message(
    notice: Option<&str>,
    fullscreen: Option<&Shortcut>,
    region: Option<&Shortcut>,
    repeat: Option<&Shortcut>,
    pin: Option<&Shortcut>,
) -> (String, bool) {
    if let Some(notice) = notice {
        return (notice.to_owned(), true);
    }
    if let (Some(fullscreen), Some(region)) = (fullscreen, region) {
        if fullscreen == region {
            return (
                i18n::format(Msg::ShortcutBoth, &[&fullscreen.display_label()]),
                true,
            );
        }
    }
    for (optional, others) in [
        (repeat, [fullscreen, region, None]),
        (pin, [fullscreen, region, repeat]),
    ] {
        if let Some(optional) = optional {
            if others.contains(&Some(optional)) {
                return (
                    i18n::format(Msg::ShortcutDuplicate, &[&optional.display_label()]),
                    true,
                );
            }
        }
    }
    (tr(Msg::ShortcutHelp).to_owned(), false)
}

unsafe fn refresh_shortcut_hint(hwnd: HWND, state: *mut DialogState) {
    let parse = |control_id| {
        read_text(hwnd, control_id)
            .ok()
            .and_then(|text| Shortcut::from_label(&text).ok())
    };
    let (message, warning) = shortcut_message(
        (*state).notice.as_deref(),
        parse(IDC_FULLSCREEN_SHORTCUT).as_ref(),
        parse(IDC_REGION_SHORTCUT).as_ref(),
        parse(IDC_REPEAT_SHORTCUT).as_ref(),
        parse(IDC_PIN_SHORTCUT).as_ref(),
    );
    (*state).warning = warning;
    let _ = set_text(hwnd, IDC_SHORTCUT_HINT, &message);
}

/// Words the warning for shortcuts Windows refused, and picks the field to
/// focus: the one holding the offending combination when it is known.
fn rejected_shortcut_notice(hwnd: HWND, offender: Option<&Shortcut>) -> (String, i32) {
    let Some(offender) = offender else {
        return (
            tr(Msg::ShortcutRejected).to_owned(),
            IDC_FULLSCREEN_SHORTCUT,
        );
    };
    let holds = |control_id| {
        read_text(hwnd, control_id)
            .ok()
            .and_then(|text| Shortcut::from_label(&text).ok())
            .is_some_and(|shortcut| shortcut == *offender)
    };
    let focus = if holds(IDC_PIN_SHORTCUT)
        && !holds(IDC_FULLSCREEN_SHORTCUT)
        && !holds(IDC_REGION_SHORTCUT)
        && !holds(IDC_REPEAT_SHORTCUT)
    {
        IDC_PIN_SHORTCUT
    } else if holds(IDC_REPEAT_SHORTCUT)
        && !holds(IDC_FULLSCREEN_SHORTCUT)
        && !holds(IDC_REGION_SHORTCUT)
    {
        IDC_REPEAT_SHORTCUT
    } else if holds(IDC_REGION_SHORTCUT) && !holds(IDC_FULLSCREEN_SHORTCUT) {
        IDC_REGION_SHORTCUT
    } else {
        IDC_FULLSCREEN_SHORTCUT
    };
    (
        i18n::format(Msg::ShortcutTaken, &[&offender.display_label()]),
        focus,
    )
}

unsafe fn focused_shortcut_control(dialog: HWND) -> Option<(HWND, i32)> {
    let focused = GetFocus();
    [
        IDC_FULLSCREEN_SHORTCUT,
        IDC_REGION_SHORTCUT,
        IDC_REPEAT_SHORTCUT,
        IDC_PIN_SHORTCUT,
    ]
    .into_iter()
    .find_map(|control_id| {
        let edit = GetDlgItem(Some(dialog), control_id).ok()?;
        (edit == focused).then_some((edit, control_id))
    })
}

unsafe fn record_shortcut_key(
    dialog: HWND,
    edit: HWND,
    control_id: i32,
    virtual_key: u32,
    lparam: LPARAM,
) -> bool {
    let modifiers = current_shortcut_modifiers();
    record_shortcut_key_with_modifiers(dialog, edit, control_id, virtual_key, lparam, modifiers)
}

unsafe fn record_shortcut_key_with_modifiers(
    dialog: HWND,
    edit: HWND,
    control_id: i32,
    virtual_key: u32,
    lparam: LPARAM,
    modifiers: ShortcutModifiers,
) -> bool {
    if virtual_key == VK_F4 && modifiers.alt {
        return false;
    }
    if is_modifier_key(virtual_key) || lparam.0 & KEY_WAS_DOWN_MASK != 0 {
        return true;
    }

    let extended = lparam.0 & EXTENDED_KEY_MASK != 0;
    match shortcut_from_virtual_key(virtual_key, extended, modifiers) {
        Some(shortcut) => {
            let _ = set_text(dialog, control_id, &shortcut.display_label());
            let state = dialog_state(dialog);
            if !state.is_null() {
                (*state).notice = None;
                refresh_shortcut_hint(dialog, state);
            }
            let _ = SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        None => {
            let state = dialog_state(dialog);
            if !state.is_null() {
                (*state).notice = Some(tr(Msg::ShortcutBadKey).to_owned());
                refresh_shortcut_hint(dialog, state);
            }
        }
    }
    true
}

fn install_shortcut_recorder(dialog: HWND, control_id: i32) -> Result<()> {
    // SAFETY: the dialog owns this edit for the whole subclass lifetime. The
    // child removes the subclass during WM_NCDESTROY.
    let edit = unsafe { GetDlgItem(Some(dialog), control_id) }
        .with_context(|| format!("shortcut control {control_id} is missing"))?;
    let state = Box::new(ShortcutRecorderState {
        dialog: hwnd_to_isize(dialog),
        control_id,
        held_modifiers: ShortcutModifiers::default(),
    });
    let reference_data = Box::into_raw(state) as usize;
    let installed = unsafe {
        SetWindowSubclass(
            edit,
            Some(shortcut_edit_proc),
            control_id as usize,
            reference_data,
        )
    };
    if !installed.as_bool() {
        // SAFETY: the subclass did not take ownership, so reclaim it here.
        drop(unsafe { Box::from_raw(reference_data as *mut ShortcutRecorderState) });
        bail!("Windows could not initialize shortcut control {control_id}");
    }
    Ok(())
}

fn current_shortcut_modifiers() -> ShortcutModifiers {
    ShortcutModifiers {
        shift: key_is_down(VK_SHIFT) || key_is_down(VK_LSHIFT) || key_is_down(VK_RSHIFT),
        control: key_is_down(VK_CONTROL) || key_is_down(VK_LCONTROL) || key_is_down(VK_RCONTROL),
        alt: key_is_down(VK_MENU) || key_is_down(VK_LMENU) || key_is_down(VK_RMENU),
        super_key: key_is_down(VK_LWIN) || key_is_down(VK_RWIN),
    }
}

fn key_is_down(virtual_key: u32) -> bool {
    // SAFETY: GetKeyState accepts every virtual-key value. All callers pass
    // constants defined by the Windows virtual-key table.
    unsafe { GetKeyState(virtual_key as i32) < 0 }
}

fn wants_all_dialog_keys(virtual_key: u32, modifiers: ShortcutModifiers) -> bool {
    if virtual_key == VK_F4 && modifiers.alt {
        return false;
    }
    modifiers.control
        || modifiers.alt
        || modifiers.super_key
        || (modifiers.shift && virtual_key != VK_TAB)
}

fn is_modifier_key(virtual_key: u32) -> bool {
    matches!(
        virtual_key,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LWIN
            | VK_RWIN
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
    )
}

fn shortcut_from_virtual_key(
    virtual_key: u32,
    extended: bool,
    modifiers: ShortcutModifiers,
) -> Option<Shortcut> {
    let key = virtual_key_name(virtual_key, extended)?;
    let mut shortcut = String::new();
    if modifiers.shift {
        shortcut.push_str("shift+");
    }
    if modifiers.control {
        shortcut.push_str("control+");
    }
    if modifiers.alt {
        shortcut.push_str("alt+");
    }
    if modifiers.super_key {
        shortcut.push_str("super+");
    }
    shortcut.push_str(&key);
    Shortcut::new(shortcut).ok()
}

fn virtual_key_name(virtual_key: u32, extended: bool) -> Option<String> {
    if (0x41..=0x5a).contains(&virtual_key) {
        return char::from_u32(virtual_key).map(|key| format!("Key{key}"));
    }
    if (0x30..=0x39).contains(&virtual_key) {
        return char::from_u32(virtual_key).map(|key| format!("Digit{key}"));
    }
    if (VK_F1..=VK_F24).contains(&virtual_key) {
        return Some(format!("F{}", virtual_key - VK_F1 + 1));
    }
    if (VK_NUMPAD0..=VK_NUMPAD9).contains(&virtual_key) {
        return Some(format!("Numpad{}", virtual_key - VK_NUMPAD0));
    }

    let key = match virtual_key {
        VK_OEM_PLUS => "Equal",
        VK_OEM_COMMA => "Comma",
        VK_OEM_MINUS => "Minus",
        VK_OEM_PERIOD => "Period",
        VK_OEM_1 => "Semicolon",
        VK_OEM_2 => "Slash",
        VK_OEM_3 => "Backquote",
        VK_OEM_4 => "BracketLeft",
        VK_OEM_5 => "Backslash",
        VK_OEM_6 => "BracketRight",
        VK_OEM_7 => "Quote",
        VK_BACK => "Backspace",
        VK_TAB => "Tab",
        VK_SPACE => "Space",
        VK_RETURN if extended => "NumpadEnter",
        VK_RETURN => "Enter",
        VK_CAPITAL => "CapsLock",
        VK_ESCAPE => "Escape",
        VK_PRIOR => "PageUp",
        VK_NEXT => "PageDown",
        VK_END => "End",
        VK_HOME => "Home",
        VK_LEFT => "ArrowLeft",
        VK_UP => "ArrowUp",
        VK_RIGHT => "ArrowRight",
        VK_DOWN => "ArrowDown",
        VK_SNAPSHOT => "PrintScreen",
        VK_INSERT => "Insert",
        VK_DELETE => "Delete",
        VK_NUMLOCK => "NumLock",
        VK_MULTIPLY => "NumpadMultiply",
        VK_ADD => "NumpadAdd",
        VK_SUBTRACT => "NumpadSubtract",
        VK_DECIMAL => "NumpadDecimal",
        VK_DIVIDE => "NumpadDivide",
        VK_SCROLL => "ScrollLock",
        VK_VOLUME_DOWN => "AudioVolumeDown",
        VK_VOLUME_UP => "AudioVolumeUp",
        VK_VOLUME_MUTE => "AudioVolumeMute",
        VK_PLAY => "MediaPlay",
        VK_MEDIA_PLAY_PAUSE => "MediaPlayPause",
        VK_MEDIA_STOP => "MediaStop",
        VK_MEDIA_NEXT_TRACK => "MediaTrackNext",
        VK_MEDIA_PREV_TRACK => "MediaTrackPrevious",
        VK_PAUSE => "Pause",
        _ => return None,
    };
    Some(key.to_owned())
}

fn initialize_controls(hwnd: HWND, config: &Config) -> Result<()> {
    add_combo_items(hwnd, IDC_IMAGE_FORMAT, &[tr(Msg::FormatPng), "JPEG"])?;
    add_combo_items(
        hwnd,
        IDC_PNG_COMPRESSION,
        &[
            tr(Msg::CompressionFast),
            tr(Msg::CompressionDefault),
            tr(Msg::CompressionBest),
        ],
    )?;
    add_combo_items(
        hwnd,
        IDC_MONITOR_SCOPE,
        &[tr(Msg::ScopeMonitor), tr(Msg::ScopeAll)],
    )?;
    add_combo_items(
        hwnd,
        IDC_TRAY_LEFT_CLICK,
        &[
            tr(Msg::ClickRegion),
            tr(Msg::ClickFullscreen),
            tr(Msg::ClickMenu),
        ],
    )?;
    add_combo_items(
        hwnd,
        IDC_THEME,
        &[
            tr(Msg::ThemeSystem),
            tr(Msg::ThemeLight),
            tr(Msg::ThemeDark),
        ],
    )?;
    add_combo_items(
        hwnd,
        IDC_LANGUAGE,
        &[tr(Msg::LanguageAuto), "English", "Português (Brasil)"],
    )?;
    install_shortcut_recorder(hwnd, IDC_FULLSCREEN_SHORTCUT)?;
    install_shortcut_recorder(hwnd, IDC_REGION_SHORTCUT)?;
    install_shortcut_recorder(hwnd, IDC_REPEAT_SHORTCUT)?;
    install_shortcut_recorder(hwnd, IDC_PIN_SHORTCUT)?;
    apply_config_to_controls(hwnd, config)
}

fn apply_config_to_controls(hwnd: HWND, config: &Config) -> Result<()> {
    let values = SettingsValues::from_config(config);
    set_text(hwnd, IDC_PIN_SHORTCUT, &values.pin_shortcut)?;
    set_text(hwnd, IDC_FULLSCREEN_SHORTCUT, &values.fullscreen_shortcut)?;
    set_text(hwnd, IDC_REGION_SHORTCUT, &values.region_shortcut)?;
    set_text(hwnd, IDC_REPEAT_SHORTCUT, &values.repeat_shortcut)?;
    set_path(hwnd, IDC_AUTOSAVE_DIRECTORY, &values.autosave_directory)?;
    set_combo_selection(hwnd, IDC_IMAGE_FORMAT, values.image_format_index)?;
    set_text(hwnd, IDC_JPEG_QUALITY, &values.jpeg_quality)?;
    set_combo_selection(hwnd, IDC_PNG_COMPRESSION, values.png_compression_index)?;
    set_combo_selection(hwnd, IDC_MONITOR_SCOPE, values.monitor_scope_index)?;
    set_combo_selection(hwnd, IDC_TRAY_LEFT_CLICK, values.tray_left_click_index)?;
    set_combo_selection(hwnd, IDC_THEME, values.theme_index)?;
    set_combo_selection(hwnd, IDC_LANGUAGE, values.language_index)?;
    // SAFETY: the checkbox belongs to this initialized dialog.
    unsafe {
        CheckDlgButton(
            hwnd,
            IDC_INCLUDE_CURSOR,
            if values.include_cursor {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            },
        )
    }
    .context("could not initialize cursor inclusion")?;
    for (control_id, checked) in [
        (IDC_REGION_AUTO_COPY, values.region_auto_copy),
        (IDC_REGION_AUTOSAVE, values.region_autosave),
        (IDC_CLIPBOARD_FILE, values.clipboard_include_file),
        (IDC_SNAP_TO_WINDOWS, values.snap_to_windows),
        (IDC_REGION_ALL_DISPLAYS, values.region_all_displays),
    ] {
        unsafe {
            CheckDlgButton(
                hwnd,
                control_id,
                if checked { BST_CHECKED } else { BST_UNCHECKED },
            )
        }
        .with_context(|| format!("could not initialize capture option {control_id}"))?;
    }
    update_codec_control_state(hwnd)
}

fn read_settings_values(hwnd: HWND, current: &Config) -> Result<SettingsValues> {
    let fullscreen_shortcut = read_text(hwnd, IDC_FULLSCREEN_SHORTCUT)
        .context("could not read the full-screen shortcut")?;
    let region_shortcut =
        read_text(hwnd, IDC_REGION_SHORTCUT).context("could not read the region shortcut")?;
    let repeat_shortcut =
        read_text(hwnd, IDC_REPEAT_SHORTCUT).context("could not read the repeat shortcut")?;
    let pin_shortcut =
        read_text(hwnd, IDC_PIN_SHORTCUT).context("could not read the pin-clipboard shortcut")?;
    let autosave_directory = PathBuf::from(OsString::from_wide(&read_text_wide(
        hwnd,
        IDC_AUTOSAVE_DIRECTORY,
    )?));
    let jpeg_quality = read_text(hwnd, IDC_JPEG_QUALITY).context("could not read JPEG quality")?;
    // SAFETY: the checkbox belongs to the live settings dialog.
    let include_cursor = unsafe { IsDlgButtonChecked(hwnd, IDC_INCLUDE_CURSOR) } == BST_CHECKED.0;
    let region_auto_copy =
        unsafe { IsDlgButtonChecked(hwnd, IDC_REGION_AUTO_COPY) } == BST_CHECKED.0;
    let region_autosave = unsafe { IsDlgButtonChecked(hwnd, IDC_REGION_AUTOSAVE) } == BST_CHECKED.0;
    let clipboard_include_file =
        unsafe { IsDlgButtonChecked(hwnd, IDC_CLIPBOARD_FILE) } == BST_CHECKED.0;
    let snap_to_windows = unsafe { IsDlgButtonChecked(hwnd, IDC_SNAP_TO_WINDOWS) } == BST_CHECKED.0;
    let region_all_displays =
        unsafe { IsDlgButtonChecked(hwnd, IDC_REGION_ALL_DISPLAYS) } == BST_CHECKED.0;

    Ok(SettingsValues {
        fullscreen_shortcut,
        region_shortcut,
        repeat_shortcut,
        pin_shortcut,
        autosave_directory,
        image_format_index: combo_selection(hwnd, IDC_IMAGE_FORMAT)?,
        jpeg_quality,
        png_compression_index: combo_selection(hwnd, IDC_PNG_COMPRESSION)?,
        monitor_scope_index: combo_selection(hwnd, IDC_MONITOR_SCOPE)?,
        tray_left_click_index: combo_selection(hwnd, IDC_TRAY_LEFT_CLICK)?,
        theme_index: combo_selection(hwnd, IDC_THEME)?,
        language_index: combo_selection(hwnd, IDC_LANGUAGE)?,
        include_cursor,
        region_auto_copy,
        region_autosave,
        clipboard_include_file,
        snap_to_windows,
        region_all_displays,
        last_editor_tool: current.last_editor_tool,
        editor_color: current.editor_color,
        editor_stroke_width: current.editor_stroke_width,
        first_run_tip_shown: current.first_run_tip_shown,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SettingsValues {
    fullscreen_shortcut: String,
    region_shortcut: String,
    /// Empty when the optional shortcut is off.
    repeat_shortcut: String,
    /// Empty when the optional shortcut is off.
    pin_shortcut: String,
    autosave_directory: PathBuf,
    image_format_index: usize,
    jpeg_quality: String,
    png_compression_index: usize,
    monitor_scope_index: usize,
    tray_left_click_index: usize,
    theme_index: usize,
    language_index: usize,
    include_cursor: bool,
    region_auto_copy: bool,
    region_autosave: bool,
    clipboard_include_file: bool,
    snap_to_windows: bool,
    region_all_displays: bool,
    last_editor_tool: rustshot::config::EditorTool,
    editor_color: rustshot::config::RgbColor,
    editor_stroke_width: u8,
    first_run_tip_shown: bool,
}

impl SettingsValues {
    fn from_config(config: &Config) -> Self {
        Self {
            fullscreen_shortcut: config.fullscreen_shortcut.display_label(),
            region_shortcut: config.region_shortcut.display_label(),
            repeat_shortcut: config
                .repeat_region_shortcut
                .as_ref()
                .map(Shortcut::display_label)
                .unwrap_or_default(),
            pin_shortcut: config
                .pin_clipboard_shortcut
                .as_ref()
                .map(Shortcut::display_label)
                .unwrap_or_default(),
            autosave_directory: config.autosave_directory.clone(),
            image_format_index: usize::from(config.image_format == ScreenshotFormat::Jpeg),
            jpeg_quality: config.jpeg_quality.to_string(),
            png_compression_index: match config.png_compression {
                PngCompression::Fast => 0,
                PngCompression::Default => 1,
                PngCompression::Best => 2,
            },
            monitor_scope_index: usize::from(config.monitor_scope == MonitorScope::VirtualDesktop),
            theme_index: match config.theme {
                ThemeMode::System => 0,
                ThemeMode::Light => 1,
                ThemeMode::Dark => 2,
            },
            language_index: match config.language {
                LanguageSetting::Auto => 0,
                LanguageSetting::English => 1,
                LanguageSetting::PortugueseBrazil => 2,
            },
            tray_left_click_index: match config.tray_left_click {
                TrayLeftClick::Region => 0,
                TrayLeftClick::FullScreen => 1,
                TrayLeftClick::Menu => 2,
            },
            include_cursor: config.include_cursor,
            region_auto_copy: config.region_auto_copy,
            region_autosave: config.region_autosave,
            clipboard_include_file: config.clipboard_include_file,
            snap_to_windows: config.snap_to_windows,
            region_all_displays: config.region_all_displays,
            last_editor_tool: config.last_editor_tool,
            editor_color: config.editor_color,
            editor_stroke_width: config.editor_stroke_width,
            first_run_tip_shown: config.first_run_tip_shown,
        }
    }

    fn into_config(self) -> std::result::Result<Config, SettingsInputError> {
        let fullscreen_shortcut =
            Shortcut::from_label(&self.fullscreen_shortcut).map_err(|error| {
                SettingsInputError::new(
                    IDC_FULLSCREEN_SHORTCUT,
                    i18n::format(Msg::ErrFullscreenShortcut, &[&error.to_string()]),
                )
            })?;
        let region_shortcut = Shortcut::from_label(&self.region_shortcut).map_err(|error| {
            SettingsInputError::new(
                IDC_REGION_SHORTCUT,
                i18n::format(Msg::ErrRegionShortcut, &[&error.to_string()]),
            )
        })?;
        let repeat_region_shortcut = match self.repeat_shortcut.trim() {
            "" => None,
            label => Some(Shortcut::from_label(label).map_err(|error| {
                SettingsInputError::new(
                    IDC_REPEAT_SHORTCUT,
                    i18n::format(Msg::ErrRepeatShortcut, &[&error.to_string()]),
                )
            })?),
        };
        let pin_clipboard_shortcut = match self.pin_shortcut.trim() {
            "" => None,
            label => Some(Shortcut::from_label(label).map_err(|error| {
                SettingsInputError::new(
                    IDC_PIN_SHORTCUT,
                    i18n::format(Msg::ErrPinShortcut, &[&error.to_string()]),
                )
            })?),
        };
        let jpeg_quality = self
            .jpeg_quality
            .trim()
            .parse::<u8>()
            .map_err(|_| SettingsInputError::new(IDC_JPEG_QUALITY, tr(Msg::ErrJpegQuality)))?;
        let image_format = match self.image_format_index {
            0 => ScreenshotFormat::Png,
            1 => ScreenshotFormat::Jpeg,
            _ => {
                return Err(SettingsInputError::new(
                    IDC_IMAGE_FORMAT,
                    "Image format selection is invalid",
                ));
            }
        };
        let png_compression = match self.png_compression_index {
            0 => PngCompression::Fast,
            1 => PngCompression::Default,
            2 => PngCompression::Best,
            _ => {
                return Err(SettingsInputError::new(
                    IDC_PNG_COMPRESSION,
                    "PNG compression selection is invalid",
                ));
            }
        };
        let monitor_scope = match self.monitor_scope_index {
            0 => MonitorScope::CursorMonitor,
            1 => MonitorScope::VirtualDesktop,
            _ => {
                return Err(SettingsInputError::new(
                    IDC_MONITOR_SCOPE,
                    "Full-screen scope selection is invalid",
                ));
            }
        };
        let tray_left_click = match self.tray_left_click_index {
            0 => TrayLeftClick::Region,
            1 => TrayLeftClick::FullScreen,
            2 => TrayLeftClick::Menu,
            _ => {
                return Err(SettingsInputError::new(
                    IDC_TRAY_LEFT_CLICK,
                    "Tray icon click selection is invalid",
                ));
            }
        };
        let theme = match self.theme_index {
            0 => ThemeMode::System,
            1 => ThemeMode::Light,
            2 => ThemeMode::Dark,
            _ => {
                return Err(SettingsInputError::new(
                    IDC_THEME,
                    "Theme selection is invalid",
                ));
            }
        };
        let language = match self.language_index {
            0 => LanguageSetting::Auto,
            1 => LanguageSetting::English,
            2 => LanguageSetting::PortugueseBrazil,
            _ => {
                return Err(SettingsInputError::new(
                    IDC_LANGUAGE,
                    "Language selection is invalid",
                ));
            }
        };
        let config = Config {
            config_version: CURRENT_CONFIG_VERSION,
            fullscreen_shortcut,
            region_shortcut,
            repeat_region_shortcut,
            pin_clipboard_shortcut,
            autosave_directory: self.autosave_directory,
            image_format,
            jpeg_quality,
            png_compression,
            monitor_scope,
            include_cursor: self.include_cursor,
            region_auto_copy: self.region_auto_copy,
            region_autosave: self.region_autosave,
            clipboard_include_file: self.clipboard_include_file,
            snap_to_windows: self.snap_to_windows,
            region_all_displays: self.region_all_displays,
            last_editor_tool: self.last_editor_tool,
            editor_color: self.editor_color,
            editor_stroke_width: self.editor_stroke_width,
            tray_left_click,
            theme,
            language,
            first_run_tip_shown: self.first_run_tip_shown,
        };
        config.validate().map_err(|error| {
            let control_id = match &error {
                ConfigValidationError::UnsupportedConfigVersion { .. } => IDC_RESTORE_DEFAULTS,
                ConfigValidationError::InvalidShortcut { binding, .. } => match binding {
                    ShortcutBinding::Fullscreen => IDC_FULLSCREEN_SHORTCUT,
                    ShortcutBinding::Region => IDC_REGION_SHORTCUT,
                    ShortcutBinding::RepeatRegion => IDC_REPEAT_SHORTCUT,
                    ShortcutBinding::PinClipboard => IDC_PIN_SHORTCUT,
                },
                ConfigValidationError::DuplicateShortcuts { .. } => IDC_REGION_SHORTCUT,
                ConfigValidationError::InvalidJpegQuality(_) => IDC_JPEG_QUALITY,
                ConfigValidationError::EmptyAutosaveDirectory
                | ConfigValidationError::AutosaveDirectoryIsFile(_) => IDC_AUTOSAVE_DIRECTORY,
                ConfigValidationError::InvalidEditorStrokeWidth(_) => IDC_RESTORE_DEFAULTS,
            };
            SettingsInputError::new(
                control_id,
                i18n::format(Msg::ErrSettingsInvalid, &[&error.to_string()]),
            )
        })?;
        Ok(config)
    }
}

#[derive(Debug)]
struct SettingsInputError {
    control_id: i32,
    message: String,
}

impl SettingsInputError {
    /// The last paragraph of the message, short enough for the inline line.
    fn inline_message(&self) -> String {
        self.message
            .rsplit("\n\n")
            .next()
            .unwrap_or(&self.message)
            .to_owned()
    }

    fn new(control_id: i32, message: impl Into<String>) -> Self {
        Self {
            control_id,
            message: message.into(),
        }
    }
}

impl fmt::Display for SettingsInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SettingsInputError {}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ControlSnapshot {
    fullscreen_shortcut: Vec<u16>,
    region_shortcut: Vec<u16>,
    repeat_shortcut: Vec<u16>,
    pin_shortcut: Vec<u16>,
    autosave_directory: Vec<u16>,
    jpeg_quality: Vec<u16>,
    image_format: isize,
    png_compression: isize,
    monitor_scope: isize,
    tray_left_click: isize,
    theme: isize,
    language: isize,
    include_cursor: u32,
    region_auto_copy: u32,
    region_autosave: u32,
    clipboard_include_file: u32,
    snap_to_windows: u32,
    region_all_displays: u32,
    launch_at_startup: u32,
}

fn read_snapshot(hwnd: HWND) -> Result<ControlSnapshot> {
    // SAFETY: every queried control belongs to this live dialog.
    Ok(ControlSnapshot {
        fullscreen_shortcut: read_text_wide(hwnd, IDC_FULLSCREEN_SHORTCUT)?,
        region_shortcut: read_text_wide(hwnd, IDC_REGION_SHORTCUT)?,
        repeat_shortcut: read_text_wide(hwnd, IDC_REPEAT_SHORTCUT)?,
        pin_shortcut: read_text_wide(hwnd, IDC_PIN_SHORTCUT)?,
        autosave_directory: read_text_wide(hwnd, IDC_AUTOSAVE_DIRECTORY)?,
        jpeg_quality: read_text_wide(hwnd, IDC_JPEG_QUALITY)?,
        image_format: unsafe {
            SendDlgItemMessageW(hwnd, IDC_IMAGE_FORMAT, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
        },
        png_compression: unsafe {
            SendDlgItemMessageW(
                hwnd,
                IDC_PNG_COMPRESSION,
                CB_GETCURSEL,
                WPARAM(0),
                LPARAM(0),
            )
            .0
        },
        monitor_scope: unsafe {
            SendDlgItemMessageW(hwnd, IDC_MONITOR_SCOPE, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
        },
        theme: unsafe {
            SendDlgItemMessageW(hwnd, IDC_THEME, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
        },
        language: unsafe {
            SendDlgItemMessageW(hwnd, IDC_LANGUAGE, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
        },
        tray_left_click: unsafe {
            SendDlgItemMessageW(
                hwnd,
                IDC_TRAY_LEFT_CLICK,
                CB_GETCURSEL,
                WPARAM(0),
                LPARAM(0),
            )
            .0
        },
        include_cursor: unsafe { IsDlgButtonChecked(hwnd, IDC_INCLUDE_CURSOR) },
        region_auto_copy: unsafe { IsDlgButtonChecked(hwnd, IDC_REGION_AUTO_COPY) },
        region_autosave: unsafe { IsDlgButtonChecked(hwnd, IDC_REGION_AUTOSAVE) },
        clipboard_include_file: unsafe { IsDlgButtonChecked(hwnd, IDC_CLIPBOARD_FILE) },
        snap_to_windows: unsafe { IsDlgButtonChecked(hwnd, IDC_SNAP_TO_WINDOWS) },
        region_all_displays: unsafe { IsDlgButtonChecked(hwnd, IDC_REGION_ALL_DISPLAYS) },
        launch_at_startup: unsafe { IsDlgButtonChecked(hwnd, IDC_LAUNCH_AT_STARTUP) },
    })
}

fn set_checked(hwnd: HWND, control_id: i32, checked: bool) -> Result<()> {
    // SAFETY: the checkbox belongs to this live settings dialog.
    unsafe {
        CheckDlgButton(
            hwnd,
            control_id,
            if checked { BST_CHECKED } else { BST_UNCHECKED },
        )
    }
    .with_context(|| format!("could not update settings option {control_id}"))
}

fn is_checked(hwnd: HWND, control_id: i32) -> bool {
    // SAFETY: the checkbox belongs to this live settings dialog.
    unsafe { IsDlgButtonChecked(hwnd, control_id) == BST_CHECKED.0 }
}

/// Shows the startup option as the registry currently reports it, including a
/// disable made in Task Manager or Windows Settings.
///
/// # Safety
/// `state` must point to the live dialog state.
unsafe fn initialize_launch_at_startup(hwnd: HWND, state: &mut DialogState) -> Result<()> {
    match autostart::is_enabled_now() {
        Ok(enabled) => {
            state.initial_launch_at_startup = enabled;
            state.launch_at_startup_readable = true;
            set_checked(hwnd, IDC_LAUNCH_AT_STARTUP, enabled)
        }
        Err(_) => {
            state.initial_launch_at_startup = false;
            state.launch_at_startup_readable = false;
            set_checked(hwnd, IDC_LAUNCH_AT_STARTUP, false)?;
            set_control_enabled(hwnd, IDC_LAUNCH_AT_STARTUP, false)
        }
    }
}

/// # Safety
/// `state` must point to the live dialog state.
unsafe fn reset_launch_at_startup(hwnd: HWND, state: &DialogState) -> Result<()> {
    if state.launch_at_startup_readable {
        set_checked(hwnd, IDC_LAUNCH_AT_STARTUP, false)?;
    }
    Ok(())
}

/// Writes the startup option only when the user changed it, so saving other
/// settings never re-enables an entry that Task Manager disabled.
///
/// # Safety
/// `state` must point to the live dialog state.
unsafe fn commit_launch_at_startup(hwnd: HWND, state: &DialogState) -> Result<()> {
    if !state.launch_at_startup_readable {
        return Ok(());
    }
    let desired = is_checked(hwnd, IDC_LAUNCH_AT_STARTUP);
    if desired == state.initial_launch_at_startup {
        return Ok(());
    }
    autostart::set_enabled_for_current_executable(desired)
}

fn update_codec_control_state(hwnd: HWND) -> Result<()> {
    let png_selected = combo_selection(hwnd, IDC_IMAGE_FORMAT)? == 0;
    set_control_enabled(hwnd, IDC_JPEG_QUALITY, !png_selected)?;
    set_control_enabled(hwnd, IDC_JPEG_QUALITY_LABEL, !png_selected)?;
    set_control_enabled(hwnd, IDC_PNG_COMPRESSION, png_selected)?;
    set_control_enabled(hwnd, IDC_PNG_COMPRESSION_LABEL, png_selected)?;
    set_text(
        hwnd,
        IDC_PNG_HELP,
        tr(if png_selected {
            Msg::PngHelp
        } else {
            Msg::JpegHelp
        }),
    )
}

fn normalize_hidden_quality(hwnd: HWND) -> Result<()> {
    if combo_selection(hwnd, IDC_IMAGE_FORMAT)? != 0 {
        return Ok(());
    }
    let quality = read_text(hwnd, IDC_JPEG_QUALITY)
        .ok()
        .and_then(|value| value.trim().parse::<u8>().ok());
    if quality.is_none_or(|quality| !(1..=100).contains(&quality)) {
        set_text(
            hwnd,
            IDC_JPEG_QUALITY,
            &Config::default().jpeg_quality.to_string(),
        )?;
    }
    Ok(())
}

unsafe fn set_pending(hwnd: HWND, pending: bool) {
    for control_id in INTERACTIVE_CONTROLS {
        let _ = set_control_enabled(hwnd, control_id, !pending);
    }
    let _ = set_control_enabled(hwnd, IDCANCEL, !pending);
    if !pending {
        let _ = update_codec_control_state(hwnd);
    }
    let _ = set_text(
        hwnd,
        IDC_SETTINGS_STATUS,
        if pending { tr(Msg::SavingSettings) } else { "" },
    );
}

fn set_control_enabled(hwnd: HWND, control_id: i32, enabled: bool) -> Result<()> {
    // SAFETY: the requested child HWND is used only for EnableWindow.
    let control = unsafe { GetDlgItem(Some(hwnd), control_id) }
        .with_context(|| format!("settings control {control_id} is missing"))?;
    // EnableWindow returns the previous enabled state, not success/failure.
    let _ = unsafe { EnableWindow(control, enabled) };
    Ok(())
}

fn focus_control(hwnd: HWND, control_id: i32) -> Result<()> {
    // SAFETY: the requested child belongs to the live settings dialog. EM_SETSEL
    // is ignored by non-edit controls after they receive focus.
    let control = unsafe { GetDlgItem(Some(hwnd), control_id) }
        .with_context(|| format!("settings control {control_id} is missing"))?;
    let _ = unsafe { SetFocus(Some(control)) };
    let _ = unsafe { SendMessageW(control, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))) };
    Ok(())
}

fn browse_for_directory(hwnd: HWND) -> Result<()> {
    let current = PathBuf::from(OsString::from_wide(&read_text_wide(
        hwnd,
        IDC_AUTOSAVE_DIRECTORY,
    )?));
    let parent = DialogParent(hwnd);
    let mut picker = FileDialog::new()
        .set_parent(&parent)
        .set_title(tr(Msg::ChooseFolderTitle));
    if current.is_dir() {
        picker = picker.set_directory(&current);
    }
    if let Some(directory) = picker.pick_folder() {
        set_path(hwnd, IDC_AUTOSAVE_DIRECTORY, &directory)?;
    }
    Ok(())
}

struct DialogParent(HWND);

impl HasWindowHandle for DialogParent {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        let value = NonZeroIsize::new(hwnd_to_isize(self.0)).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(value));
        // SAFETY: this wrapper is created and used only while the dialog HWND is live.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for DialogParent {
    fn display_handle(&self) -> std::result::Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

fn add_combo_items(hwnd: HWND, control_id: i32, items: &[&str]) -> Result<()> {
    for item in items {
        let wide = wide_string(item);
        // SAFETY: the combo copies this terminated string during the synchronous message.
        let result = unsafe {
            SendDlgItemMessageW(
                hwnd,
                control_id,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wide.as_ptr() as isize),
            )
        };
        if result.0 < 0 {
            bail!("could not populate settings control {control_id}");
        }
    }
    Ok(())
}

fn combo_selection(hwnd: HWND, control_id: i32) -> Result<usize> {
    // SAFETY: this synchronously queries a combo box in the live dialog.
    let result =
        unsafe { SendDlgItemMessageW(hwnd, control_id, CB_GETCURSEL, WPARAM(0), LPARAM(0)) };
    usize::try_from(result.0)
        .with_context(|| format!("settings control {control_id} has no selection"))
}

fn set_combo_selection(hwnd: HWND, control_id: i32, index: usize) -> Result<()> {
    // SAFETY: the index maps to an item inserted during dialog initialization.
    let result =
        unsafe { SendDlgItemMessageW(hwnd, control_id, CB_SETCURSEL, WPARAM(index), LPARAM(0)) };
    if result.0 < 0 {
        bail!("could not select settings control {control_id}");
    }
    Ok(())
}

fn read_text(hwnd: HWND, control_id: i32) -> Result<String> {
    String::from_utf16(&read_text_wide(hwnd, control_id)?)
        .with_context(|| format!("settings control {control_id} contains invalid text"))
}

fn read_text_wide(hwnd: HWND, control_id: i32) -> Result<Vec<u16>> {
    // SAFETY: the child HWND remains owned by the live dialog for both calls.
    let control = unsafe { GetDlgItem(Some(hwnd), control_id) }
        .with_context(|| format!("settings control {control_id} is missing"))?;
    let length = unsafe { GetWindowTextLengthW(control) };
    let capacity = usize::try_from(length)
        .context("settings text is too long")?
        .checked_add(1)
        .context("settings text length overflow")?;
    let mut buffer = vec![0_u16; capacity];
    let copied = unsafe { GetWindowTextW(control, &mut buffer) };
    let copied = usize::try_from(copied).context("settings text length is invalid")?;
    buffer.truncate(copied);
    Ok(buffer)
}

fn set_text(hwnd: HWND, control_id: i32, value: &str) -> Result<()> {
    set_text_wide(hwnd, control_id, value.encode_utf16().collect())
}

fn set_path(hwnd: HWND, control_id: i32, path: &std::path::Path) -> Result<()> {
    set_text_wide(hwnd, control_id, path.as_os_str().encode_wide().collect())
}

fn set_text_wide(hwnd: HWND, control_id: i32, mut value: Vec<u16>) -> Result<()> {
    value.push(0);
    // SAFETY: `value` is terminated and alive for the synchronous copy.
    unsafe { SetDlgItemTextW(hwnd, control_id, PCWSTR(value.as_ptr())) }
        .with_context(|| format!("could not update settings control {control_id}"))?;
    // Screen readers are told about programmatic changes (a recorded shortcut, a reset, a
    // new warning); the standard controls do not always raise the event themselves.
    if let Ok(control) = unsafe { GetDlgItem(Some(hwnd), control_id) } {
        let event = if control_id == IDC_SHORTCUT_HINT {
            EVENT_OBJECT_NAMECHANGE
        } else {
            EVENT_OBJECT_VALUECHANGE
        };
        // SAFETY: plain notification about a live window.
        unsafe { NotifyWinEvent(event, control, OBJID_CLIENT.0, CHILDID_SELF as i32) };
    }
    Ok(())
}

/// Shows the focus rectangles and the underlined Alt letters from the start, instead of only
/// after the first Tab or Alt press, so the keyboard position is never invisible.
unsafe fn make_keyboard_cues_visible(hwnd: HWND) {
    const UIS_CLEAR: usize = 2;
    const UISF_HIDEFOCUS: usize = 1;
    const UISF_HIDEACCEL: usize = 2;
    let _ = SendMessageW(
        hwnd,
        WM_UPDATEUISTATE,
        Some(WPARAM(
            UIS_CLEAR | ((UISF_HIDEFOCUS | UISF_HIDEACCEL) << 16),
        )),
        Some(LPARAM(0)),
    );
}

/// Hover text for the buttons whose label alone ("Reset", "Clear", "Browse...") does not say
/// what they act on, and a hint for the shortcut fields.
unsafe fn add_tooltips(hwnd: HWND) {
    let press = tr(Msg::TipPressShortcut);
    let tips: [(i32, &str); 10] = [
        (IDC_FULLSCREEN_RESET, tr(Msg::TipResetFullscreen)),
        (IDC_REGION_RESET, tr(Msg::TipResetRegion)),
        (IDC_REPEAT_CLEAR, tr(Msg::TipClearRepeat)),
        (IDC_PIN_CLEAR, tr(Msg::TipClearPin)),
        (IDC_BROWSE_DIRECTORY, tr(Msg::ChooseFolderTitle)),
        (IDC_RESTORE_DEFAULTS, tr(Msg::TipRestoreDefaults)),
        (IDC_FULLSCREEN_SHORTCUT, press),
        (IDC_REGION_SHORTCUT, press),
        (IDC_REPEAT_SHORTCUT, press),
        (IDC_PIN_SHORTCUT, press),
    ];
    let Ok(tooltip) = CreateWindowExW(
        WS_EX_TOPMOST,
        TOOLTIPS_CLASSW,
        PCWSTR::null(),
        WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        Some(hwnd),
        None,
        None,
        None,
    ) else {
        return;
    };
    for (id, tip) in tips {
        // The tooltip control keeps its own copy of the text.
        let mut tip = wide_string(tip);
        let Ok(control) = GetDlgItem(Some(hwnd), id) else {
            continue;
        };
        let info = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd,
            uId: control.0 as usize,
            lpszText: PWSTR(tip.as_mut_ptr()),
            ..Default::default()
        };
        let _ = SendMessageW(
            tooltip,
            TTM_ADDTOOLW,
            Some(WPARAM(0)),
            Some(LPARAM((&raw const info) as isize)),
        );
    }
}

/// Moves the dialog to the look the chosen theme, the system setting and high contrast give.
unsafe fn apply_theme(hwnd: HWND, state: *mut DialogState) {
    let appearance = theme::appearance((*state).theme_mode);
    (*state).theme.apply(hwnd, appearance);
}

/// Reads the theme combo box and shows that theme at once, before it is saved.
unsafe fn preview_theme(hwnd: HWND, state: *mut DialogState) {
    if let Ok(index) = combo_selection(hwnd, IDC_THEME) {
        (*state).theme_mode = match index {
            1 => ThemeMode::Light,
            2 => ThemeMode::Dark,
            _ => ThemeMode::System,
        };
        apply_theme(hwnd, state);
    }
}

unsafe fn confirm_discard(hwnd: HWND) -> bool {
    let message = wide_string(tr(Msg::DiscardChanges));
    let title = wide_string(tr(Msg::SettingsTitle));
    MessageBoxW(
        Some(hwnd),
        PCWSTR(message.as_ptr()),
        PCWSTR(title.as_ptr()),
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
    ) == IDYES
}

unsafe fn show_native_error(hwnd: HWND, title: &str, description: &str) {
    let title = wide_string(title);
    let description = wide_string(description);
    let _ = MessageBoxW(
        Some(hwnd),
        PCWSTR(description.as_ptr()),
        PCWSTR(title.as_ptr()),
        MB_OK | MB_ICONERROR,
    );
}

fn wide_string(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn low_word(value: usize) -> i32 {
    i32::from((value & 0xffff) as u16)
}

fn high_word(value: usize) -> u32 {
    u32::from(((value >> 16) & 0xffff) as u16)
}

fn hwnd_to_isize(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

fn hwnd_from_isize(value: isize) -> HWND {
    HWND(value as *mut _)
}

const LABEL_WIDTH: i32 = 96;
const FIELD_WIDTH: i32 = 104;
const BUTTON_WIDTH: i32 = 58;
const RESET_WIDTH: i32 = 42;
const COMBO_WIDTH: i32 = 143;
const LANGUAGE_LABEL_WIDTH: i32 = 40;

/// Dialog layout in dialog units. Add a row here and everything below it
/// moves; nothing is positioned by hand. Every mnemonic letter is unique.
fn settings_spec(language: Language) -> Spec {
    let t = |id: Msg| i18n::text_in(language, id);
    let label = |id: Msg| Cell::new(0, Kind::Label, t(id), Width::Fixed(LABEL_WIDTH));
    let indent = || Cell::new(0, Kind::Spacer, "", Width::Fixed(LABEL_WIDTH));
    let fill = |id, kind, id_text: Msg| Cell::new(id, kind, t(id_text), Width::Fill);
    let blank = |id, kind| Cell::new(id, kind, "", Width::Fill);
    let fixed =
        |id, kind, id_text: Msg, width| Cell::new(id, kind, t(id_text), Width::Fixed(width));
    let combo = |id, width| Cell::new(id, Kind::Combo, "", Width::Fixed(width));
    let recorder = EditStyle::ReadOnly;

    Spec {
        width: 430,
        sections: vec![
            Section::Group(Group {
                title: t(Msg::GroupGeneral),
                rows: vec![
                    Row(vec![fill(
                        IDC_LAUNCH_AT_STARTUP,
                        Kind::Check,
                        Msg::LabelStartup,
                    )]),
                    Row(vec![
                        label(Msg::LabelTrayClick),
                        combo(IDC_TRAY_LEFT_CLICK, COMBO_WIDTH),
                    ]),
                    // Language shares the theme row so the dialog stays as tall as before.
                    Row(vec![
                        label(Msg::LabelTheme),
                        combo(IDC_THEME, COMBO_WIDTH),
                        fixed(0, Kind::Label, Msg::LabelLanguage, LANGUAGE_LABEL_WIDTH),
                        blank(IDC_LANGUAGE, Kind::Combo),
                    ]),
                ],
            }),
            Section::Group(Group {
                title: t(Msg::GroupShortcuts),
                rows: vec![
                    Row(vec![
                        label(Msg::LabelFullscreenShortcut),
                        blank(IDC_FULLSCREEN_SHORTCUT, Kind::Edit(recorder)),
                        fixed(
                            IDC_FULLSCREEN_RESET,
                            Kind::Button,
                            Msg::BtnReset,
                            RESET_WIDTH,
                        ),
                    ]),
                    Row(vec![
                        label(Msg::LabelRegionShortcut),
                        blank(IDC_REGION_SHORTCUT, Kind::Edit(recorder)),
                        fixed(IDC_REGION_RESET, Kind::Button, Msg::BtnReset, RESET_WIDTH),
                    ]),
                    Row(vec![
                        label(Msg::LabelRepeatShortcut),
                        blank(IDC_REPEAT_SHORTCUT, Kind::Edit(recorder)),
                        fixed(IDC_REPEAT_CLEAR, Kind::Button, Msg::BtnClear, RESET_WIDTH),
                    ]),
                    Row(vec![
                        label(Msg::LabelPinShortcut),
                        blank(IDC_PIN_SHORTCUT, Kind::Edit(recorder)),
                        fixed(IDC_PIN_CLEAR, Kind::Button, Msg::BtnClear, RESET_WIDTH),
                    ]),
                    Row(vec![
                        indent(),
                        fill(IDC_SHORTCUT_HINT, Kind::Hint(2), Msg::ShortcutHelp),
                    ]),
                ],
            }),
            Section::Group(Group {
                title: t(Msg::GroupCapture),
                rows: vec![
                    Row(vec![
                        label(Msg::LabelScope),
                        combo(IDC_MONITOR_SCOPE, COMBO_WIDTH),
                        fill(IDC_INCLUDE_CURSOR, Kind::Check, Msg::CheckCursor),
                    ]),
                    // The first check box is as wide as label + field above, so
                    // the second one starts in the same column as "Include mouse cursor".
                    Row(vec![
                        fixed(
                            IDC_REGION_AUTO_COPY,
                            Kind::Check,
                            Msg::CheckAutoCopy,
                            LABEL_WIDTH + COLUMN_GAP + COMBO_WIDTH,
                        ),
                        fill(IDC_REGION_AUTOSAVE, Kind::Check, Msg::CheckAutoSave),
                    ]),
                    Row(vec![fill(0, Kind::Hint(1), Msg::AutoHint)]),
                    Row(vec![fill(IDC_SNAP_TO_WINDOWS, Kind::Check, Msg::CheckSnap)]),
                    Row(vec![fill(
                        IDC_REGION_ALL_DISPLAYS,
                        Kind::Check,
                        Msg::CheckAllDisplays,
                    )]),
                    Row(vec![fill(
                        IDC_CLIPBOARD_FILE,
                        Kind::Check,
                        Msg::CheckCopyFile,
                    )]),
                    Row(vec![fill(0, Kind::Hint(1), Msg::CopyFileHint)]),
                ],
            }),
            Section::Group(Group {
                title: t(Msg::GroupSaving),
                rows: vec![
                    Row(vec![
                        label(Msg::LabelFolder),
                        blank(IDC_AUTOSAVE_DIRECTORY, Kind::Edit(EditStyle::Normal)),
                        fixed(IDC_BROWSE_DIRECTORY, Kind::Button, Msg::BtnBrowse, 55),
                    ]),
                    Row(vec![
                        label(Msg::LabelFormat),
                        combo(IDC_IMAGE_FORMAT, FIELD_WIDTH),
                        fill(IDC_JPEG_QUALITY_LABEL, Kind::Label, Msg::LabelJpegQuality),
                        Cell::new(
                            IDC_JPEG_QUALITY,
                            Kind::Edit(EditStyle::Number),
                            "",
                            Width::Fixed(55),
                        ),
                    ]),
                    Row(vec![
                        fixed(
                            IDC_PNG_COMPRESSION_LABEL,
                            Kind::Label,
                            Msg::LabelPngCompression,
                            LABEL_WIDTH,
                        ),
                        combo(IDC_PNG_COMPRESSION, FIELD_WIDTH),
                    ]),
                    Row(vec![
                        indent(),
                        fill(IDC_PNG_HELP, Kind::Hint(1), Msg::PngHelp),
                    ]),
                ],
            }),
            Section::Row(Row(vec![
                fixed(IDC_RESTORE_DEFAULTS, Kind::Button, Msg::BtnRestore, 82),
                blank(IDC_SETTINGS_STATUS, Kind::Label),
                fixed(IDOK, Kind::DefaultButton, Msg::BtnSave, BUTTON_WIDTH),
                fixed(IDCANCEL, Kind::Button, Msg::BtnCancel, BUTTON_WIDTH),
            ])),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANGUAGES: [Language; 2] = [Language::English, Language::PortugueseBrazil];

    fn spec_cells() -> Vec<Cell> {
        spec_cells_in(Language::English)
    }

    fn spec_cells_in(language: Language) -> Vec<Cell> {
        let layout = rustshot::layout::compute(&settings_spec(language));
        layout.controls().map(|placed| placed.cell).collect()
    }

    #[test]
    fn every_control_the_code_touches_is_in_the_layout() {
        let ids: Vec<i32> = spec_cells().iter().map(|cell| cell.id).collect();
        for id in INTERACTIVE_CONTROLS.into_iter().chain([
            IDC_SETTINGS_STATUS,
            IDC_JPEG_QUALITY_LABEL,
            IDC_PNG_COMPRESSION_LABEL,
            IDC_PNG_HELP,
            IDC_SHORTCUT_HINT,
            IDCANCEL,
        ]) {
            assert!(ids.contains(&id), "control {id} is missing from the layout");
        }
    }

    #[test]
    fn control_ids_are_unique() {
        let mut ids: Vec<i32> = spec_cells()
            .iter()
            .map(|cell| cell.id)
            .filter(|id| *id != 0)
            .collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count);
    }

    #[test]
    fn mnemonics_are_unique_so_every_accelerator_has_one_target() {
        for language in LANGUAGES {
            let mut seen = std::collections::BTreeMap::new();
            for cell in spec_cells_in(language) {
                if let Some(letter) = rustshot::layout::mnemonic(cell.text) {
                    assert!(
                        seen.insert(letter, cell.text).is_none(),
                        "{language:?}: mnemonic {letter} is used twice, including by {:?}",
                        cell.text
                    );
                }
            }
        }
    }

    #[test]
    fn every_label_fits_its_cell_in_both_languages() {
        // A dialog unit is a quarter of the average character width, so text needs about four
        // units a character; check boxes also hold a box and buttons their padding.
        for language in LANGUAGES {
            let layout = rustshot::layout::compute(&settings_spec(language));
            for placed in layout.controls() {
                let cell = placed.cell;
                if cell.text.is_empty() {
                    continue;
                }
                // The PNG hint line is swapped for the JPEG one when JPEG is chosen.
                let mut texts = vec![cell.text];
                if cell.id == IDC_PNG_HELP {
                    texts.push(i18n::text_in(language, Msg::JpegHelp));
                }
                for text in texts {
                    let characters = i32::try_from(text.replace('&', "").chars().count()).unwrap();
                    let (lines, extra) = match cell.kind {
                        Kind::Hint(lines) => (i32::from(lines), 0),
                        Kind::Check => (1, 14),
                        Kind::Button | Kind::DefaultButton => (1, 10),
                        _ => (1, 0),
                    };
                    let capacity = lines * (placed.rect.w - extra);
                    // Ordinary lowercase text averages a little under four units a character;
                    // wrapped hints lose some space at the line ends.
                    let per_ten = if matches!(cell.kind, Kind::Hint(_)) {
                        41
                    } else {
                        37
                    };
                    assert!(
                        characters * per_ten <= capacity * 10,
                        "{language:?}: {:?} needs about {} units but has {capacity}",
                        text,
                        characters * per_ten / 10
                    );
                }
            }
        }
    }

    #[test]
    fn every_field_follows_the_label_that_names_it() {
        // Screen readers (and Alt+letter) take a field's name from the label directly before
        // it in tab order, so no edit or combo box may lack one.
        let cells = spec_cells();
        for (index, cell) in cells.iter().enumerate() {
            if !matches!(cell.kind, Kind::Edit(_) | Kind::Combo) {
                continue;
            }
            let label = cells[..index]
                .iter()
                .rev()
                .find(|earlier| earlier.kind != Kind::Spacer)
                .expect("a field is never the first control");
            assert!(
                label.kind == Kind::Label && !label.text.is_empty(),
                "control {} has no label before it (found {:?})",
                cell.id,
                label.text
            );
        }
    }

    #[test]
    fn tab_order_reads_top_to_bottom_and_left_to_right() {
        let layout = rustshot::layout::compute(&settings_spec(Language::English));
        let stops: Vec<_> = layout
            .controls()
            .filter(|placed| placed.cell.kind.is_tab_stop())
            .collect();
        for pair in stops.windows(2) {
            let (a, b) = (pair[0].rect, pair[1].rect);
            let same_row = a.y < b.bottom() && b.y < a.bottom();
            assert!(
                if same_row { b.x > a.x } else { b.y > a.y },
                "{:?} should come after {:?} in tab order",
                pair[1].cell.text,
                pair[0].cell.text
            );
        }
    }

    #[test]
    fn the_theme_choice_round_trips_and_defaults_to_following_windows() {
        let values = SettingsValues::from_config(&Config::default());
        assert_eq!(values.theme_index, 0);
        for (index, mode) in [
            (0, ThemeMode::System),
            (1, ThemeMode::Light),
            (2, ThemeMode::Dark),
        ] {
            let mut values = SettingsValues::from_config(&Config::default());
            values.theme_index = index;
            assert_eq!(values.into_config().expect("valid").theme, mode);
        }
        let mut values = SettingsValues::from_config(&Config::default());
        values.theme_index = 9;
        assert_eq!(
            values.into_config().expect_err("rejected").control_id,
            IDC_THEME
        );
    }

    #[test]
    fn enter_saves_and_escape_cancels() {
        let cells = spec_cells();
        let default_buttons: Vec<_> = cells
            .iter()
            .filter(|cell| cell.kind == Kind::DefaultButton)
            .collect();
        assert_eq!(default_buttons.len(), 1);
        assert_eq!(default_buttons[0].id, IDOK);
        assert!(cells
            .iter()
            .any(|cell| cell.id == IDCANCEL && cell.kind == Kind::Button));
    }

    #[test]
    fn tab_order_starts_with_the_first_option_and_ends_with_the_buttons() {
        let ids: Vec<i32> = rustshot::layout::compute(&settings_spec(Language::English))
            .controls()
            .filter(|placed| placed.cell.kind.is_tab_stop())
            .map(|placed| placed.cell.id)
            .collect();
        assert_eq!(ids.first(), Some(&IDC_LAUNCH_AT_STARTUP));
        assert_eq!(
            &ids[ids.len() - 3..],
            &[IDC_RESTORE_DEFAULTS, IDOK, IDCANCEL]
        );
    }

    #[test]
    fn shortcut_recorder_builds_canonical_modifier_order() {
        let shortcut = shortcut_from_virtual_key(
            VK_F1 + 10,
            false,
            ShortcutModifiers {
                shift: true,
                control: true,
                ..Default::default()
            },
        )
        .expect("F11 should be recordable");

        assert_eq!(shortcut.as_str(), "shift+control+F11");
    }

    #[test]
    fn shortcut_recorder_supports_ctrl_shift_backspace() {
        let shortcut = shortcut_from_virtual_key(
            VK_BACK,
            false,
            ShortcutModifiers {
                shift: true,
                control: true,
                ..Default::default()
            },
        )
        .expect("Ctrl+Shift+Backspace should be recordable");

        assert_eq!(shortcut.as_str(), "shift+control+Backspace");
    }

    #[test]
    fn shortcut_recorder_supports_more_than_three_simultaneous_keys() {
        let shortcut = shortcut_from_virtual_key(
            VK_BACK,
            false,
            ShortcutModifiers {
                shift: true,
                control: true,
                alt: true,
                ..Default::default()
            },
        )
        .expect("Ctrl+Shift+Alt+Backspace should be recordable");

        assert_eq!(shortcut.as_str(), "shift+control+alt+Backspace");
    }

    #[test]
    fn shortcut_recorder_tracks_multiple_held_modifiers() {
        let mut modifiers = ShortcutModifiers::default();

        assert!(modifiers.set_key(VK_CONTROL, true));
        assert!(modifiers.set_key(VK_SHIFT, true));
        assert_eq!(
            modifiers,
            ShortcutModifiers {
                shift: true,
                control: true,
                ..Default::default()
            }
        );

        assert!(modifiers.set_key(VK_SHIFT, false));
        assert!(!modifiers.shift);
        assert!(modifiers.control);
    }

    #[test]
    fn shortcut_recorder_supports_super_and_extended_keys() {
        let print_screen = shortcut_from_virtual_key(
            VK_SNAPSHOT,
            true,
            ShortcutModifiers {
                super_key: true,
                ..Default::default()
            },
        )
        .expect("Print Screen should be recordable");
        let numpad_enter = shortcut_from_virtual_key(
            VK_RETURN,
            true,
            ShortcutModifiers {
                control: true,
                ..Default::default()
            },
        )
        .expect("extended Enter should be recordable");

        assert_eq!(print_screen.as_str(), "super+PrintScreen");
        assert_eq!(numpad_enter.as_str(), "control+NumpadEnter");
    }

    #[test]
    fn shortcut_recorder_preserves_dialog_navigation() {
        assert!(!wants_all_dialog_keys(
            VK_TAB,
            ShortcutModifiers {
                shift: true,
                ..Default::default()
            }
        ));
        assert!(wants_all_dialog_keys(
            VK_TAB,
            ShortcutModifiers {
                control: true,
                ..Default::default()
            }
        ));
        assert!(!wants_all_dialog_keys(
            VK_F4,
            ShortcutModifiers {
                alt: true,
                ..Default::default()
            }
        ));
    }

    #[test]
    fn unsupported_virtual_keys_are_not_recorded() {
        assert!(shortcut_from_virtual_key(0xff, false, ShortcutModifiers::default()).is_none());
    }

    #[test]
    fn every_config_field_round_trips_through_settings_values() {
        let expected = Config {
            config_version: CURRENT_CONFIG_VERSION,
            fullscreen_shortcut: Shortcut::new("alt+F8").unwrap(),
            region_shortcut: Shortcut::new("control+shift+KeyR").unwrap(),
            repeat_region_shortcut: Some(Shortcut::new("control+alt+shift+F12").unwrap()),
            pin_clipboard_shortcut: None,
            autosave_directory: PathBuf::from(r"C:\Capturas\área com espaços"),
            image_format: ScreenshotFormat::Jpeg,
            jpeg_quality: 73,
            png_compression: PngCompression::Best,
            monitor_scope: MonitorScope::VirtualDesktop,
            include_cursor: false,
            region_auto_copy: true,
            region_autosave: true,
            clipboard_include_file: true,
            snap_to_windows: false,
            region_all_displays: true,
            last_editor_tool: rustshot::config::EditorTool::Pixelate,
            editor_color: rustshot::config::RgbColor::new(12, 34, 56),
            editor_stroke_width: 3,
            tray_left_click: TrayLeftClick::FullScreen,
            theme: ThemeMode::Dark,
            language: rustshot::config::LanguageSetting::PortugueseBrazil,
            first_run_tip_shown: true,
        };

        let actual = SettingsValues::from_config(&expected)
            .into_config()
            .expect("settings values should be valid");

        assert_eq!(actual, expected);
    }

    #[test]
    #[test]
    fn pin_clipboard_shortcut_round_trips_and_can_be_cleared() {
        let mut values = SettingsValues::from_config(&Config::default());
        assert_eq!(values.pin_shortcut, "");
        assert_eq!(
            values.clone().into_config().unwrap().pin_clipboard_shortcut,
            None
        );

        values.pin_shortcut = "Ctrl+Shift+F9".to_owned();
        let saved = values.clone().into_config().unwrap();
        assert_eq!(
            saved.pin_clipboard_shortcut,
            Some(Shortcut::new("control+shift+F9").unwrap())
        );
        assert_eq!(
            SettingsValues::from_config(&saved).pin_shortcut,
            saved
                .pin_clipboard_shortcut
                .as_ref()
                .unwrap()
                .display_label()
        );

        values.pin_shortcut = "  ".to_owned();
        assert_eq!(
            values.clone().into_config().unwrap().pin_clipboard_shortcut,
            None
        );

        values.pin_shortcut = values.repeat_shortcut.clone();
        values.pin_shortcut = "not a shortcut".to_owned();
        assert_eq!(
            values.clone().into_config().unwrap_err().control_id,
            IDC_PIN_SHORTCUT
        );

        // A clash with another shortcut is reported by the shared validation.
        values.pin_shortcut = values.region_shortcut.clone();
        assert!(values.clone().into_config().is_err());
        values.repeat_shortcut = "Alt+F7".to_owned();
        values.pin_shortcut = "Alt+F7".to_owned();
        assert!(values.clone().into_config().is_err());
    }

    #[test]
    fn invalid_quality_is_rejected_even_when_png_is_selected() {
        let mut values = SettingsValues::from_config(&Config::default());
        values.image_format_index = 0;
        values.jpeg_quality = "101".to_owned();

        assert!(values.into_config().is_err());
    }

    #[test]
    fn shortcut_hint_prefers_notice_then_duplicates_then_instructions() {
        let a = Shortcut::new("control+shift+F10").unwrap();
        let b = Shortcut::new("control+shift+F11").unwrap();
        let (text, warning) = shortcut_message(None, Some(&a), Some(&b), None, None);
        assert_eq!(text, tr(Msg::ShortcutHelp));
        assert!(!warning);

        let (text, warning) = shortcut_message(None, Some(&a), Some(&a), None, None);
        assert!(text.contains("Ctrl+Shift+F10") && warning, "{text}");

        assert_eq!(
            shortcut_message(Some("note"), Some(&a), Some(&a), None, None),
            ("note".to_owned(), true)
        );
    }

    #[test]
    fn repeat_shortcut_is_empty_by_default_and_a_clash_is_called_out() {
        let values = SettingsValues::from_config(&Config::default());
        assert_eq!(values.repeat_shortcut, "");
        let saved = values.clone().into_config().expect("valid settings");
        assert_eq!(saved.repeat_region_shortcut, None);

        let mut blank = values.clone();
        blank.repeat_shortcut = "   ".to_owned();
        assert_eq!(blank.into_config().unwrap().repeat_region_shortcut, None);

        let mut clash = values;
        clash.repeat_shortcut = clash.region_shortcut.clone();
        let error = clash
            .into_config()
            .expect_err("clashes with the region shortcut");
        assert!(matches!(
            error.control_id,
            IDC_REGION_SHORTCUT | IDC_REPEAT_SHORTCUT
        ));

        let a = Shortcut::new("control+shift+F10").unwrap();
        let b = Shortcut::new("control+shift+F11").unwrap();
        let (text, warning) = shortcut_message(None, Some(&a), Some(&b), Some(&b), None);
        assert!(warning && text.contains("Ctrl+Shift+F11"), "{text}");
    }

    #[test]
    fn invalid_repeat_shortcut_focuses_its_own_field() {
        let mut values = SettingsValues::from_config(&Config::default());
        values.repeat_shortcut = "not a shortcut".to_owned();
        let error = values.into_config().expect_err("must be rejected");
        assert_eq!(error.control_id, IDC_REPEAT_SHORTCUT);
    }

    #[test]
    fn shortcut_fields_show_the_friendly_form_and_still_save_the_stored_form() {
        let values = SettingsValues::from_config(&Config::default());
        assert_eq!(values.region_shortcut, "Ctrl+Shift+F10");
        let saved = values.into_config().expect("valid settings");
        assert_eq!(saved.region_shortcut, Config::default().region_shortcut);
        assert_eq!(
            saved.fullscreen_shortcut,
            Config::default().fullscreen_shortcut
        );
    }

    #[test]
    fn inline_message_drops_the_modal_heading() {
        let error = SettingsInputError::new(
            IDC_REGION_SHORTCUT,
            "Settings are invalid.\n\nBoth are the same",
        );
        assert_eq!(error.inline_message(), "Both are the same");
    }

    #[test]
    fn duplicate_shortcuts_are_rejected() {
        let mut values = SettingsValues::from_config(&Config::default());
        values.region_shortcut = values.fullscreen_shortcut.clone();

        assert!(values.into_config().is_err());
    }

    #[test]
    fn enum_indices_are_checked() {
        let mut values = SettingsValues::from_config(&Config::default());
        values.monitor_scope_index = usize::MAX;

        assert!(values.into_config().is_err());
    }
}
