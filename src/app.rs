//! Windows application lifecycle and tray event loop.

use std::{
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    thread,
};

use anyhow::{Context, Result};
use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use rustshot::{
    config::{
        config_path, Config, ConfigError, LanguageSetting, MonitorScope, ThemeMode, TrayLeftClick,
    },
    encode::{encode_and_save_atomic, encode_and_save_replace_atomic, EncodeOptions, OutputFormat},
    frame::{Frame, PhysicalPoint, PhysicalRect},
    i18n::{self, text as tr, Language, Msg},
    menu_icons::MenuIcon,
    platform::windows::{
        autostart,
        balloon::{self, BalloonKind},
        capture::{
            capture_monitor_at_with_cursor, capture_region, capture_virtual_desktop_with_cursor,
            current_cursor_position,
        },
        clipboard::{self, copy_to_clipboard, CopyOptions},
        clock::LocalTime,
        pin::{self, pin_frame, PinAction, PinHost},
        print::{print_frame, PrintOutcome},
        theme,
        windows_list::snap_window_rects,
    },
    snap::SnapTargets,
};
use tray_icon::{
    menu::{CheckMenuItem, Icon as MenuBitmap, IconMenuItem, Menu, MenuEvent, PredefinedMenuItem},
    Icon, MouseButton as TrayMouseButton, MouseButtonState, TrayIcon, TrayIconBuilder,
    TrayIconEvent,
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::WindowId,
};

use crate::{
    diagnostics,
    overlay::{EditorPreferences, Overlay, OverlayOutcome},
    settings::{run_settings_dialog, ApplyError, SettingsResponder, SettingsWindowHandle},
};

const MENU_CAPTURE_REGION: &str = "capture-region";
const MENU_CAPTURE_FULLSCREEN: &str = "capture-fullscreen";
const MENU_REPEAT_REGION: &str = "repeat-region";
const MENU_OPEN_SCREENSHOTS: &str = "open-screenshots";
const MENU_OPEN_SETTINGS: &str = "open-settings";
const MENU_DIAGNOSTICS: &str = "diagnostics";
const MENU_CLOSE_PINS: &str = "close-all-pins";
const MENU_QUIT: &str = "quit";
const MENU_LAUNCH_AT_STARTUP: &str = "launch-at-startup";
const MENU_AUTO_COPY: &str = "auto-copy";
const MENU_AUTO_SAVE: &str = "auto-save";

/// App state the tray menu needs at the moment Windows is about to show it.
///
/// Windows opens the popup menu inside the tray window procedure, right after
/// the click event handler returns. Events posted to the event loop would run
/// only after the menu closed, so the handler refreshes the menu directly from
/// these flags, which the event loop keeps current.
static MENU_BUSY: AtomicBool = AtomicBool::new(false);
static MENU_SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
static MENU_HAS_REGION: AtomicBool = AtomicBool::new(false);
/// The configured theme as 0 = follow Windows, 1 = light, 2 = dark.
static MENU_THEME: AtomicU8 = AtomicU8::new(0);
static MENU_AUTO_COPY_ON: AtomicBool = AtomicBool::new(false);
static MENU_AUTO_SAVE_ON: AtomicBool = AtomicBool::new(false);
static MENU_ON_LEFT_CLICK: AtomicBool = AtomicBool::new(false);

/// Menu items whose text or state changes after the tray icon is created.
/// Sets a tray item's label out of line, so the label-setting code is not inlined at every item.
#[inline(never)]
fn set_icon_text(item: &IconMenuItem, text: &str) {
    item.set_text(text);
}

#[inline(never)]
fn set_check_text(item: &CheckMenuItem, text: &str) {
    item.set_text(text);
}

struct TrayMenuItems {
    region: IconMenuItem,
    fullscreen: IconMenuItem,
    repeat: IconMenuItem,
    screenshots: IconMenuItem,
    settings: IconMenuItem,
    auto_copy: CheckMenuItem,
    auto_save: CheckMenuItem,
    startup: CheckMenuItem,
    diagnostics: IconMenuItem,
    quit: IconMenuItem,
    close_pins: IconMenuItem,
    /// Whether `close_pins` is currently part of the menu.
    close_pins_shown: std::cell::Cell<bool>,
}

thread_local! {
    /// Only the event-loop thread owns the native menu, so only it can update it.
    static TRAY_MENU: std::cell::RefCell<Option<TrayMenuItems>> =
        const { std::cell::RefCell::new(None) };
    /// The tray menu itself, so items can be added to and removed from it.
    static TRAY_MENU_HANDLE: std::cell::RefCell<Option<Menu>> = const { std::cell::RefCell::new(None) };
}

/// Reads the effective startup state, logging and treating errors as off.
fn launch_at_startup_enabled() -> bool {
    match autostart::is_enabled_now() {
        Ok(enabled) => enabled,
        Err(error) => {
            diagnostics::record_error(
                "Could not read the launch-at-startup setting",
                &format!("{error:#}"),
            );
            false
        }
    }
}

/// Makes popup menus (the tray's and the pins') follow the theme setting. Cheap unless the
/// theme or the Windows app mode changed since the last menu.
fn apply_menu_theme() {
    theme::update_menu_theme(match MENU_THEME.load(Ordering::Relaxed) {
        1 => ThemeMode::Light,
        2 => ThemeMode::Dark,
        _ => ThemeMode::System,
    });
}

/// Brings the tray menu up to date just before Windows shows it.
fn refresh_tray_menu() {
    let busy = MENU_BUSY.load(Ordering::Relaxed);
    let settings_open = MENU_SETTINGS_OPEN.load(Ordering::Relaxed);
    let startup = launch_at_startup_enabled();
    apply_menu_theme();
    TRAY_MENU.with(|menu| {
        if let Some(items) = menu.borrow().as_ref() {
            items.startup.set_checked(startup);
            items
                .auto_copy
                .set_checked(MENU_AUTO_COPY_ON.load(Ordering::Relaxed));
            items
                .auto_save
                .set_checked(MENU_AUTO_SAVE_ON.load(Ordering::Relaxed));
            items.settings.set_enabled(!busy);
            // Nothing to repeat until a region has been selected in this session.
            items
                .repeat
                .set_enabled(!busy && !settings_open && MENU_HAS_REGION.load(Ordering::Relaxed));
            items.quit.set_enabled(!busy && !settings_open);
            // Quick toggles would be overwritten by an open Settings window.
            items.auto_copy.set_enabled(!settings_open);
            items.auto_save.set_enabled(!settings_open);
            items.startup.set_enabled(!settings_open);
            // "Close all pins" is only in the menu while a pin is open.
            let pins_open = pin::open_count() > 0;
            if pins_open != items.close_pins_shown.get() {
                TRAY_MENU_HANDLE.with(|handle| {
                    if let Some(menu) = handle.borrow().as_ref() {
                        let changed = if pins_open {
                            // Right after "Open screenshot folder".
                            let position = menu
                                .items()
                                .iter()
                                .position(|item| item.id().as_ref() == MENU_OPEN_SCREENSHOTS)
                                .map_or(3, |index| index + 1);
                            menu.insert(&items.close_pins, position)
                        } else {
                            menu.remove(&items.close_pins)
                        };
                        if changed.is_ok() {
                            items.close_pins_shown.set(pins_open);
                        }
                    }
                });
            }
        }
    });
}

fn toggle_launch_at_startup() {
    let enabled = launch_at_startup_enabled();
    if let Err(error) = autostart::set_enabled_for_current_executable(!enabled) {
        show_error(Msg::ErrStartupChange, &format!("{error:#}"));
    }
}

/// Text for the tray icon tooltip: the click action and both shortcuts.
fn tray_tooltip(config: &Config) -> String {
    tray_tooltip_in(i18n::language(), config)
}

fn tray_tooltip_in(language: Language, config: &Config) -> String {
    let text = |id| i18n::text_in(language, id);
    let click = match config.tray_left_click {
        TrayLeftClick::Region => text(Msg::TipClickRegion),
        TrayLeftClick::FullScreen => text(Msg::TipClickFullscreen),
        TrayLeftClick::Menu => text(Msg::TipClickMenu),
    };
    let mut tooltip = format!(
        "RustShot\n{click}\n{}\n{}",
        i18n::format_in(
            language,
            Msg::TipRegion,
            &[&config.region_shortcut.display_label()]
        ),
        i18n::format_in(
            language,
            Msg::TipFullscreen,
            &[&config.fullscreen_shortcut.display_label()]
        ),
    );
    if let Some(repeat) = &config.repeat_region_shortcut {
        tooltip.push('\n');
        tooltip.push_str(&i18n::format_in(
            language,
            Msg::TipRepeat,
            &[&repeat.display_label()],
        ));
    }
    tooltip
}

fn menu_label(name: &str, shortcut: &rustshot::config::Shortcut) -> String {
    format!("{name}\t{}", shortcut.display_label())
}

/// Label for the Repeat last region item, which only shows a shortcut when one is set.
fn repeat_menu_label(shortcut: Option<&rustshot::config::Shortcut>) -> String {
    match shortcut {
        Some(shortcut) => menu_label(tr(Msg::MenuRepeat), shortcut),
        None => tr(Msg::MenuRepeat).to_owned(),
    }
}

#[derive(Clone, Copy)]
enum CaptureKind {
    Fullscreen,
    Region,
}

#[derive(Clone, Copy)]
enum SaveOrigin {
    Autosave,
    Editor,
    /// Saved from a pinned screenshot's menu; no editor is waiting on the result.
    Pin,
}

enum AppEvent {
    HotKey(GlobalHotKeyEvent),
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    CaptureFinished {
        kind: CaptureKind,
        result: Result<Frame, String>,
        /// Windows the region overlay can snap to; empty unless snapping is on.
        snap: SnapTargets,
    },
    /// A repeat of the last region finished capturing.
    RepeatFinished {
        result: Result<Frame, String>,
    },
    SaveFinished {
        origin: SaveOrigin,
        result: Result<PathBuf, String>,
    },
    PrintFinished {
        result: Result<PrintOutcome, String>,
    },
    /// A pinned screenshot's menu asked for its image to be copied or saved.
    PinAction {
        action: PinAction,
        frame: Frame,
    },
    SettingsApply {
        session_id: u64,
        config: Config,
        responder: SettingsResponder,
    },
    SettingsClosed {
        session_id: u64,
        result: Result<(), String>,
    },
}

pub fn run() -> Result<()> {
    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .context("could not create the Windows event loop")?;
    wire_event_sources(&event_loop.create_proxy());

    let (config, config_recovery) = load_initial_config();
    apply_language(config.language);
    let open_settings_on_start = std::env::args_os()
        .skip(1)
        .any(|argument| argument == "--settings");
    let mut app = RustshotApp::new(
        event_loop.create_proxy(),
        config,
        config_recovery,
        open_settings_on_start,
    );
    event_loop
        .run_app(&mut app)
        .context("RustShot's event loop stopped unexpectedly")
}

fn wire_event_sources(proxy: &EventLoopProxy<AppEvent>) {
    let hotkey_proxy = proxy.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |event| {
        let _ = hotkey_proxy.send_event(AppEvent::HotKey(event));
    }));

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(AppEvent::Menu(event));
    }));

    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        // Runs on the event-loop thread inside the tray window procedure, before
        // Windows shows the menu for this click.
        if let TrayIconEvent::Click {
            button,
            button_state: MouseButtonState::Up,
            ..
        } = &event
        {
            let opens_menu = match button {
                TrayMouseButton::Right => true,
                TrayMouseButton::Left => MENU_ON_LEFT_CLICK.load(Ordering::Relaxed),
                _ => false,
            };
            if opens_menu {
                refresh_tray_menu();
            }
        }
        let _ = tray_proxy.send_event(AppEvent::Tray(event));
    }));
}

/// Switches the interface to the language the setting asks for ("auto" follows Windows).
fn apply_language(setting: LanguageSetting) {
    i18n::set_language(Language::resolve(setting, i18n::system_language()));
}

/// Returns the loaded settings and whether the file exists but could not be read.
fn load_initial_config() -> (Config, bool) {
    match Config::load() {
        Ok(config) => {
            if config_path().is_ok_and(|path| !path.exists()) {
                if let Err(error) = config.save() {
                    show_error(Msg::ErrSettingsCreate, &error.to_string());
                }
            }
            (config, false)
        }
        Err(error) => {
            show_error(
                Msg::ErrSettingsLoad,
                &format!("{error}\n\n{}", tr(Msg::SettingsLoadSafeDefaults)),
            );
            (Config::default(), true)
        }
    }
}

fn preserve_unreadable_config() -> Result<()> {
    let path = config_path()?;
    if !path.exists() {
        return Ok(());
    }
    let backup = unused_backup_path(&path);
    std::fs::copy(&path, &backup).with_context(|| {
        format!(
            "could not back up `{}` to `{}`",
            path.display(),
            backup.display()
        )
    })?;
    Ok(())
}

fn unused_backup_path(path: &Path) -> PathBuf {
    let backup = path.with_extension("toml.bak");
    if !backup.exists() {
        return backup;
    }
    path.with_extension(format!("toml.bak.{}", LocalTime::now().compact_seconds()))
}

/// Updates remembered editor choices, persisting them only when the file on
/// disk is readable. After a failed load, saving would replace data this build
/// cannot parse, so the choice stays in memory until Settings is saved.
fn remember_editor_preferences(
    config: &mut Config,
    preferences: EditorPreferences,
    config_recovery: bool,
    save: impl FnOnce(&Config) -> Result<(), ConfigError>,
) -> Result<(), ConfigError> {
    if config.last_editor_tool == preferences.tool
        && config.editor_color == preferences.color
        && config.editor_stroke_width == preferences.stroke_width
    {
        return Ok(());
    }
    config.last_editor_tool = preferences.tool;
    config.editor_color = preferences.color;
    config.editor_stroke_width = preferences.stroke_width;
    if config_recovery {
        return Ok(());
    }
    save(config)
}

struct SettingsSession {
    id: u64,
    window: SettingsWindowHandle,
}

struct RustshotApp {
    proxy: EventLoopProxy<AppEvent>,
    config: Config,
    config_recovery: bool,
    hotkeys: Option<RegisteredHotkeys>,
    tray: Option<TrayIcon>,
    overlay: Option<Overlay>,
    settings_window: Option<SettingsSession>,
    next_settings_session_id: u64,
    open_settings_on_start: bool,
    busy: bool,
    /// The region of the most recent selection, kept in memory only: a stale rectangle from a
    /// previous session could point at monitors that are no longer there.
    last_region: Option<PhysicalRect>,
}

impl RustshotApp {
    fn new(
        proxy: EventLoopProxy<AppEvent>,
        config: Config,
        config_recovery: bool,
        open_settings_on_start: bool,
    ) -> Self {
        Self {
            proxy,
            config,
            config_recovery,
            hotkeys: None,
            tray: None,
            overlay: None,
            settings_window: None,
            next_settings_session_id: 1,
            open_settings_on_start,
            busy: false,
            last_region: None,
        }
    }

    fn initialize(&mut self) {
        if self.tray.is_none() {
            match build_tray_icon(&self.config) {
                Ok(tray) => {
                    self.tray = Some(tray);
                    self.mirror_menu_state();
                }
                Err(error) => show_error(Msg::ErrTrayIcon, &error.to_string()),
            }
        }
        if self.hotkeys.is_none() {
            match RegisteredHotkeys::new(&self.config) {
                Ok(hotkeys) => {
                    self.hotkeys = Some(hotkeys);
                    self.show_first_run_tip();
                }
                Err(error) => self.report_shortcut_failure(&error.to_string()),
            }
        }
        if self.open_settings_on_start {
            self.open_settings_on_start = false;
            self.open_settings_window();
        }
    }

    /// The hidden window that owns the tray icon, for balloon notifications.
    fn tray_window(&self) -> Option<isize> {
        self.tray.as_ref().map(|tray| tray.window_handle() as isize)
    }

    /// Tells the user once, with a tray balloon, that RustShot is running and
    /// which shortcuts to use. The flag is saved so it never repeats.
    fn show_first_run_tip(&mut self) {
        if self.config.first_run_tip_shown {
            return;
        }
        let Some(window) = self.tray_window() else {
            return;
        };
        let text = i18n::format(
            Msg::FirstRunText,
            &[
                &self.config.region_shortcut.display_label(),
                &self.config.fullscreen_shortcut.display_label(),
            ],
        );
        if !balloon::show(window, tr(Msg::FirstRunTitle), &text, BalloonKind::Info) {
            return;
        }
        let mut updated = self.config.clone();
        updated.first_run_tip_shown = true;
        // While the stored file is unreadable it is not ours to overwrite; the
        // tip then stays shown only for this run.
        if !self.config_recovery {
            if let Err(error) = self.persist_settings(&updated) {
                diagnostics::record_error(
                    "Could not remember the first-run tip",
                    &format!("{error:#}"),
                );
            }
        }
        self.config = updated;
    }

    /// Explains a failed shortcut registration without a modal dialog when a
    /// tray balloon is possible.
    fn report_shortcut_failure(&self, detail: &str) {
        diagnostics::record_error("Could not register shortcuts", detail);
        let text = i18n::format(
            Msg::ShortcutsBalloonText,
            &[
                &self.config.region_shortcut.display_label(),
                &self.config.fullscreen_shortcut.display_label(),
            ],
        );
        let shown = self.tray_window().is_some_and(|window| {
            balloon::show(
                window,
                tr(Msg::ShortcutsBalloonTitle),
                &text,
                BalloonKind::Warning,
            )
        });
        if !shown {
            show_error(Msg::ErrShortcuts, &format!("{detail}\n\n{text}"));
        }
    }

    /// Publishes the state the tray menu reads when it is about to open.
    fn mirror_menu_state(&self) {
        MENU_BUSY.store(self.busy || self.overlay.is_some(), Ordering::Relaxed);
        MENU_SETTINGS_OPEN.store(self.settings_window.is_some(), Ordering::Relaxed);
        MENU_HAS_REGION.store(self.last_region.is_some(), Ordering::Relaxed);
        MENU_THEME.store(
            match self.config.theme {
                ThemeMode::System => 0,
                ThemeMode::Light => 1,
                ThemeMode::Dark => 2,
            },
            Ordering::Relaxed,
        );
        MENU_AUTO_COPY_ON.store(self.config.region_auto_copy, Ordering::Relaxed);
        MENU_AUTO_SAVE_ON.store(self.config.region_autosave, Ordering::Relaxed);
        MENU_ON_LEFT_CLICK.store(
            self.config.tray_left_click == TrayLeftClick::Menu,
            Ordering::Relaxed,
        );
    }

    /// Applies tooltip, click behavior, and shortcut labels after Settings change them.
    fn sync_tray(&self) {
        apply_language(self.config.language);
        self.mirror_menu_state();
        if let Some(tray) = &self.tray {
            let _ = tray.set_tooltip(Some(tray_tooltip(&self.config)));
            tray.set_show_menu_on_left_click(self.config.tray_left_click == TrayLeftClick::Menu);
        }
        TRAY_MENU.with(|menu| {
            if let Some(items) = menu.borrow().as_ref() {
                set_icon_text(
                    &items.region,
                    &menu_label(tr(Msg::MenuRegion), &self.config.region_shortcut),
                );
                set_icon_text(
                    &items.fullscreen,
                    &menu_label(tr(Msg::MenuFullscreen), &self.config.fullscreen_shortcut),
                );
                set_icon_text(
                    &items.repeat,
                    &repeat_menu_label(self.config.repeat_region_shortcut.as_ref()),
                );
                // One loop instead of one inlined set_text per item.
                let icons: [(&IconMenuItem, Msg); 5] = [
                    (&items.screenshots, Msg::MenuOpenFolder),
                    (&items.settings, Msg::MenuSettings),
                    (&items.diagnostics, Msg::MenuDiagnostics),
                    (&items.quit, Msg::MenuQuit),
                    (&items.close_pins, Msg::MenuClosePins),
                ];
                for (item, id) in icons {
                    set_icon_text(item, tr(id));
                }
                let checks: [(&CheckMenuItem, Msg); 3] = [
                    (&items.auto_copy, Msg::MenuAutoCopy),
                    (&items.auto_save, Msg::MenuAutoSave),
                    (&items.startup, Msg::MenuStartup),
                ];
                for (item, id) in checks {
                    set_check_text(item, tr(id));
                }
            }
        });
    }

    /// Flips a quick toggle from the tray menu and saves it.
    fn toggle_region_option(&mut self, change: impl FnOnce(&mut Config)) {
        if self.settings_window.is_some() {
            return;
        }
        let mut updated = self.config.clone();
        change(&mut updated);
        // After a failed load the file on disk is not ours to overwrite until
        // the user saves Settings, so the choice stays in memory.
        if self.config_recovery {
            self.config = updated;
            return;
        }
        match self.persist_settings(&updated) {
            Ok(()) => self.config = updated,
            Err(error) => show_error(Msg::ErrSaveSetting, &format!("{error:#}")),
        }
    }

    fn start_capture(&mut self, kind: CaptureKind) {
        if self.busy || self.overlay.is_some() || self.settings_window.is_some() {
            return;
        }
        let scope = self.config.monitor_scope;
        let region_all_displays = self.config.region_all_displays;
        let needs_cursor = match kind {
            CaptureKind::Region => !region_all_displays,
            CaptureKind::Fullscreen => matches!(scope, MonitorScope::CursorMonitor),
        };
        let sampled_cursor = if needs_cursor {
            match current_cursor_position() {
                Ok(position) => Some(position),
                Err(error) => {
                    show_error(Msg::ScreenshotFailed, &error.to_string());
                    return;
                }
            }
        } else {
            None
        };
        self.busy = true;
        let include_cursor = self.config.include_cursor;
        let snap_to_windows = self.config.snap_to_windows && matches!(kind, CaptureKind::Region);
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let result = match kind {
                CaptureKind::Region if region_all_displays => {
                    capture_virtual_desktop_with_cursor(include_cursor)
                }
                CaptureKind::Region => {
                    let cursor = sampled_cursor.expect("region capture samples the cursor");
                    capture_monitor_at_with_cursor(cursor.x(), cursor.y(), include_cursor)
                }
                CaptureKind::Fullscreen => match scope {
                    MonitorScope::CursorMonitor => {
                        let cursor =
                            sampled_cursor.expect("cursor-monitor capture samples the cursor");
                        capture_monitor_at_with_cursor(cursor.x(), cursor.y(), include_cursor)
                    }
                    MonitorScope::VirtualDesktop => {
                        capture_virtual_desktop_with_cursor(include_cursor)
                    }
                },
            }
            // "{:#}" keeps the Windows cause (for example "Access is denied" on the lock screen
            // or a secure desktop) instead of only the outermost context message.
            .map_err(|error| format!("{error:#}"));
            // Enumerated once, right after the capture, so the list matches the frozen
            // screenshot and pointer moves never call into Windows.
            let snap = match (&result, snap_to_windows) {
                (Ok(frame), true) => SnapTargets::from_windows(
                    frame.origin(),
                    frame.width(),
                    frame.height(),
                    &snap_window_rects(),
                ),
                _ => SnapTargets::empty(),
            };
            let _ = proxy.send_event(AppEvent::CaptureFinished { kind, result, snap });
        });
    }

    /// Captures the last selected region again, with no overlay, and applies the region
    /// workflow: copy and/or autosave per the settings, copying when neither is on.
    fn start_repeat_capture(&mut self) {
        if self.busy || self.overlay.is_some() || self.settings_window.is_some() {
            return;
        }
        let Some(region) = self.last_region else {
            self.notify(Msg::NothingToRepeatTitle, tr(Msg::NothingToRepeatText));
            return;
        };
        self.busy = true;
        self.mirror_menu_state();
        let include_cursor = self.config.include_cursor;
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let result =
                capture_region(region, include_cursor).map_err(|error| format!("{error:#}"));
            let _ = proxy.send_event(AppEvent::RepeatFinished { result });
        });
    }

    fn handle_repeat_finished(&mut self, result: Result<Frame, String>) {
        let frame = match result {
            Ok(frame) => frame,
            Err(error) => {
                self.busy = false;
                self.mirror_menu_state();
                show_error(Msg::ErrRepeatRegion, &error);
                return;
            }
        };
        let save = self.config.region_autosave;
        let copy = self.config.region_auto_copy || !save;
        if copy {
            if let Err(error) = copy_to_clipboard(&frame, self.copy_options()) {
                self.busy = false;
                self.mirror_menu_state();
                show_error(Msg::ErrCopy, &error.to_string());
                return;
            }
        }
        if save {
            let destination = next_autosave_path(&self.config);
            self.spawn_save(frame, destination, SaveOrigin::Autosave, false);
        } else {
            self.busy = false;
        }
        self.mirror_menu_state();
    }

    /// A tray balloon when possible, otherwise a message box.
    fn notify(&self, title: Msg, text: &str) {
        let shown = self
            .tray_window()
            .is_some_and(|window| balloon::show(window, tr(title), text, BalloonKind::Info));
        if !shown {
            show_error(title, text);
        }
    }

    /// Remembers what the user just selected so the repeat shortcut can capture it again.
    fn remember_region(&mut self, frame: &Frame) {
        self.last_region = Some(frame.bounds());
        self.mirror_menu_state();
    }

    fn handle_capture_finished(
        &mut self,
        event_loop: &ActiveEventLoop,
        kind: CaptureKind,
        result: Result<Frame, String>,
        snap: SnapTargets,
    ) {
        let frame = match result {
            Ok(frame) => frame,
            Err(error) => {
                self.busy = false;
                show_error(Msg::ScreenshotFailed, &error);
                return;
            }
        };

        match kind {
            CaptureKind::Region => match Overlay::new(
                event_loop,
                frame,
                EditorPreferences {
                    tool: self.config.last_editor_tool,
                    color: self.config.editor_color,
                    stroke_width: self.config.editor_stroke_width,
                },
                self.config.region_auto_copy || self.config.region_autosave,
                snap,
            ) {
                Ok(overlay) => self.overlay = Some(overlay),
                Err(error) => {
                    self.busy = false;
                    show_error(Msg::ErrOpenEditor, &error.to_string());
                }
            },
            CaptureKind::Fullscreen => {
                let destination = next_autosave_path(&self.config);
                self.spawn_save(frame, destination, SaveOrigin::Autosave, false);
            }
        }
    }

    fn spawn_save(
        &self,
        frame: Frame,
        destination: PathBuf,
        origin: SaveOrigin,
        replace_existing: bool,
    ) {
        self.spawn_save_with_options(
            frame,
            destination,
            origin,
            replace_existing,
            EncodeOptions::from(&self.config),
        );
    }

    fn spawn_save_with_options(
        &self,
        frame: Frame,
        destination: PathBuf,
        origin: SaveOrigin,
        replace_existing: bool,
        options: EncodeOptions,
    ) {
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let save_result = if replace_existing {
                encode_and_save_replace_atomic(&frame, options, &destination)
            } else {
                encode_and_save_atomic(&frame, options, &destination)
            };
            let result = save_result
                .map(|()| destination)
                .map_err(|error| error.to_string());
            let _ = proxy.send_event(AppEvent::SaveFinished { origin, result });
        });
    }

    fn spawn_print(&self, frame: Frame) {
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let result = print_frame(&frame, None).map_err(|error| error.to_string());
            let _ = proxy.send_event(AppEvent::PrintFinished { result });
        });
    }

    fn save_as(&mut self, frame: Frame, origin: SaveOrigin) {
        let from_editor = matches!(origin, SaveOrigin::Editor);
        if from_editor {
            self.set_overlay_visible(false);
        }
        let default_options = EncodeOptions::from(&self.config);
        let extension = default_options.format.extension();
        let file_name = format!("{}.{}", screenshot_stem(), extension);
        let dialog = FileDialog::new()
            .set_title(tr(Msg::SaveDialogTitle))
            .set_directory(&self.config.autosave_directory)
            .set_file_name(file_name);
        let dialog = match default_options.format {
            OutputFormat::Png => dialog
                .add_filter(tr(Msg::FilterPng), &["png"])
                .add_filter(tr(Msg::FilterJpeg), &["jpg", "jpeg"]),
            OutputFormat::Jpeg => dialog
                .add_filter(tr(Msg::FilterJpeg), &["jpg", "jpeg"])
                .add_filter(tr(Msg::FilterPng), &["png"]),
        };
        let selected = dialog.save_file();

        let Some(selected) = selected else {
            if from_editor {
                self.set_overlay_visible(true);
            }
            return;
        };
        let selected_format = output_format_from_path(&selected).unwrap_or(default_options.format);
        let mut options = default_options;
        options.format = selected_format;
        let destination = if output_format_from_path(&selected).is_some() {
            selected.clone()
        } else {
            ensure_extension(selected.clone(), selected_format.extension())
        };
        let replace_existing = destination.exists();
        if destination != selected
            && replace_existing
            && MessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title(tr(Msg::ReplaceTitle))
                .set_description(i18n::format(
                    Msg::ReplaceText,
                    &[
                        selected_format.extension(),
                        &destination.display().to_string(),
                    ],
                ))
                .set_buttons(MessageButtons::YesNo)
                .show()
                != MessageDialogResult::Yes
        {
            if from_editor {
                self.set_overlay_visible(true);
            }
            return;
        }
        self.spawn_save_with_options(frame, destination, origin, replace_existing, options);
    }

    fn finish_overlay(&mut self, outcome: OverlayOutcome) {
        match outcome {
            OverlayOutcome::None => {}
            OverlayOutcome::Cancel => {
                self.remember_overlay_preferences();
                self.overlay = None;
                self.busy = false;
            }
            OverlayOutcome::Finish(frame) => {
                self.remember_region(&frame);
                self.finish_region_automatically(frame);
            }
            OverlayOutcome::Save(frame) => {
                self.remember_region(&frame);
                self.save_as(frame, SaveOrigin::Editor);
            }
            OverlayOutcome::Copy(frame) => {
                self.remember_region(&frame);
                self.set_overlay_visible(false);
                match copy_to_clipboard(&frame, self.copy_options()) {
                    Ok(()) => {
                        self.remember_overlay_preferences();
                        self.overlay = None;
                        self.busy = false;
                    }
                    Err(error) => {
                        show_error(Msg::ErrCopy, &error.to_string());
                        self.set_overlay_visible(true);
                    }
                }
            }
            OverlayOutcome::Print(frame) => {
                self.remember_region(&frame);
                self.set_overlay_visible(false);
                self.spawn_print(frame);
            }
            OverlayOutcome::Pin(frame) => {
                self.remember_region(&frame);
                match pin_frame(&frame, self.pin_host()) {
                    Ok(_) => {
                        self.remember_overlay_preferences();
                        self.overlay = None;
                        self.busy = false;
                    }
                    Err(error) => show_error(Msg::ErrPinScreenshot, &format!("{error:#}")),
                }
            }
            OverlayOutcome::Error(error) => {
                self.overlay = None;
                self.busy = false;
                show_error(Msg::EditorFailed, &error);
            }
        }
    }

    /// Pins the image on the clipboard, placed at the mouse pointer.
    fn pin_clipboard_image(&mut self) {
        let frame = match clipboard::read_image_from_clipboard() {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                show_error(Msg::ErrPinClipboard, tr(Msg::ErrPinClipboardEmpty));
                return;
            }
            Err(error) => {
                show_error(Msg::ErrPinClipboard, &format!("{error:#}"));
                return;
            }
        };
        let (x, y) = pin::pointer_placement(frame.width(), frame.height());
        let Ok(frame) = Frame::new(
            PhysicalPoint::new(x, y),
            frame.width(),
            frame.height(),
            frame.into_rgba(),
        ) else {
            return;
        };
        if let Err(error) = pin_frame(&frame, self.pin_host()) {
            show_error(Msg::ErrPinClipboard, &format!("{error:#}"));
        }
    }

    /// What the pinned screenshots call back into. Pins outlive the editor, so this holds
    /// only a proxy and no app state.
    fn pin_host(&self) -> Rc<PinHost> {
        let proxy = self.proxy.clone();
        Rc::new(PinHost {
            on_action: Box::new(move |action, frame| {
                let _ = proxy.send_event(AppEvent::PinAction { action, frame });
            }),
            prepare_menu: Box::new(apply_menu_theme),
        })
    }

    fn handle_pin_action(&mut self, action: PinAction, frame: Frame) {
        match action {
            PinAction::Copy => {
                if let Err(error) = copy_to_clipboard(&frame, self.copy_options()) {
                    show_error(Msg::ErrCopy, &error.to_string());
                }
            }
            PinAction::Save => self.save_as(frame, SaveOrigin::Pin),
        }
    }

    fn finish_region_automatically(&mut self, frame: Frame) {
        if self.config.region_auto_copy {
            if let Err(error) = copy_to_clipboard(&frame, self.copy_options()) {
                show_error(Msg::ErrCopy, &error.to_string());
                return;
            }
        }

        self.remember_overlay_preferences();
        self.overlay = None;
        if self.config.region_autosave {
            let destination = next_autosave_path(&self.config);
            self.spawn_save(frame, destination, SaveOrigin::Autosave, false);
        } else {
            self.busy = false;
        }
    }

    const fn copy_options(&self) -> CopyOptions {
        CopyOptions {
            include_file: self.config.clipboard_include_file,
        }
    }

    fn remember_overlay_preferences(&mut self) {
        let Some(preferences) = self.overlay.as_ref().map(Overlay::editor_preferences) else {
            return;
        };
        if let Err(error) = remember_editor_preferences(
            &mut self.config,
            preferences,
            self.config_recovery,
            Config::save,
        ) {
            show_error(Msg::ErrEditorPrefs, &error.to_string());
        }
    }

    fn set_overlay_visible(&self, visible: bool) {
        if let Some(overlay) = &self.overlay {
            overlay.set_visible(visible);
        }
    }

    fn handle_menu(&mut self, event_loop: &ActiveEventLoop, event: &MenuEvent) {
        match event.id.as_ref() {
            MENU_CAPTURE_REGION => self.start_capture(CaptureKind::Region),
            MENU_CAPTURE_FULLSCREEN => self.start_capture(CaptureKind::Fullscreen),
            MENU_REPEAT_REGION => self.start_repeat_capture(),
            MENU_OPEN_SCREENSHOTS => {
                if let Err(error) = open_path(&self.config.autosave_directory) {
                    show_error(Msg::ErrOpenFolder, &error.to_string());
                }
            }
            MENU_OPEN_SETTINGS => self.open_settings_window(),
            MENU_LAUNCH_AT_STARTUP => toggle_launch_at_startup(),
            MENU_AUTO_COPY => {
                self.toggle_region_option(|config| {
                    config.region_auto_copy = !config.region_auto_copy
                });
            }
            MENU_AUTO_SAVE => {
                self.toggle_region_option(|config| {
                    config.region_autosave = !config.region_autosave
                });
            }
            MENU_DIAGNOSTICS => match diagnostics::write_report(&self.config) {
                Ok(report) => {
                    let directory = report.parent().unwrap_or_else(|| Path::new("."));
                    if let Err(error) = open_path(directory) {
                        show_error(Msg::ErrOpenDiagnostics, &error.to_string());
                    } else {
                        MessageDialog::new()
                            .set_level(MessageLevel::Info)
                            .set_title(tr(Msg::DiagnosticsCreatedTitle))
                            .set_description(i18n::format(
                                Msg::DiagnosticsCreatedText,
                                &[&report.display().to_string()],
                            ))
                            .show();
                    }
                }
                Err(error) => show_error(Msg::ErrCreateDiagnostics, &error.to_string()),
            },
            MENU_CLOSE_PINS => {
                pin::close_all();
            }
            MENU_QUIT => {
                if self.busy || self.settings_window.is_some() {
                    show_error(Msg::BusyTitle, tr(Msg::BusyText));
                } else {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn open_settings_window(&mut self) {
        if let Some(session) = &self.settings_window {
            session.window.focus();
            return;
        }
        // The tray item is disabled while busy; this covers the --settings launch flag.
        if self.busy || self.overlay.is_some() {
            return;
        }

        // Registered shortcuts would swallow the keys pressed in the shortcut
        // fields, so none can be typed again. Captures are ignored while
        // Settings is open anyway; the shortcuts return when it closes.
        self.hotkeys = None;
        let window_handle = SettingsWindowHandle::new();
        let session_id = self.next_settings_session_id;
        self.next_settings_session_id = self.next_settings_session_id.wrapping_add(1);
        self.settings_window = Some(SettingsSession {
            id: session_id,
            window: window_handle.clone(),
        });
        let config = self.config.clone();
        let proxy = self.proxy.clone();
        let spawn_result = thread::Builder::new()
            .name("rustshot-settings".to_owned())
            .spawn(move || {
                let submit_proxy = proxy.clone();
                let result =
                    run_settings_dialog(&config, window_handle, move |config, responder| {
                        if let Err(error) = submit_proxy.send_event(AppEvent::SettingsApply {
                            session_id,
                            config,
                            responder,
                        }) {
                            if let AppEvent::SettingsApply { responder, .. } = error.0 {
                                responder.finish(Err(ApplyError::Failed(
                                    "RustShot's event loop is no longer available".to_owned(),
                                )));
                            }
                        }
                    })
                    .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(AppEvent::SettingsClosed { session_id, result });
            });
        if let Err(error) = spawn_result {
            self.settings_window = None;
            show_error(
                Msg::ErrOpenSettings,
                &i18n::format(Msg::ErrOpenSettingsWindow, &[&error.to_string()]),
            );
        }
    }

    fn apply_settings(&mut self, new_config: Config) -> Result<()> {
        let previous_config = self.config.clone();
        let committed_config = commit_settings(self, &previous_config, new_config)?;
        self.config = committed_config;
        Ok(())
    }

    fn restore_hotkeys(&mut self, config: &Config, should_be_registered: bool) -> Result<()> {
        if !should_be_registered {
            self.hotkeys = None;
            return Ok(());
        }

        let replacement_error = self
            .hotkeys
            .as_mut()
            .and_then(|hotkeys| hotkeys.replace(config).err());
        if replacement_error.is_none() && self.hotkeys.is_some() {
            return Ok(());
        }

        self.hotkeys = None;
        match RegisteredHotkeys::new(config) {
            Ok(hotkeys) => {
                self.hotkeys = Some(hotkeys);
                Ok(())
            }
            Err(recreate_error) => match replacement_error {
                Some(replacement_error) => Err(anyhow::anyhow!(
                    "shortcut rollback failed ({replacement_error}); recreating the previous shortcuts also failed ({recreate_error})"
                )),
                None => Err(recreate_error).context("could not recreate the previous shortcuts"),
            },
        }
    }
}

trait SettingsCommitBackend {
    fn shortcuts_registered(&self) -> bool;
    fn activate_shortcuts(&mut self, config: &Config) -> Result<()>;
    fn persist_settings(&mut self, config: &Config) -> Result<()>;
    fn restore_shortcuts(&mut self, config: &Config, should_be_registered: bool) -> Result<()>;
}

impl SettingsCommitBackend for RustshotApp {
    fn shortcuts_registered(&self) -> bool {
        self.hotkeys
            .as_ref()
            .is_some_and(|hotkeys| hotkeys.registered)
    }

    fn activate_shortcuts(&mut self, config: &Config) -> Result<()> {
        if let Some(hotkeys) = self.hotkeys.as_mut() {
            hotkeys.replace(config)
        } else {
            self.hotkeys = Some(RegisteredHotkeys::new(config)?);
            Ok(())
        }
    }

    fn persist_settings(&mut self, config: &Config) -> Result<()> {
        if self.config_recovery {
            preserve_unreadable_config()?;
        }
        config.save().map_err(anyhow::Error::new)?;
        self.config_recovery = false;
        Ok(())
    }

    fn restore_shortcuts(&mut self, config: &Config, should_be_registered: bool) -> Result<()> {
        self.restore_hotkeys(config, should_be_registered)
    }
}

/// Marks a settings failure caused by Windows refusing the new shortcuts, so
/// the dialog can explain it next to the shortcut fields instead of in a popup.
#[derive(Debug)]
struct ShortcutsRejected;

impl std::fmt::Display for ShortcutsRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "could not activate the new shortcuts; the previous shortcut state was restored",
        )
    }
}

/// The shortcut Windows reported as already taken, if the error says so.
fn rejected_shortcut(error: &anyhow::Error) -> Option<rustshot::config::Shortcut> {
    error
        .chain()
        .find_map(|cause| match cause.downcast_ref::<global_hotkey::Error>() {
            Some(global_hotkey::Error::AlreadyRegistered(hotkey)) => {
                Some(rustshot::config::Shortcut::from(*hotkey))
            }
            _ => None,
        })
}

fn commit_settings(
    backend: &mut impl SettingsCommitBackend,
    previous_config: &Config,
    new_config: Config,
) -> Result<Config> {
    new_config.validate().context("settings are invalid")?;
    let previous_shortcuts_registered = backend.shortcuts_registered();

    if let Err(apply_error) = backend.activate_shortcuts(&new_config) {
        return match backend.restore_shortcuts(previous_config, previous_shortcuts_registered) {
            Ok(()) => Err(apply_error).context(ShortcutsRejected),
            Err(rollback_error) => Err(anyhow::anyhow!(
                "could not activate the new shortcuts ({apply_error}); restoring the previous shortcut state also failed ({rollback_error})"
            )),
        };
    }

    if let Err(save_error) = backend.persist_settings(&new_config) {
        return match backend.restore_shortcuts(previous_config, previous_shortcuts_registered) {
            Ok(()) => Err(save_error)
                .context("could not save settings; the previous shortcut state was restored"),
            Err(rollback_error) => Err(anyhow::anyhow!(
                "could not save settings ({save_error}); restoring the previous shortcut state also failed ({rollback_error})"
            )),
        };
    }

    Ok(new_config)
}

impl ApplicationHandler<AppEvent> for RustshotApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        self.initialize();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::HotKey(event) if event.state == HotKeyState::Pressed => {
                let registered = self.hotkeys.as_ref().filter(|hotkeys| hotkeys.registered);
                let fullscreen_id = registered.map(|hotkeys| hotkeys.fullscreen.id());
                let region_id = registered.map(|hotkeys| hotkeys.region.id());
                let repeat_id = registered.and_then(|hotkeys| hotkeys.repeat.map(|key| key.id()));
                let pin_id = registered.and_then(|hotkeys| hotkeys.pin.map(|key| key.id()));
                if Some(event.id) == fullscreen_id {
                    self.start_capture(CaptureKind::Fullscreen);
                } else if Some(event.id) == region_id {
                    self.start_capture(CaptureKind::Region);
                } else if Some(event.id) == repeat_id {
                    self.start_repeat_capture();
                } else if Some(event.id) == pin_id {
                    self.pin_clipboard_image();
                }
            }
            AppEvent::HotKey(_) => {}
            AppEvent::Menu(event) => self.handle_menu(event_loop, &event),
            AppEvent::Tray(TrayIconEvent::Click {
                button: TrayMouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }) => match self.config.tray_left_click {
                TrayLeftClick::Region => self.start_capture(CaptureKind::Region),
                TrayLeftClick::FullScreen => self.start_capture(CaptureKind::Fullscreen),
                TrayLeftClick::Menu => {}
            },
            AppEvent::Tray(_) => {}
            AppEvent::CaptureFinished { kind, result, snap } => {
                self.handle_capture_finished(event_loop, kind, result, snap);
            }
            AppEvent::RepeatFinished { result } => self.handle_repeat_finished(result),
            AppEvent::SaveFinished { origin, result } => match (origin, result) {
                (SaveOrigin::Autosave, Ok(_)) => self.busy = false,
                (SaveOrigin::Autosave, Err(error)) => {
                    self.busy = false;
                    show_error(Msg::ErrSaveScreenshot, &error);
                }
                (SaveOrigin::Editor, Ok(_)) => {
                    self.remember_overlay_preferences();
                    self.overlay = None;
                    self.busy = false;
                }
                (SaveOrigin::Editor, Err(error)) => {
                    show_error(Msg::ErrSaveScreenshot, &error);
                    self.set_overlay_visible(true);
                }
                (SaveOrigin::Pin, Ok(_)) => {}
                (SaveOrigin::Pin, Err(error)) => show_error(Msg::ErrSaveScreenshot, &error),
            },
            AppEvent::PinAction { action, frame } => self.handle_pin_action(action, frame),
            AppEvent::PrintFinished { result } => match result {
                Ok(PrintOutcome::Printed) => {
                    self.remember_overlay_preferences();
                    self.overlay = None;
                    self.busy = false;
                }
                Ok(PrintOutcome::Cancelled) => self.set_overlay_visible(true),
                Err(error) => {
                    show_error(Msg::ErrPrintScreenshot, &error);
                    self.set_overlay_visible(true);
                }
            },
            AppEvent::SettingsApply {
                session_id,
                config,
                responder,
            } => {
                if self
                    .settings_window
                    .as_ref()
                    .is_some_and(|session| session.id == session_id)
                {
                    let result = self.apply_settings(config).map_err(|error| {
                        if error.downcast_ref::<ShortcutsRejected>().is_some() {
                            diagnostics::record_error("Shortcuts rejected", &format!("{error:#}"));
                            ApplyError::ShortcutsRejected(rejected_shortcut(&error))
                        } else {
                            ApplyError::Failed(format!("{error:#}"))
                        }
                    });
                    if result.is_ok() {
                        self.sync_tray();
                    }
                    responder.finish(result);
                }
            }
            AppEvent::SettingsClosed { session_id, result } => {
                if self
                    .settings_window
                    .as_ref()
                    .is_some_and(|session| session.id == session_id)
                {
                    self.settings_window = None;
                    if self.hotkeys.is_none() {
                        match RegisteredHotkeys::new(&self.config) {
                            Ok(hotkeys) => self.hotkeys = Some(hotkeys),
                            Err(error) => self.report_shortcut_failure(&error.to_string()),
                        }
                    }
                    if let Err(error) = result {
                        show_error(Msg::SettingsWindowFailed, &error);
                    }
                }
            }
        }
        self.mirror_menu_state();
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let outcome = self
            .overlay
            .as_mut()
            .filter(|overlay| overlay.window_id() == window_id)
            .map_or(OverlayOutcome::None, |overlay| overlay.handle_event(event));
        self.finish_overlay(outcome);
        self.mirror_menu_state();
    }
}

struct RegisteredHotkeys {
    manager: GlobalHotKeyManager,
    fullscreen: HotKey,
    region: HotKey,
    /// Optional shortcut that captures the last region again.
    repeat: Option<HotKey>,
    /// Optional shortcut that pins the clipboard image.
    pin: Option<HotKey>,
    registered: bool,
}

impl RegisteredHotkeys {
    fn new(config: &Config) -> Result<Self> {
        let manager = GlobalHotKeyManager::new().context("could not initialize global hotkeys")?;
        let (fullscreen, region, repeat, pin) = parse_hotkeys(config)?;
        manager
            .register_all(&hotkey_list(fullscreen, region, repeat, pin))
            .with_context(|| {
                format!(
                    "Windows rejected one of the shortcuts ({}) because another application may already use it",
                    shortcut_summary(config)
                )
            })?;
        Ok(Self {
            manager,
            fullscreen,
            region,
            repeat,
            pin,
            registered: true,
        })
    }

    fn replace(&mut self, config: &Config) -> Result<()> {
        let (fullscreen, region, repeat, pin) = parse_hotkeys(config)?;
        if self.registered
            && fullscreen == self.fullscreen
            && region == self.region
            && repeat == self.repeat
            && pin == self.pin
        {
            return Ok(());
        }

        let previous = hotkey_list(self.fullscreen, self.region, self.repeat, self.pin);
        let replacement = hotkey_list(fullscreen, region, repeat, pin);
        let replacement_manager =
            GlobalHotKeyManager::new().context("could not reinitialize global hotkeys")?;
        let previous_manager = std::mem::replace(&mut self.manager, replacement_manager);
        // Destroying the old manager's hidden window atomically releases all
        // hotkeys associated with it, avoiding partial sequential unregisters.
        drop(previous_manager);
        self.registered = false;

        if let Err(error) = self.manager.register_all(&replacement) {
            // register_all can fail after registering its first item. Best
            // effort cleanup prevents that partial replacement from lingering.
            let _ = self.manager.unregister_all(&replacement);
            let rollback = self.manager.register_all(&previous);
            return match rollback {
                Ok(()) => {
                    self.registered = true;
                    Err(error).with_context(|| {
                        format!("Windows rejected one of the shortcuts ({})", shortcut_summary(config))
                    })
                }
                Err(rollback_error) => Err(anyhow::anyhow!(
                    "Windows rejected the new shortcuts ({error}) and restoring the previous shortcuts also failed ({rollback_error})"
                )),
            };
        }

        self.fullscreen = fullscreen;
        self.region = region;
        self.repeat = repeat;
        self.pin = pin;
        self.registered = true;
        Ok(())
    }
}

type ParsedHotkeys = (HotKey, HotKey, Option<HotKey>, Option<HotKey>);

fn parse_hotkeys(config: &Config) -> Result<ParsedHotkeys> {
    let fullscreen = config
        .fullscreen_shortcut
        .as_hotkey()
        .context("invalid full-screen shortcut")?;
    let region = config
        .region_shortcut
        .as_hotkey()
        .context("invalid region shortcut")?;
    let repeat = config
        .repeat_region_shortcut
        .as_ref()
        .map(|shortcut| shortcut.as_hotkey())
        .transpose()
        .context("invalid repeat-region shortcut")?;
    let pin = config
        .pin_clipboard_shortcut
        .as_ref()
        .map(|shortcut| shortcut.as_hotkey())
        .transpose()
        .context("invalid pin-clipboard shortcut")?;
    Ok((fullscreen, region, repeat, pin))
}

fn hotkey_list(
    fullscreen: HotKey,
    region: HotKey,
    repeat: Option<HotKey>,
    pin: Option<HotKey>,
) -> Vec<HotKey> {
    let mut keys = vec![fullscreen, region];
    keys.extend(repeat);
    keys.extend(pin);
    keys
}

fn shortcut_summary(config: &Config) -> String {
    let mut summary = format!("{}, {}", config.fullscreen_shortcut, config.region_shortcut);
    if let Some(repeat) = &config.repeat_region_shortcut {
        summary.push_str(&format!(", {repeat}"));
    }
    if let Some(pin) = &config.pin_clipboard_shortcut {
        summary.push_str(&format!(", {pin}"));
    }
    summary
}

fn build_tray_icon(config: &Config) -> Result<TrayIcon> {
    let menu = Menu::new();
    let region = IconMenuItem::with_id(
        MENU_CAPTURE_REGION,
        menu_label(tr(Msg::MenuRegion), &config.region_shortcut),
        true,
        menu_icon(MenuIcon::Region),
        None,
    );
    let fullscreen = IconMenuItem::with_id(
        MENU_CAPTURE_FULLSCREEN,
        menu_label(tr(Msg::MenuFullscreen), &config.fullscreen_shortcut),
        true,
        menu_icon(MenuIcon::FullScreen),
        None,
    );
    let repeat = IconMenuItem::with_id(
        MENU_REPEAT_REGION,
        repeat_menu_label(config.repeat_region_shortcut.as_ref()),
        false,
        menu_icon(MenuIcon::Repeat),
        None,
    );
    let screenshots = IconMenuItem::with_id(
        MENU_OPEN_SCREENSHOTS,
        tr(Msg::MenuOpenFolder),
        true,
        menu_icon(MenuIcon::Folder),
        None,
    );
    let settings = IconMenuItem::with_id(
        MENU_OPEN_SETTINGS,
        tr(Msg::MenuSettings),
        true,
        menu_icon(MenuIcon::Settings),
        None,
    );
    let auto_copy = CheckMenuItem::with_id(
        MENU_AUTO_COPY,
        tr(Msg::MenuAutoCopy),
        true,
        config.region_auto_copy,
        None,
    );
    let auto_save = CheckMenuItem::with_id(
        MENU_AUTO_SAVE,
        tr(Msg::MenuAutoSave),
        true,
        config.region_autosave,
        None,
    );
    let startup = CheckMenuItem::with_id(
        MENU_LAUNCH_AT_STARTUP,
        tr(Msg::MenuStartup),
        true,
        launch_at_startup_enabled(),
        None,
    );
    let diagnostics = IconMenuItem::with_id(
        MENU_DIAGNOSTICS,
        tr(Msg::MenuDiagnostics),
        true,
        menu_icon(MenuIcon::Report),
        None,
    );
    let close_pins =
        IconMenuItem::with_id(MENU_CLOSE_PINS, tr(Msg::MenuClosePins), true, None, None);
    let quit = IconMenuItem::with_id(
        MENU_QUIT,
        tr(Msg::MenuQuit),
        true,
        menu_icon(MenuIcon::Quit),
        None,
    );
    menu.append_items(&[
        &region,
        &fullscreen,
        &repeat,
        &PredefinedMenuItem::separator(),
        &screenshots,
        &settings,
        &PredefinedMenuItem::separator(),
        &auto_copy,
        &auto_save,
        &startup,
        &PredefinedMenuItem::separator(),
        &diagnostics,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;
    TRAY_MENU.with(|items| {
        *items.borrow_mut() = Some(TrayMenuItems {
            region,
            fullscreen,
            repeat,
            screenshots,
            settings,
            auto_copy,
            auto_save,
            startup,
            diagnostics,
            quit,
            close_pins,
            close_pins_shown: std::cell::Cell::new(false),
        });
    });
    TRAY_MENU_HANDLE.with(|handle| *handle.borrow_mut() = Some(menu.clone()));

    TrayIconBuilder::new()
        .with_tooltip(tray_tooltip(config))
        .with_menu(Box::new(menu))
        // The library opens the menu on left click by default, which would show
        // it on top of the capture. Only the "Show the menu" action wants that.
        .with_menu_on_left_click(config.tray_left_click == TrayLeftClick::Menu)
        .with_icon(rustshot_icon()?)
        .build()
        .context("Windows rejected the RustShot tray icon")
}

/// The 16x16 bitmap for a menu entry. A failure only means no icon is shown.
fn menu_icon(icon: MenuIcon) -> Option<MenuBitmap> {
    let size = rustshot::menu_icons::SIZE as u32;
    MenuBitmap::from_rgba(icon.rgba(), size, size).ok()
}

fn rustshot_icon() -> Result<Icon> {
    // build.rs decodes resources/rustshot-tray.png to raw RGBA.
    const RGBA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustshot-tray.rgba"));
    let (width, height): (u32, u32) = include!(concat!(env!("OUT_DIR"), "/rustshot-tray-size.rs"));
    Icon::from_rgba(RGBA.to_vec(), width, height)
        .context("Windows rejected the embedded RustShot tray icon")
}

fn next_autosave_path(config: &Config) -> PathBuf {
    let extension = config.image_format.extension();
    let stem = screenshot_stem();
    for suffix in 0_u32..10_000 {
        let name = if suffix == 0 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}_{suffix}.{extension}")
        };
        let path = config.autosave_directory.join(name);
        if !path.exists() {
            return path;
        }
    }
    config
        .autosave_directory
        .join(format!("{stem}_{}.{}", std::process::id(), extension))
}

fn screenshot_stem() -> String {
    format!("Rustshot_{}", LocalTime::now().file_name_millis())
}

fn ensure_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    let matches = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension));
    if !matches {
        path.set_extension(extension);
    }
    path
}

fn output_format_from_path(path: &Path) -> Option<OutputFormat> {
    let extension = path.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("png") {
        Some(OutputFormat::Png)
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        Some(OutputFormat::Jpeg)
    } else {
        None
    }
}

fn open_path(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("could not create `{}`", path.display()))?;
    Command::new(explorer_path(std::env::var_os("SystemRoot"))?)
        .arg(path)
        .spawn()
        .with_context(|| format!("could not open `{}`", path.display()))?;
    Ok(())
}

/// Resolves `explorer.exe` under the Windows directory. A bare name would let
/// `CreateProcess` search the application directory and `PATH` first.
fn explorer_path(system_root: Option<std::ffi::OsString>) -> Result<PathBuf> {
    let system_root = system_root.context("the SystemRoot environment variable is not set")?;
    Ok(PathBuf::from(system_root).join("explorer.exe"))
}

/// Shows an error dialog titled in the current language; the log line stays English.
fn show_error(title: Msg, description: &str) {
    diagnostics::record_error(i18n::text_in(Language::English, title), description);
    MessageDialog::new()
        .set_level(MessageLevel::Error)
        .set_title(tr(title))
        .set_description(description)
        .show();
}

#[cfg(test)]
mod tests {
    use super::{
        commit_settings, ensure_extension, output_format_from_path, remember_editor_preferences,
        unused_backup_path, OutputFormat, SettingsCommitBackend,
    };
    use anyhow::{bail, Result};
    use rustshot::config::{Config, EditorTool, RgbColor};
    use std::path::PathBuf;

    use crate::overlay::EditorPreferences;

    fn unix_nanos() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    }

    #[derive(Default)]
    struct FakeSettingsBackend {
        registered: bool,
        fail_activate: bool,
        fail_persist: bool,
        fail_restore: bool,
        operations: Vec<&'static str>,
        restored_registration_state: Option<bool>,
    }

    impl SettingsCommitBackend for FakeSettingsBackend {
        fn shortcuts_registered(&self) -> bool {
            self.registered
        }

        fn activate_shortcuts(&mut self, _config: &Config) -> Result<()> {
            self.operations.push("activate");
            if self.fail_activate {
                bail!("activation failed");
            }
            self.registered = true;
            Ok(())
        }

        fn persist_settings(&mut self, _config: &Config) -> Result<()> {
            self.operations.push("persist");
            if self.fail_persist {
                bail!("persistence failed");
            }
            Ok(())
        }

        fn restore_shortcuts(
            &mut self,
            _config: &Config,
            should_be_registered: bool,
        ) -> Result<()> {
            self.operations.push("restore");
            self.restored_registration_state = Some(should_be_registered);
            if self.fail_restore {
                bail!("rollback failed");
            }
            self.registered = should_be_registered;
            Ok(())
        }
    }

    #[test]
    fn save_extension_matches_the_selected_encoder() {
        assert_eq!(
            ensure_extension(PathBuf::from("capture.png"), "jpg"),
            PathBuf::from("capture.jpg")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("capture"), "png"),
            PathBuf::from("capture.png")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("capture.PNG"), "png"),
            PathBuf::from("capture.PNG")
        );
    }

    #[test]
    fn save_format_follows_the_extension_selected_in_the_dialog() {
        assert_eq!(
            output_format_from_path(std::path::Path::new("capture.png")),
            Some(OutputFormat::Png)
        );
        assert_eq!(
            output_format_from_path(std::path::Path::new("capture.JPEG")),
            Some(OutputFormat::Jpeg)
        );
        assert_eq!(
            output_format_from_path(std::path::Path::new("capture.unsupported")),
            None
        );
    }

    #[test]
    fn unreadable_config_is_not_overwritten_by_editor_preferences() {
        let directory = std::env::temp_dir().join(format!(
            "rustshot-app-test-{}-{}",
            std::process::id(),
            unix_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.toml");
        let unreadable = "config_version = 2\n";
        std::fs::write(&path, unreadable).unwrap();

        let mut config = Config::default();
        let preferences = EditorPreferences {
            tool: EditorTool::Arrow,
            color: RgbColor::new(1, 2, 3),
            stroke_width: 2,
        };
        remember_editor_preferences(&mut config, preferences, true, |config| {
            config.save_to(&path)
        })
        .unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), unreadable);
        assert_eq!(config.last_editor_tool, EditorTool::Arrow);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn readable_config_persists_editor_preferences() {
        let mut config = Config::default();
        let mut saved = None;
        let preferences = EditorPreferences {
            tool: EditorTool::Arrow,
            color: RgbColor::new(1, 2, 3),
            stroke_width: 2,
        };
        remember_editor_preferences(&mut config, preferences, false, |config| {
            saved = Some(config.clone());
            Ok(())
        })
        .unwrap();

        assert_eq!(saved.as_ref(), Some(&config));
        assert_eq!(config.editor_color, RgbColor::new(1, 2, 3));
    }

    #[test]
    fn unused_backup_path_never_replaces_an_existing_backup() {
        let directory = std::env::temp_dir().join(format!(
            "rustshot-backup-test-{}-{}",
            std::process::id(),
            unix_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.toml");
        assert_eq!(unused_backup_path(&path), directory.join("config.toml.bak"));

        std::fs::write(directory.join("config.toml.bak"), b"older").unwrap();
        assert_ne!(unused_backup_path(&path), directory.join("config.toml.bak"));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn settings_commit_validates_before_side_effects() {
        let previous = Config::default();
        let mut invalid = previous.clone();
        invalid.jpeg_quality = 0;
        let mut backend = FakeSettingsBackend::default();

        assert!(commit_settings(&mut backend, &previous, invalid).is_err());
        assert!(backend.operations.is_empty());
    }

    #[test]
    fn settings_commit_activates_then_persists() {
        let previous = Config::default();
        let mut candidate = previous.clone();
        candidate.jpeg_quality = 77;
        let mut backend = FakeSettingsBackend {
            registered: true,
            ..Default::default()
        };

        let committed = commit_settings(&mut backend, &previous, candidate.clone())
            .expect("valid settings should commit");

        assert_eq!(committed, candidate);
        assert_eq!(backend.operations, ["activate", "persist"]);
    }

    #[test]
    fn activation_failure_restores_previous_shortcuts() {
        let previous = Config::default();
        let mut backend = FakeSettingsBackend {
            registered: true,
            fail_activate: true,
            ..Default::default()
        };

        let error = commit_settings(&mut backend, &previous, previous.clone())
            .expect_err("activation failure should abort");

        assert_eq!(backend.operations, ["activate", "restore"]);
        assert_eq!(backend.restored_registration_state, Some(true));
        assert!(error
            .to_string()
            .contains("previous shortcut state was restored"));
    }

    #[test]
    fn persistence_failure_restores_an_initially_unregistered_state() {
        let previous = Config::default();
        let mut backend = FakeSettingsBackend {
            fail_persist: true,
            ..Default::default()
        };

        let error = commit_settings(&mut backend, &previous, previous.clone())
            .expect_err("persistence failure should abort");

        assert_eq!(backend.operations, ["activate", "persist", "restore"]);
        assert_eq!(backend.restored_registration_state, Some(false));
        assert!(!backend.registered);
        assert!(error
            .to_string()
            .contains("previous shortcut state was restored"));
    }

    #[test]
    fn rollback_failure_is_reported_with_the_original_failure() {
        let previous = Config::default();
        let mut backend = FakeSettingsBackend {
            registered: true,
            fail_persist: true,
            fail_restore: true,
            ..Default::default()
        };

        let error = commit_settings(&mut backend, &previous, previous.clone())
            .expect_err("double failure should abort");
        let description = error.to_string();

        assert!(description.contains("persistence failed"));
        assert!(description.contains("rollback failed"));
    }

    #[test]
    fn tray_tooltip_names_the_click_action_and_both_shortcuts() {
        use rustshot::config::TrayLeftClick;
        let mut config = Config::default();
        let tooltip = super::tray_tooltip(&config);
        assert!(tooltip.contains("Click: capture a region"), "{tooltip}");
        assert!(tooltip.contains("Region: Ctrl+Shift+F10"), "{tooltip}");
        assert!(tooltip.contains("Full screen: Ctrl+Shift+F11"), "{tooltip}");
        config.tray_left_click = TrayLeftClick::Menu;
        assert!(super::tray_tooltip(&config).contains("Click: open the menu"));
        // Windows truncates tray tooltips at 127 UTF-16 units.
        assert!(super::tray_tooltip(&config).encode_utf16().count() < 128);
    }

    #[test]
    fn portuguese_tray_tooltip_names_the_click_and_fits_with_every_line_present() {
        use rustshot::{
            config::{Shortcut, TrayLeftClick},
            i18n::Language,
        };
        let config = Config {
            tray_left_click: TrayLeftClick::FullScreen,
            repeat_region_shortcut: Some(Shortcut::new("control+shift+F12").unwrap()),
            ..Config::default()
        };
        let tooltip = super::tray_tooltip_in(Language::PortugueseBrazil, &config);
        assert!(
            tooltip.contains("Clique: capturar a tela inteira"),
            "{tooltip}"
        );
        assert!(tooltip.contains("Região: Ctrl+Shift+F10"), "{tooltip}");
        assert!(
            tooltip.contains("Tela inteira: Ctrl+Shift+F11"),
            "{tooltip}"
        );
        assert!(tooltip.contains("Repetir: Ctrl+Shift+F12"), "{tooltip}");
        // Windows truncates tray tooltips at 127 UTF-16 units.
        assert!(tooltip.encode_utf16().count() < 128, "{tooltip}");
    }

    #[test]
    fn tray_menu_labels_show_the_shortcut_after_a_tab() {
        let config = Config::default();
        assert_eq!(
            super::menu_label("Capture &region", &config.region_shortcut),
            "Capture &region\tCtrl+Shift+F10"
        );
    }

    #[test]
    fn explorer_is_resolved_under_the_system_root() {
        assert_eq!(
            super::explorer_path(Some(r"C:\Windows".into())).unwrap(),
            PathBuf::from(r"C:\Windows\explorer.exe")
        );
        assert!(super::explorer_path(None).is_err());
    }

    #[test]
    fn build_time_tray_icon_matches_the_embedded_png() {
        let decoded = ::image::load_from_memory_with_format(
            include_bytes!("../resources/rustshot-tray.png"),
            ::image::ImageFormat::Png,
        )
        .unwrap()
        .to_rgba8();
        let size: (u32, u32) = include!(concat!(env!("OUT_DIR"), "/rustshot-tray-size.rs"));
        assert_eq!(size, decoded.dimensions());
        assert_eq!(
            include_bytes!(concat!(env!("OUT_DIR"), "/rustshot-tray.rgba")).as_slice(),
            decoded.as_raw().as_slice()
        );
    }
}
