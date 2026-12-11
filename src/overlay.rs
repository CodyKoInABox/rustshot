//! Full-screen region selection and allocation-conscious annotation window.

mod paint;

use std::{borrow::Cow, mem::size_of, num::NonZeroU32, rc::Rc};

use anyhow::{Context as _, Result};
use paint::Clip;
use rustshot::{
    annotation::{
        draw_text_bgrx_clipped, measure_text, text_bgrx_bounds, Annotation, AnnotationDocument,
        Bounds, Color, Point, StrokeStyle,
    },
    config::{EditorTool, RgbColor},
    frame::{Frame, PhysicalPoint, PhysicalRect},
    i18n::{text as tr, Msg},
    raster,
    snap::{SnapState, SnapTargets},
};
use softbuffer::{Context, Surface};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM},
    UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW},
};
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::ActiveEventLoop,
    keyboard::{Key, ModifiersState, NamedKey},
    platform::windows::WindowAttributesExtWindows,
    raw_window_handle::{HasWindowHandle as _, RawWindowHandle},
    window::{CursorIcon, Window, WindowId, WindowLevel},
};

const MIN_SELECTION_SIZE: u32 = 3;
const MIN_OBJECT_SIZE: f32 = 3.0;
const HANDLE_RADIUS: i32 = 5;
const HANDLE_HIT_RADIUS: f32 = 9.0;
const TOOLBAR_PADDING: i32 = 4;
const TOOLBAR_GAP: i32 = 8;
const TOOLBAR_BUTTONS: usize = 22;
const TOOLBAR_COLUMNS: usize = 11;
const DEFAULT_BUTTON_SIZE: i32 = 38;
const MIN_BUTTON_SIZE: i32 = 24;
/// Narrower buttons skip the corner shortcut letter instead of crowding the icon.
const MIN_LETTER_BUTTON_SIZE: i32 = 32;
/// Overlay background brightness outside the selection, in percent.
const DIM_BRIGHTNESS: u8 = 42;

const PALETTE: [Color; 12] = [
    Color::rgba(255, 64, 64, 255),
    Color::rgba(255, 140, 0, 255),
    Color::rgba(255, 196, 0, 255),
    Color::rgba(40, 205, 90, 255),
    Color::rgba(0, 200, 200, 255),
    Color::rgba(45, 135, 255, 255),
    Color::rgba(150, 90, 255, 255),
    Color::rgba(255, 105, 180, 255),
    Color::WHITE,
    Color::rgba(160, 160, 160, 255),
    Color::rgba(70, 70, 70, 255),
    Color::BLACK,
];
const STROKE_WIDTHS: [f32; 4] = [2.0, 4.0, 7.0, 11.0];
const TEXT_SIZES: [f32; 4] = [14.0, 18.0, 24.0, 32.0];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditorPreferences {
    pub tool: EditorTool,
    pub color: RgbColor,
    pub stroke_width: u8,
}

/// Result of one overlay event.
pub enum OverlayOutcome {
    None,
    Cancel,
    /// Region selected while an automatic post-capture action is configured.
    Finish(Frame),
    Save(Frame),
    Copy(Frame),
    Print(Frame),
    /// Pin the image to the screen and close the editor.
    Pin(Frame),
    Error(String),
}

/// Owns the temporary screen-sized window and one active edit session.
pub struct Overlay {
    window: Rc<Window>,
    _context: Context<Rc<Window>>,
    surface: Surface<Rc<Window>, Rc<Window>>,
    source: Frame,
    cursor: PixelPoint,
    selection_anchor: Option<PixelPoint>,
    selection_cursor: Option<PixelPoint>,
    editor: Option<Editor>,
    modifiers: ModifiersState,
    preferences: EditorPreferences,
    finish_after_selection: bool,
    hovered_button: Option<ToolbarButton>,
    hovered_item: Option<PopupItem>,
    /// Whether the presentation buffer still holds the frame described by
    /// `frame_ops`. Softbuffer keeps the Windows DIB between presents, so the
    /// next frame can repaint just what differs. False means unknown contents.
    buffer_valid: bool,
    /// Set when only a pointer move or typing requested the redraw, so
    /// presenting just the changed area is enough.
    damage_only: bool,
    /// Display list of the frame in the buffer (selection or editor), diffed
    /// against the next frame's to find the pixels to repaint (see the `paint`
    /// module).
    frame_ops: Vec<paint::PaintOp>,
    /// The display list before that, kept only to reuse its allocation.
    spare_ops: Vec<paint::PaintOp>,
    /// Window snapping: the windows captured when the overlay opened plus hover/click state.
    snap: SnapState,
    /// How many times the window was put back on the captured area after Windows moved or
    /// resized it (for example a DPI change while it spans monitors). Capped so a window the
    /// system keeps adjusting cannot cause a resize loop.
    realign_attempts: u8,
}

/// Largest number of corrections per overlay; one or two normally suffice.
const MAX_REALIGN_ATTEMPTS: u8 = 4;

/// Whether the overlay window no longer sits exactly on the captured area. Pointer and paint
/// coordinates are screenshot pixels, so any offset or size change would misalign the selection.
fn geometry_differs(
    expected_origin: PhysicalPoint,
    expected_size: PhysicalSize<u32>,
    position: Option<PhysicalPosition<i32>>,
    size: PhysicalSize<u32>,
) -> bool {
    // A hidden or minimized window can report an empty size; nothing to correct then.
    if size.width == 0 || size.height == 0 {
        return false;
    }
    size != expected_size
        || position.is_some_and(|position| {
            position.x != expected_origin.x() || position.y != expected_origin.y()
        })
}

impl Overlay {
    pub fn new(
        event_loop: &ActiveEventLoop,
        source: Frame,
        preferences: EditorPreferences,
        finish_after_selection: bool,
        snap: SnapTargets,
    ) -> Result<Self> {
        let origin = source.origin();
        let attributes = Window::default_attributes()
            .with_title("Rustshot")
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_skip_taskbar(true)
            .with_position(PhysicalPosition::new(origin.x(), origin.y()))
            .with_inner_size(PhysicalSize::new(source.width(), source.height()))
            .with_visible(false)
            .with_active(true);

        let window = Rc::new(
            event_loop
                .create_window(attributes)
                .context("could not create the region selection window")?,
        );
        window.set_cursor(CursorIcon::Crosshair);
        let context = Context::new(window.clone())
            .map_err(|error| anyhow::anyhow!("could not initialize software rendering: {error}"))?;
        let surface = Surface::new(&context, window.clone()).map_err(|error| {
            anyhow::anyhow!("could not create the region selection surface: {error}")
        })?;

        let mut overlay = Self {
            window,
            _context: context,
            surface,
            source,
            cursor: PixelPoint::default(),
            selection_anchor: None,
            selection_cursor: None,
            editor: None,
            modifiers: ModifiersState::empty(),
            preferences,
            finish_after_selection,
            hovered_button: None,
            hovered_item: None,
            buffer_valid: false,
            damage_only: false,
            frame_ops: Vec::new(),
            spare_ops: Vec::new(),
            snap: SnapState::new(snap),
            realign_attempts: 0,
        };

        // A GDI-presented window has no content until the first present (a hidden window's
        // device context is clipped away, so presenting before showing is lost). Show it and
        // paint the dimmed screenshot in the same call, before returning to the event loop, so
        // the compositor's first frame of the window already has the picture instead of the
        // unpainted window the event loop would otherwise show until its first redraw message.
        overlay.window.set_visible(true);
        overlay.window.focus_window();
        overlay.draw()?;
        Ok(overlay)
    }

    /// Puts the window back over the captured area if Windows moved or resized it.
    fn keep_window_on_capture(&mut self) {
        if self.realign_attempts >= MAX_REALIGN_ATTEMPTS {
            return;
        }
        let origin = self.source.origin();
        let size = PhysicalSize::new(self.source.width(), self.source.height());
        if !geometry_differs(
            origin,
            size,
            self.window.outer_position().ok(),
            self.window.inner_size(),
        ) {
            return;
        }
        self.realign_attempts += 1;
        self.window
            .set_outer_position(PhysicalPosition::new(origin.x(), origin.y()));
        let _ = self.window.request_inner_size(size);
    }

    #[must_use]
    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn owner_hwnd(&self) -> Result<HWND> {
        let handle = self
            .window
            .window_handle()
            .context("could not access the region editor window handle")?;
        match handle.as_raw() {
            RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
            _ => anyhow::bail!("region editor is not backed by a Windows window"),
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.window.set_visible(visible);
        if visible {
            self.window.focus_window();
            self.window.request_redraw();
        }
    }

    #[must_use]
    pub fn editor_preferences(&self) -> EditorPreferences {
        self.editor
            .as_ref()
            .map_or(self.preferences, Editor::preferences)
    }

    /// Handles input and returns an export action when the session is done.
    pub fn handle_event(&mut self, mut event: WindowEvent) -> OverlayOutcome {
        if let WindowEvent::ScaleFactorChanged {
            inner_size_writer, ..
        } = &mut event
        {
            // Windows suggests a rescaled size when the window's DPI changes (a window that
            // spans monitors, or one opened on a monitor with another scale). The captured
            // pixels never change size, so keep the window exactly as large as the screenshot.
            let _ = inner_size_writer
                .request_inner_size(PhysicalSize::new(self.source.width(), self.source.height()));
        }
        match event {
            WindowEvent::CloseRequested => OverlayOutcome::Cancel,
            WindowEvent::Moved(_) => {
                self.keep_window_on_capture();
                OverlayOutcome::None
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.keep_window_on_capture();
                let scale = self.window.scale_factor();
                if let Some(editor) = &mut self.editor {
                    editor.ui_scale = scale;
                }
                self.buffer_valid = false;
                self.window.request_redraw();
                OverlayOutcome::None
            }
            WindowEvent::RedrawRequested => match self.draw() {
                Ok(()) => OverlayOutcome::None,
                Err(error) => OverlayOutcome::Error(error.to_string()),
            },
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                OverlayOutcome::None
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pointer = PixelPoint::from_position(position);
                self.cursor = if self.editor.is_some() {
                    pointer.clamp_to_pixels(&self.source)
                } else {
                    pointer.clamp_to_edges(&self.source)
                };
                let previous_hover = self.hovered_button;
                self.hovered_button = self.toolbar_button_at(self.cursor);
                let previous_item = self.hovered_item;
                self.hovered_item = self.popup_item_at(self.cursor);
                self.update_pointer_cursor();
                let interaction_changed = if self.editor.is_some() {
                    self.update_gesture()
                } else if let Some(anchor) = self.selection_anchor {
                    let mut changed = self.selection_cursor != Some(self.cursor);
                    self.selection_cursor = Some(self.cursor);
                    // Moving past the click slop turns a window click into a free drag.
                    changed |= self
                        .snap
                        .pointer_moved((self.cursor.x, self.cursor.y), Some((anchor.x, anchor.y)));
                    changed
                } else {
                    self.snap
                        .pointer_moved((self.cursor.x, self.cursor.y), None)
                };
                let changed = interaction_changed
                    || previous_hover != self.hovered_button
                    || previous_item != self.hovered_item;
                if changed {
                    self.damage_only = true;
                    self.window.request_redraw();
                }
                OverlayOutcome::None
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => self.handle_left_button(state),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => self.handle_right_button(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => {
                let draft_text = |overlay: &Self| {
                    overlay
                        .editor
                        .as_ref()
                        .and_then(|editor| editor.text_draft.as_ref())
                        .map(|draft| draft.text.clone())
                };
                let before = draft_text(self);
                let outcome = self.handle_key(&event.logical_key, event.text.as_deref());
                let after = draft_text(self);
                if before.is_some() && after.is_some() && before != after {
                    // Typing redraws only the text box, so present just the changed area.
                    self.damage_only = true;
                }
                outcome
            }
            _ => OverlayOutcome::None,
        }
    }

    fn handle_left_button(&mut self, state: ElementState) -> OverlayOutcome {
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.text_draft.is_some())
        {
            return OverlayOutcome::None;
        }
        if self.editor.is_none() {
            return self.handle_selection_button(state);
        }

        match state {
            ElementState::Pressed => {
                if self.popup_open() {
                    if let Some(item) = self.popup_item_at(self.cursor) {
                        return self.pick_popup_item(item);
                    }
                    if self.toolbar_button_at(self.cursor).is_none() {
                        // A click beside the popup closes it; one on its padding is ignored.
                        if !self.popup_contains(self.cursor) {
                            self.close_popup();
                        }
                        return OverlayOutcome::None;
                    }
                }
                if let Some(button) = self.toolbar_button_at(self.cursor) {
                    return self.activate_toolbar(button);
                }
                match self.begin_gesture() {
                    Ok(changed) => {
                        if changed {
                            self.window.request_redraw();
                        }
                        OverlayOutcome::None
                    }
                    Err(error) => OverlayOutcome::Error(error.to_string()),
                }
            }
            ElementState::Released => match self.commit_gesture() {
                Ok(()) => OverlayOutcome::None,
                Err(error) => OverlayOutcome::Error(error.to_string()),
            },
        }
    }

    fn handle_right_button(&mut self) -> OverlayOutcome {
        if self.toolbar_button_at(self.cursor) != Some(ToolbarButton::Color) {
            return OverlayOutcome::None;
        }
        match self.choose_custom_color() {
            Ok(true) => {
                self.window.request_redraw();
                OverlayOutcome::None
            }
            Ok(false) => OverlayOutcome::None,
            Err(error) => OverlayOutcome::Error(error.to_string()),
        }
    }

    fn handle_selection_button(&mut self, state: ElementState) -> OverlayOutcome {
        match state {
            ElementState::Pressed => {
                self.selection_anchor = Some(self.cursor);
                self.selection_cursor = Some(self.cursor);
                self.snap.pressed();
                self.window.request_redraw();
                OverlayOutcome::None
            }
            ElementState::Released => {
                let Some(anchor) = self.selection_anchor.take() else {
                    return OverlayOutcome::None;
                };
                // A click (no real drag) on a highlighted window selects that window.
                let selection = match self.snap.released() {
                    Some(window) => Some(PixelRect {
                        x: window.x,
                        y: window.y,
                        width: window.width,
                        height: window.height,
                    }),
                    None => PixelRect::between(anchor, self.cursor),
                };
                let Some(selection) = selection else {
                    self.selection_cursor = None;
                    self.window.request_redraw();
                    return OverlayOutcome::None;
                };
                if selection.width < MIN_SELECTION_SIZE || selection.height < MIN_SELECTION_SIZE {
                    self.selection_cursor = None;
                    self.window.request_redraw();
                    return OverlayOutcome::None;
                }

                if self.finish_after_selection {
                    return match self.crop_source(selection) {
                        Ok(frame) => OverlayOutcome::Finish(frame),
                        Err(error) => OverlayOutcome::Error(error.to_string()),
                    };
                }

                match self.create_editor(selection) {
                    Ok(editor) => {
                        self.editor = Some(editor);
                        self.selection_cursor = None;
                        self.window.request_redraw();
                        OverlayOutcome::None
                    }
                    Err(error) => OverlayOutcome::Error(error.to_string()),
                }
            }
        }
    }

    /// What the selection phase shows: the window about to be snapped to, or the free drag.
    fn pending_selection(&self) -> Option<PixelRect> {
        if let Some(window) = self.snap.highlighted(self.selection_anchor.is_some()) {
            return Some(PixelRect {
                x: window.x,
                y: window.y,
                width: window.width,
                height: window.height,
            });
        }
        self.selection_anchor
            .zip(self.selection_cursor)
            .and_then(|(anchor, cursor)| PixelRect::between(anchor, cursor))
    }

    fn crop_source(&self, selection: PixelRect) -> Result<Frame> {
        let source_origin = self.source.origin();
        let x = source_origin
            .x()
            .checked_add(selection.x)
            .context("selection x coordinate overflowed")?;
        let y = source_origin
            .y()
            .checked_add(selection.y)
            .context("selection y coordinate overflowed")?;
        let crop_rect =
            PhysicalRect::new(PhysicalPoint::new(x, y), selection.width, selection.height)
                .context("selection rectangle is invalid")?;
        self.source
            .crop(crop_rect)
            .context("could not crop the selected pixels")
    }

    fn create_editor(&self, selection: PixelRect) -> Result<Editor> {
        let frame = self.crop_source(selection)?;

        Ok(Editor {
            selection,
            frame,
            document: AnnotationDocument::new(),
            tool: Tool::from_preference(self.preferences.tool),
            color: Color::rgba(
                self.preferences.color.red,
                self.preferences.color.green,
                self.preferences.color.blue,
                255,
            ),
            width_index: usize::from(self.preferences.stroke_width.min(3)),
            gesture: None,
            crop_gesture: None,
            text_draft: None,
            selected: None,
            manipulation_base: None,
            committed_preview: None,
            ui_scale: self.window.scale_factor(),
            popup: None,
            region_changes: Vec::new(),
            presentation_revision: 0,
        })
    }

    fn handle_key(&mut self, key: &Key, text: Option<&str>) -> OverlayOutcome {
        if matches!(key, Key::Named(NamedKey::Escape)) {
            return self.handle_escape();
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.text_draft.is_some())
        {
            return self.handle_text_key(key, text);
        }

        if self.editor.is_none() {
            // While a region is being dragged out or a window is highlighted, F pins it
            // where it is, without opening the editor.
            if character_is(key, "f") && !self.modifiers.control_key() && !self.modifiers.alt_key()
            {
                if let Some(selection) = self.pending_selection().filter(|selection| {
                    selection.width >= MIN_SELECTION_SIZE && selection.height >= MIN_SELECTION_SIZE
                }) {
                    return match self.crop_source(selection) {
                        Ok(frame) => OverlayOutcome::Pin(frame),
                        Err(error) => OverlayOutcome::Error(error.to_string()),
                    };
                }
            }
            return OverlayOutcome::None;
        }
        if !matches!(
            key,
            Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super)
        ) {
            self.close_popup();
        }

        if self.modifiers.control_key() {
            let edit = if character_is(key, "z") {
                // Ctrl+Shift+Z is the usual redo chord next to Ctrl+Y.
                if self.modifiers.shift_key() {
                    self.editor.as_mut().map(|editor| editor.redo(&self.source))
                } else {
                    self.editor.as_mut().map(|editor| editor.undo(&self.source))
                }
            } else if character_is(key, "y") {
                self.editor.as_mut().map(|editor| editor.redo(&self.source))
            } else if character_is(key, "c") {
                return self.export(ExportKind::Copy);
            } else if character_is(key, "s") {
                return self.export(ExportKind::Save);
            } else if character_is(key, "p") {
                return self.export(ExportKind::Print);
            } else {
                None
            };
            if let Some(edit) = edit {
                return self.finish_document_edit(edit);
            }
            return OverlayOutcome::None;
        }

        if let Key::Named(named) = key {
            if let Some((dx, dy)) = arrow_nudge(*named, self.modifiers.shift_key()) {
                let edit =
                    self.editor
                        .as_mut()
                        .expect("editor checked above")
                        .nudge(dx, dy, &self.source);
                return self.finish_document_edit(edit);
            }
        }

        let tool = Tool::ALL
            .into_iter()
            .find(|tool| character_is(key, tool.shortcut()));
        if let Some(tool) = tool {
            self.editor.as_mut().expect("editor checked above").tool = tool;
        } else if character_is(key, "u") {
            let edit = self
                .editor
                .as_mut()
                .expect("editor checked above")
                .undo(&self.source);
            return self.finish_document_edit(edit);
        } else if character_is(key, "y") {
            let edit = self
                .editor
                .as_mut()
                .expect("editor checked above")
                .redo(&self.source);
            return self.finish_document_edit(edit);
        } else if character_is(key, "x") {
            let edit = self.editor.as_mut().expect("editor checked above").clear();
            return self.finish_document_edit(edit);
        } else if character_is(key, "s") {
            return self.export(ExportKind::Save);
        } else if character_is(key, "c") {
            return self.export(ExportKind::Copy);
        } else if character_is(key, "o") {
            return self.export(ExportKind::Print);
        } else if character_is(key, "f") {
            return self.export(ExportKind::Pin);
        } else if character_is(key, "k") {
            if self.modifiers.shift_key() {
                return match self.choose_custom_color() {
                    Ok(_) => OverlayOutcome::None,
                    Err(error) => OverlayOutcome::Error(error.to_string()),
                };
            }
            let edit = self
                .editor
                .as_mut()
                .expect("editor checked above")
                .cycle_color();
            return self.finish_document_edit(edit);
        } else if matches!(key, Key::Named(NamedKey::Delete)) {
            let edit = self
                .editor
                .as_mut()
                .expect("editor checked above")
                .delete_selected();
            return self.finish_document_edit(edit);
        } else if matches!(key, Key::Named(NamedKey::Enter)) {
            return self.export(ExportKind::Copy);
        } else {
            return OverlayOutcome::None;
        }

        self.window.request_redraw();
        OverlayOutcome::None
    }

    /// Esc backs out one level at a time: popup or text draft, then an active
    /// drag, then the selected object, and only then the whole capture.
    fn handle_escape(&mut self) -> OverlayOutcome {
        let Some(editor) = &mut self.editor else {
            return OverlayOutcome::Cancel;
        };
        match editor.escape() {
            Ok(EscapeStep::Quit) => OverlayOutcome::Cancel,
            Ok(_) => {
                self.hovered_item = None;
                self.window.request_redraw();
                OverlayOutcome::None
            }
            Err(error) => OverlayOutcome::Error(error.to_string()),
        }
    }

    fn handle_text_key(&mut self, key: &Key, text: Option<&str>) -> OverlayOutcome {
        let editor = self.editor.as_mut().expect("text input requires an editor");
        if matches!(key, Key::Named(NamedKey::Enter)) {
            if self.modifiers.shift_key() {
                editor
                    .text_draft
                    .as_mut()
                    .expect("draft checked")
                    .text
                    .push('\n');
                self.window.request_redraw();
                return OverlayOutcome::None;
            }
            let edit = editor.commit_text_draft();
            return self.finish_document_edit(edit);
        }
        if matches!(key, Key::Named(NamedKey::Backspace)) {
            editor
                .text_draft
                .as_mut()
                .expect("draft checked")
                .text
                .pop();
            self.window.request_redraw();
            return OverlayOutcome::None;
        }
        if !self.modifiers.control_key() && !self.modifiers.super_key() {
            if let Some(text) = text.filter(|value| !value.chars().any(char::is_control)) {
                editor
                    .text_draft
                    .as_mut()
                    .expect("draft checked")
                    .text
                    .push_str(text);
                self.window.request_redraw();
            }
        }
        OverlayOutcome::None
    }

    fn begin_gesture(&mut self) -> Result<bool> {
        let Some(editor) = &mut self.editor else {
            return Ok(false);
        };
        if editor.tool == Tool::Crop {
            return Ok(editor.begin_crop(self.cursor));
        }
        if editor.tool == Tool::Select {
            if let Some(handle) = editor.region_handle_at(self.cursor) {
                return Ok(editor.begin_region_drag(self.cursor, handle));
            }
        }
        if !editor.selection.contains(self.cursor) {
            return Ok(false);
        }
        let point = editor.selection.to_annotation_point(self.cursor);
        let tool = editor.tool;
        if tool == Tool::Select {
            return editor.begin_object_transform(point);
        }
        if tool == Tool::Eraser {
            let changed = editor.erase_at(point)?;
            return Ok(changed);
        }
        if tool == Tool::Eyedropper {
            let offset = (usize::try_from(self.cursor.y).unwrap_or_default()
                * usize::try_from(self.source.width()).unwrap_or_default()
                + usize::try_from(self.cursor.x).unwrap_or_default())
                * 4;
            if let Some(pixel) = self.source.rgba().get(offset..offset + 3) {
                editor.color = Color::rgba(pixel[0], pixel[1], pixel[2], 255);
                editor.tool = Tool::Pen;
                return Ok(true);
            }
            return Ok(false);
        }
        if tool == Tool::Text {
            editor.text_draft = Some(TextDraft::new(
                point,
                None,
                editor.color,
                editor.text_size(),
            ));
            return Ok(true);
        }
        let style = editor.style()?;
        let shape = match tool {
            Tool::Pen | Tool::Highlighter => GestureShape::Path(vec![point]),
            Tool::Line
            | Tool::Arrow
            | Tool::Rectangle
            | Tool::Ellipse
            | Tool::Redact
            | Tool::Pixelate
            | Tool::Callout => GestureShape::Segment {
                start: point,
                current: point,
            },
            Tool::Select | Tool::Text | Tool::Eraser | Tool::Crop | Tool::Eyedropper => {
                return Ok(false)
            }
        };
        editor.gesture = Some(Gesture { tool, style, shape });
        Ok(true)
    }

    fn update_gesture(&mut self) -> bool {
        let Some(editor) = &mut self.editor else {
            return false;
        };
        if editor.crop_gesture.is_some() {
            return editor.update_crop(self.cursor, self.source.width(), self.source.height());
        }
        let point = editor.selection.to_annotation_point_clamped(self.cursor);
        editor.update_gesture(point)
    }

    fn commit_gesture(&mut self) -> Result<()> {
        let Some(editor) = &mut self.editor else {
            return Ok(());
        };
        let changed = if editor.crop_gesture.is_some() {
            editor.commit_crop(&self.source)?
        } else {
            editor.commit_active_gesture()?
        };
        if changed {
            self.window.request_redraw();
        }
        Ok(())
    }

    fn finish_document_edit(&mut self, edit: Result<bool>) -> OverlayOutcome {
        match edit {
            Ok(true) => {
                self.window.request_redraw();
                OverlayOutcome::None
            }
            Ok(false) => OverlayOutcome::None,
            Err(error) => OverlayOutcome::Error(error.to_string()),
        }
    }

    fn popup_open(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.popup.is_some())
    }

    fn popup_layout(&self) -> Option<PopupLayout> {
        self.editor.as_ref()?.popup_layout(
            self.source.width(),
            self.source.height(),
            self.window.scale_factor(),
        )
    }

    fn popup_item_at(&self, point: PixelPoint) -> Option<PopupItem> {
        self.popup_layout()?.item_at(point)
    }

    fn popup_contains(&self, point: PixelPoint) -> bool {
        self.popup_layout()
            .is_some_and(|layout| layout.contains(point))
    }

    fn close_popup(&mut self) {
        if let Some(editor) = &mut self.editor {
            if editor.popup.take().is_some() {
                self.hovered_item = None;
                self.window.request_redraw();
            }
        }
    }

    fn pick_popup_item(&mut self, item: PopupItem) -> OverlayOutcome {
        self.close_popup();
        let Some(editor) = &mut self.editor else {
            return OverlayOutcome::None;
        };
        match item {
            PopupItem::Swatch(index) => {
                if let Some(color) = PALETTE.get(index) {
                    editor.color = *color;
                }
            }
            PopupItem::Width(index) => {
                if index < STROKE_WIDTHS.len() {
                    editor.width_index = index;
                }
            }
            PopupItem::Custom => {
                return match self.choose_custom_color() {
                    Ok(_) => OverlayOutcome::None,
                    Err(error) => OverlayOutcome::Error(error.to_string()),
                };
            }
        }
        let edit = match editor.selected {
            Some(selected) => editor.restyle_selected(selected),
            None => Ok(true),
        };
        self.finish_document_edit(edit)
    }

    fn toolbar_button_at(&self, point: PixelPoint) -> Option<ToolbarButton> {
        let editor = self.editor.as_ref()?;
        editor
            .toolbar_layout(
                self.source.width(),
                self.source.height(),
                self.window.scale_factor(),
            )
            .button_at(point)
    }

    fn activate_toolbar(&mut self, button: ToolbarButton) -> OverlayOutcome {
        let export = match button {
            ToolbarButton::Save => Some(ExportKind::Save),
            ToolbarButton::Copy => Some(ExportKind::Copy),
            ToolbarButton::Print => Some(ExportKind::Print),
            ToolbarButton::Pin => Some(ExportKind::Pin),
            _ => None,
        };
        if let Some(export) = export {
            return self.export(export);
        }

        let Some(editor) = &mut self.editor else {
            return OverlayOutcome::None;
        };
        if !matches!(button, ToolbarButton::Color | ToolbarButton::Width) {
            editor.popup = None;
        }
        match button {
            ToolbarButton::Select => editor.tool = Tool::Select,
            ToolbarButton::Pen => editor.tool = Tool::Pen,
            ToolbarButton::Highlighter => editor.tool = Tool::Highlighter,
            ToolbarButton::Line => editor.tool = Tool::Line,
            ToolbarButton::Arrow => editor.tool = Tool::Arrow,
            ToolbarButton::Rectangle => editor.tool = Tool::Rectangle,
            ToolbarButton::Ellipse => editor.tool = Tool::Ellipse,
            ToolbarButton::Text => editor.tool = Tool::Text,
            ToolbarButton::Callout => editor.tool = Tool::Callout,
            ToolbarButton::Redact => editor.tool = Tool::Redact,
            ToolbarButton::Pixelate => editor.tool = Tool::Pixelate,
            ToolbarButton::Eraser => editor.tool = Tool::Eraser,
            ToolbarButton::Crop => editor.tool = Tool::Crop,
            ToolbarButton::Eyedropper => editor.tool = Tool::Eyedropper,
            ToolbarButton::Undo => {
                let edit = editor.undo(&self.source);
                return self.finish_document_edit(edit);
            }
            ToolbarButton::Redo => {
                let edit = editor.redo(&self.source);
                return self.finish_document_edit(edit);
            }
            ToolbarButton::Color => editor.toggle_popup(PopupKind::Color),
            ToolbarButton::Width => editor.toggle_popup(PopupKind::Width),
            ToolbarButton::Save
            | ToolbarButton::Copy
            | ToolbarButton::Print
            | ToolbarButton::Pin => {
                unreachable!("export buttons were handled above")
            }
        }
        self.window.request_redraw();
        OverlayOutcome::None
    }

    #[allow(unsafe_code)]
    fn choose_custom_color(&mut self) -> Result<bool> {
        let owner = self.owner_hwnd()?;
        let Some(editor) = &mut self.editor else {
            return Ok(false);
        };
        let mut custom = [COLORREF(0); 16];
        let rgb = u32::from(editor.color.red())
            | (u32::from(editor.color.green()) << 8)
            | (u32::from(editor.color.blue()) << 16);
        let mut chooser = CHOOSECOLORW {
            lStructSize: u32::try_from(size_of::<CHOOSECOLORW>())
                .context("color dialog structure size overflow")?,
            hwndOwner: owner,
            rgbResult: COLORREF(rgb),
            lpCustColors: custom.as_mut_ptr(),
            Flags: CC_FULLOPEN | CC_RGBINIT,
            lCustData: LPARAM(0),
            ..Default::default()
        };
        // SAFETY: the structure and custom-color buffer remain valid for the modal call.
        if !unsafe { ChooseColorW(&mut chooser) }.as_bool() {
            return Ok(false);
        }
        let value = chooser.rgbResult.0;
        editor.color = Color::rgba(
            (value & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            ((value >> 16) & 0xff) as u8,
            255,
        );
        if let Some(selected) = editor.selected {
            editor.restyle_selected(selected)?;
        }
        self.window.request_redraw();
        Ok(true)
    }

    fn export(&mut self, kind: ExportKind) -> OverlayOutcome {
        let Some(editor) = &mut self.editor else {
            return OverlayOutcome::None;
        };
        let frame = match editor.export_frame() {
            Ok(frame) => frame,
            Err(error) => return OverlayOutcome::Error(error.to_string()),
        };
        match kind {
            ExportKind::Save => OverlayOutcome::Save(frame),
            ExportKind::Copy => OverlayOutcome::Copy(frame),
            ExportKind::Print => OverlayOutcome::Print(frame),
            ExportKind::Pin => OverlayOutcome::Pin(frame),
        }
    }

    fn update_pointer_cursor(&self) {
        let icon = if self.hovered_button.is_some() || self.hovered_item.is_some() {
            CursorIcon::Pointer
        } else {
            self.editor
                .as_ref()
                .and_then(|editor| editor.hover_handle(self.cursor))
                .map_or(CursorIcon::Crosshair, ResizeHandle::cursor_icon)
        };
        self.window.set_cursor(icon);
    }

    fn draw(&mut self) -> Result<()> {
        let width = self.source.width();
        let height = self.source.height();
        self.surface
            .resize(
                NonZeroU32::new(width).context("overlay width is zero")?,
                NonZeroU32::new(height).context("overlay height is zero")?,
            )
            .map_err(|error| anyhow::anyhow!("could not resize the overlay surface: {error}"))?;

        let pending = self.pending_selection();
        let mut buffer = self
            .surface
            .buffer_mut()
            .map_err(|error| anyhow::anyhow!("could not access the overlay buffer: {error}"))?;
        let damage_only = std::mem::take(&mut self.damage_only);
        let reusable = self.buffer_valid && buffer.age() != 0;
        let previous_ops = reusable.then_some(&self.frame_ops[..]);
        let spare = std::mem::take(&mut self.spare_ops);
        let scale = self.window.scale_factor();
        let (ops, damage) = if let Some(editor) = &self.editor {
            let view = EditorView {
                source: &self.source,
                editor,
                hovered_button: self.hovered_button,
                hovered_item: self.hovered_item,
                scale,
            };
            render_editor_frame(&mut buffer, width, height, &view, previous_ops, spare)
        } else {
            let view = SelectionView {
                source: &self.source,
                selection: pending,
                scale,
            };
            render_selection_frame(&mut buffer, width, height, &view, previous_ops, spare)
        };
        self.spare_ops = std::mem::replace(&mut self.frame_ops, ops);
        self.buffer_valid = true;

        if damage_only && reusable {
            // Only the damaged rectangles changed since the last present.
            let damage: Vec<softbuffer::Rect> = damage
                .rects()
                .filter_map(|area| softbuffer_rect(clip_area(area)?))
                .collect();
            return buffer
                .present_with_damage(&damage)
                .map_err(|error| anyhow::anyhow!("could not present the overlay: {error}"));
        }
        buffer
            .present()
            .map_err(|error| anyhow::anyhow!("could not present the overlay: {error}"))?;
        Ok(())
    }
}

/// Everything the editor frame depends on besides the editor itself.
struct EditorView<'a> {
    source: &'a Frame,
    editor: &'a Editor,
    hovered_button: Option<ToolbarButton>,
    hovered_item: Option<PopupItem>,
    scale: f64,
}

/// Brings `buffer` up to date with the editor frame; see [render_frame].
fn render_editor_frame(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    view: &EditorView<'_>,
    previous: Option<&[paint::PaintOp]>,
    spare: Vec<paint::PaintOp>,
) -> (Vec<paint::PaintOp>, paint::Damage) {
    render_frame(buffer, width, height, previous, spare, |buffer| {
        paint_editor(buffer, width, height, view);
    })
}

/// Brings `buffer` up to date with the selection phase; see [render_frame].
fn render_selection_frame(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    view: &SelectionView<'_>,
    previous: Option<&[paint::PaintOp]>,
    spare: Vec<paint::PaintOp>,
) -> (Vec<paint::PaintOp>, paint::Damage) {
    render_frame(buffer, width, height, previous, spare, |buffer| {
        paint_selection(buffer, width, height, view);
    })
}

/// Runs `paint`, which draws a whole frame, so that only what changed since
/// the frame described by `previous` is repainted. Returns the new frame's
/// display list plus the areas repainted.
///
/// `previous` is the display list of what `buffer` holds, or `None` to
/// repaint everything. Only pixels some changed drawing call touches are
/// repainted, so a pen segment, hover change, shape preview or selection
/// resize costs about its own size instead of the screen. `spare` is
/// reused for the new list.
fn render_frame(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    previous: Option<&[paint::PaintOp]>,
    spare: Vec<paint::PaintOp>,
    paint: impl Fn(&mut [u32]),
) -> (Vec<paint::PaintOp>, paint::Damage) {
    let ops = paint::record(spare, || paint(buffer));
    let Some(screen) = Clip::screen(width, height) else {
        return (ops, paint::Damage::default());
    };
    let damage = match previous {
        Some(previous) => paint::damage(previous, &ops).intersect(screen),
        None => paint::Damage::everything(Some(screen)),
    };
    for area in damage.rects() {
        paint::paint_clipped(area, || paint(buffer));
    }
    (ops, damage)
}

/// What the selection phase depends on: the frozen screen and the rectangle
/// being dragged out or highlighted, if any.
struct SelectionView<'a> {
    source: &'a Frame,
    selection: Option<PixelRect>,
    scale: f64,
}

/// Paints the whole selection phase through the drawing primitives: the dimmed
/// screen, then the selection shown undimmed with its border and size readout.
fn paint_selection(buffer: &mut [u32], width: u32, height: u32, view: &SelectionView<'_>) {
    let overpainted = view
        .selection
        .and_then(|selection| selection_bounds(view.source, selection))
        .and_then(clip_area);
    draw_dimmed_background(buffer, view.source, None, overpainted);
    let Some(selection) = view.selection else {
        return;
    };
    blit_region_undimmed(buffer, view.source, selection);
    draw_border(buffer, width, height, selection, 0x00ff_ffff);
    draw_dimensions(buffer, width, height, selection, view.scale);
}

/// The on-screen part of a clip as a buffer rectangle.
fn clip_area(area: Clip) -> Option<raster::Rect> {
    raster::Rect::from_edges_clipped(
        i64::from(area.left),
        i64::from(area.top),
        i64::from(area.right),
        i64::from(area.bottom),
        usize::MAX,
        usize::MAX,
    )
}

/// Paints the whole editor frame through the drawing primitives, honouring the
/// current paint mode (see the `paint` module).
fn paint_editor(buffer: &mut [u32], width: u32, height: u32, view: &EditorView<'_>) {
    let editor = view.editor;
    let selection = editor
        .crop_gesture
        .as_ref()
        .map_or(editor.selection, |gesture| gesture.preview);
    // The committed frame overwrites its own area, so only dim around it.
    let covered = if editor.crop_gesture.is_none() {
        presentation_area(editor, width, height)
    } else {
        None
    };
    draw_dimmed_background(buffer, view.source, covered, None);
    if editor.crop_gesture.is_some() {
        blit_region_undimmed(buffer, view.source, selection);
    }
    blit_frame(
        buffer,
        width,
        height,
        editor.presentation_frame(),
        editor.presentation_revision,
        editor.selection.x,
        editor.selection.y,
    );
    if let Some(gesture) = &editor.gesture {
        draw_gesture_preview(buffer, width, height, editor.selection, gesture);
    }
    if let Some(draft) = &editor.text_draft {
        draw_text_draft(buffer, width, height, editor.selection, draft);
    }
    draw_border(buffer, width, height, selection, 0x00ffffff);
    if matches!(editor.tool, Tool::Crop | Tool::Select) {
        draw_resize_handles(
            buffer,
            width,
            height,
            pixel_rect_bounds(selection),
            editor.handle_radius(),
        );
    }
    let selected_bounds = editor
        .gesture
        .as_ref()
        .and_then(|gesture| match &gesture.shape {
            GestureShape::Object { preview, .. } => Some(preview.bounds()),
            _ => None,
        })
        .or_else(|| {
            editor
                .selected
                .and_then(|index| editor.document.annotation(index))
                .map(Annotation::bounds)
        });
    if let Some(selected_bounds) = selected_bounds {
        draw_object_selection(
            buffer,
            width,
            height,
            editor.selection,
            selected_bounds,
            editor.handle_radius(),
        );
    }
    if editor.crop_gesture.is_some() {
        draw_dimensions(buffer, width, height, selection, view.scale);
    }
    let layout = editor.toolbar_layout(width, height, view.scale);
    draw_toolbar(buffer, width, height, editor, layout, view.hovered_button);
    let scale = view.scale;
    draw_shortcut_hints(
        buffer,
        width,
        height,
        scale,
        layout.background(),
        hint_message(editor),
    );
    if let Some(popup) = editor.popup_layout(width, height, scale) {
        draw_popup(buffer, width, height, editor, popup, view.hovered_item);
    }
    let tooltip_button = view.hovered_button.filter(|_| editor.popup.is_none());
    if let Some(button) = tooltip_button {
        draw_tooltip(
            buffer,
            width,
            height,
            layout,
            button,
            button.tooltip(),
            scale,
        );
    }
}

struct Editor {
    selection: PixelRect,
    frame: Frame,
    document: AnnotationDocument,
    tool: Tool,
    color: Color,
    width_index: usize,
    gesture: Option<Gesture>,
    crop_gesture: Option<CropGesture>,
    text_draft: Option<TextDraft>,
    selected: Option<usize>,
    /// Cached document without the actively transformed object; allocated once per drag.
    manipulation_base: Option<Frame>,
    /// Exact flattening of committed commands. `None` means the document is
    /// empty and `frame` itself is the committed image.
    committed_preview: Option<Frame>,
    /// Display scale factor (1.0 = 96 DPI) for handle sizes and hit areas.
    ui_scale: f64,
    /// The color or width popup currently open above the toolbar, if any.
    popup: Option<PopupKind>,
    /// Capture-region changes, indexed by the marker ids in the document's history.
    region_changes: Vec<RegionChange>,
    /// Bumped whenever `presentation_frame` may return different pixels, so
    /// incremental repaints know to redraw it.
    presentation_revision: u64,
}

/// One undoable change of the capture region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RegionChange {
    from: PixelRect,
    to: PixelRect,
}

impl Editor {
    fn popup_layout(&self, width: u32, height: u32, scale: f64) -> Option<PopupLayout> {
        let kind = self.popup?;
        Some(PopupLayout::new(
            kind,
            self.selection,
            self.toolbar_layout(width, height, scale),
            width,
            height,
            scale,
        ))
    }

    /// Performs the innermost thing Esc can undo; see [EscapeStep].
    fn escape(&mut self) -> Result<EscapeStep> {
        if self.text_draft.take().is_some() {
            return Ok(EscapeStep::DiscardedDraft);
        }
        if self.popup.take().is_some() {
            return Ok(EscapeStep::ClosedPopup);
        }
        if self.cancel_active_interaction()? {
            return Ok(EscapeStep::CancelledInteraction);
        }
        if self.selected.take().is_some() {
            return Ok(EscapeStep::Deselected);
        }
        Ok(EscapeStep::Quit)
    }

    fn toggle_popup(&mut self, kind: PopupKind) {
        self.popup = (self.popup != Some(kind)).then_some(kind);
    }

    /// Selects the next preset color, restyling the selected object if any.
    fn cycle_color(&mut self) -> Result<bool> {
        let index = PALETTE.iter().position(|color| *color == self.color);
        self.color = PALETTE[index.map_or(0, |index| (index + 1) % PALETTE.len())];
        match self.selected {
            Some(selected) => self.restyle_selected(selected),
            None => Ok(true),
        }
    }

    fn handle_radius(&self) -> i32 {
        scaled_ui_size(HANDLE_RADIUS, self.ui_scale)
    }

    fn hit_radius(&self) -> f32 {
        #[allow(clippy::cast_possible_truncation)]
        let scale = sanitized_scale(self.ui_scale) as f32;
        HANDLE_HIT_RADIUS * scale
    }

    fn preferences(&self) -> EditorPreferences {
        EditorPreferences {
            tool: self.tool.preference(),
            color: RgbColor::new(self.color.red(), self.color.green(), self.color.blue()),
            stroke_width: u8::try_from(self.width_index).unwrap_or(1).min(3),
        }
    }

    fn style(&self) -> Result<StrokeStyle> {
        let base = self.color;
        let (color, width) = if self.tool == Tool::Highlighter {
            (
                Color::rgba(base.red(), base.green(), base.blue(), 96),
                STROKE_WIDTHS[self.width_index] * 3.5,
            )
        } else {
            (base, STROKE_WIDTHS[self.width_index])
        };
        StrokeStyle::new(color, width).context("invalid annotation style")
    }

    fn text_size(&self) -> f32 {
        TEXT_SIZES[self.width_index]
    }

    fn annotation_for_gesture(gesture: &Gesture) -> Result<Annotation> {
        let annotation = match (gesture.tool, &gesture.shape) {
            (Tool::Pen, GestureShape::Path(points)) => {
                Annotation::pen(points.clone(), gesture.style)
            }
            (Tool::Highlighter, GestureShape::Path(points)) => {
                Annotation::highlighter(points.clone(), gesture.style)
            }
            (Tool::Line, GestureShape::Segment { start, current }) => {
                Annotation::line(*start, *current, gesture.style)
            }
            (Tool::Arrow, GestureShape::Segment { start, current }) => {
                Annotation::arrow(*start, *current, gesture.style)
            }
            (Tool::Rectangle, GestureShape::Segment { start, current }) => {
                Annotation::rectangle(*start, *current, gesture.style)
            }
            (Tool::Ellipse, GestureShape::Segment { start, current }) => {
                Annotation::ellipse(*start, *current, gesture.style)
            }
            (Tool::Redact, GestureShape::Segment { start, current }) => {
                Annotation::redact(*start, *current)
            }
            (Tool::Pixelate, GestureShape::Segment { start, current }) => {
                Annotation::pixelate(*start, *current, 12)
            }
            _ => return Err(anyhow::anyhow!("annotation gesture did not match its tool")),
        };
        annotation.context("could not create annotation")
    }

    fn committed_frame(&self) -> &Frame {
        self.committed_preview.as_ref().unwrap_or(&self.frame)
    }

    fn presentation_frame(&self) -> &Frame {
        self.manipulation_base
            .as_ref()
            .unwrap_or_else(|| self.committed_frame())
    }

    fn refresh_committed_preview(&mut self) -> Result<()> {
        self.presentation_revision = self.presentation_revision.wrapping_add(1);
        if self.document.is_empty() {
            self.committed_preview = None;
            return Ok(());
        }

        // Flattening needs one destination frame and one temporary vector
        // surface. Release the stale committed frame first so a refresh never
        // peaks at three region-sized editor buffers.
        self.committed_preview = None;
        let preview = self
            .document
            .flatten(&self.frame)
            .context("could not render committed annotations")?;
        self.committed_preview = Some(preview);
        Ok(())
    }

    fn commit_active_gesture(&mut self) -> Result<bool> {
        let Some(gesture) = self.gesture.take() else {
            return Ok(false);
        };
        let changed = match &gesture.shape {
            GestureShape::Object {
                index,
                original,
                current,
                operation,
                start,
                cursor,
                ..
            } => match operation {
                ObjectOperation::Move => {
                    self.document
                        .translate(*index, cursor.x() - start.x(), cursor.y() - start.y())
                }
                ObjectOperation::Resize(_) => self.document.resize(*index, *original, *current),
            },
            GestureShape::Segment { start, current } if gesture.tool == Tool::Callout => {
                self.text_draft = Some(TextDraft::new(
                    *current,
                    Some(*start),
                    self.color,
                    self.text_size(),
                ));
                false
            }
            _ => {
                let annotation = Self::annotation_for_gesture(&gesture)?;
                self.document.add(annotation);
                true
            }
        };
        // Starting an object drag drops the committed cache, so it must be rebuilt
        // even when the drag ended where it began (a plain click on an object).
        let had_manipulation_cache = self.manipulation_base.take().is_some();
        self.presentation_revision = self.presentation_revision.wrapping_add(1);
        if changed || had_manipulation_cache {
            self.refresh_committed_preview()?;
        }
        Ok(changed || self.text_draft.is_some())
    }

    fn update_gesture(&mut self, point: Point) -> bool {
        let Some(gesture) = &mut self.gesture else {
            return false;
        };
        match &mut gesture.shape {
            GestureShape::Object {
                original,
                current,
                operation,
                start,
                cursor,
                preview,
                ..
            } => {
                if *cursor == point {
                    return false;
                }
                let previous_cursor = *cursor;
                let previous_bounds = *current;
                *cursor = point;
                *current = match operation {
                    ObjectOperation::Move => {
                        let dx = point.x() - start.x();
                        let dy = point.y() - start.y();
                        Bounds::new(
                            original.left() + dx,
                            original.top() + dy,
                            original.right() + dx,
                            original.bottom() + dy,
                        )
                        .expect("translated object bounds are finite")
                    }
                    ObjectOperation::Resize(handle) => handle.resize_bounds(*original, point),
                };
                match operation {
                    ObjectOperation::Move => preview.translate(
                        point.x() - previous_cursor.x(),
                        point.y() - previous_cursor.y(),
                    ),
                    ObjectOperation::Resize(_) => preview.resize(previous_bounds, *current),
                }
                true
            }
            _ => gesture.update(point),
        }
    }

    fn begin_object_transform(&mut self, point: Point) -> Result<bool> {
        let hit_radius = self.hit_radius();
        let handle = self.selected.and_then(|index| {
            self.document
                .annotation(index)
                .and_then(|annotation| ResizeHandle::at(annotation.bounds(), point, hit_radius))
                .map(|handle| (index, handle))
        });
        let (index, operation) = if let Some((index, handle)) = handle {
            (index, ObjectOperation::Resize(handle))
        } else if let Some(index) = self.document.hit_test(point, hit_radius) {
            self.selected = Some(index);
            (index, ObjectOperation::Move)
        } else {
            self.selected = None;
            return Ok(true);
        };
        let original = self
            .document
            .annotation(index)
            .expect("hit object exists")
            .bounds();
        let preview = self
            .document
            .annotation(index)
            .expect("hit object exists")
            .clone();
        // Drop the full committed cache before producing the exclusion cache,
        // keeping object drags at two region-sized buffers instead of three.
        self.committed_preview = None;
        self.presentation_revision = self.presentation_revision.wrapping_add(1);
        self.manipulation_base = match self.document.flatten_excluding(&self.frame, index) {
            Ok(frame) => Some(frame),
            Err(error) => {
                self.refresh_committed_preview()?;
                return Err(error).context("could not prepare object drag preview");
            }
        };
        self.gesture = Some(Gesture {
            tool: Tool::Select,
            style: StrokeStyle::default(),
            shape: GestureShape::Object {
                index,
                original,
                current: original,
                operation,
                start: point,
                cursor: point,
                preview,
            },
        });
        Ok(true)
    }

    fn cancel_active_interaction(&mut self) -> Result<bool> {
        let changed = self.gesture.take().is_some() || self.crop_gesture.take().is_some();
        if !changed {
            return Ok(false);
        }
        let had_manipulation_cache = self.manipulation_base.take().is_some();
        self.presentation_revision = self.presentation_revision.wrapping_add(1);
        if had_manipulation_cache && !self.document.is_empty() {
            self.refresh_committed_preview()?;
        }
        Ok(true)
    }

    /// The handle under the pointer for the active tool, if any.
    ///
    /// The Crop tool edits the capture rectangle, so its whole interior is a
    /// move target; the Select tool only reacts to the selected object's handles.
    fn hover_handle(&self, point: PixelPoint) -> Option<ResizeHandle> {
        if self.gesture.is_some() {
            return None;
        }
        match self.tool {
            Tool::Crop => self
                .crop_gesture
                .as_ref()
                .map(|gesture| gesture.handle)
                .or_else(|| {
                    selection_resize_handle(self.selection, point, self.hit_radius())
                        .or_else(|| self.selection.contains(point).then_some(ResizeHandle::Move))
                }),
            Tool::Select => self
                .crop_gesture
                .as_ref()
                .map(|gesture| gesture.handle)
                .or_else(|| self.object_handle_at(point))
                .or_else(|| self.region_handle_at(point)),
            _ => None,
        }
    }

    /// Moves the selected object, or the capture rectangle in Crop mode.
    fn nudge(&mut self, dx: i32, dy: i32, source: &Frame) -> Result<bool> {
        if self.gesture.is_some() || self.crop_gesture.is_some() || self.text_draft.is_some() {
            return Ok(false);
        }
        // With Select and nothing selected the arrows move the region, as with Crop.
        if self.tool == Tool::Crop || (self.tool == Tool::Select && self.selected.is_none()) {
            let origin = PixelPoint { x: 0, y: 0 };
            let preview = ResizeHandle::Move.resize_pixel_rect(
                self.selection,
                origin,
                PixelPoint { x: dx, y: dy },
                source.width(),
                source.height(),
            );
            if preview == self.selection {
                return Ok(false);
            }
            self.crop_gesture = Some(CropGesture {
                original: self.selection,
                preview,
                start: origin,
                handle: ResizeHandle::Move,
            });
            return self.commit_crop(source);
        }
        let Some(index) = self.selected else {
            return Ok(false);
        };
        // Annotation coordinates are selection-local, so the offset is exact.
        let changed = self.document.translate(index, dx as f32, dy as f32);
        if changed {
            self.refresh_committed_preview()?;
        }
        Ok(changed)
    }

    fn object_handle_at(&self, point: PixelPoint) -> Option<ResizeHandle> {
        let selected = self.selected?;
        let annotation = self.document.annotation(selected)?;
        ResizeHandle::at(
            annotation.bounds(),
            self.selection.to_annotation_point(point),
            self.hit_radius(),
        )
    }

    fn erase_at(&mut self, point: Point) -> Result<bool> {
        let Some(index) = self.document.hit_test(point, self.hit_radius()) else {
            return Ok(false);
        };
        let changed = self.document.delete(index);
        self.selected = None;
        if changed {
            self.refresh_committed_preview()?;
        }
        Ok(changed)
    }

    fn delete_selected(&mut self) -> Result<bool> {
        let Some(index) = self.selected.take() else {
            return Ok(false);
        };
        let changed = self.document.delete(index);
        if changed {
            self.refresh_committed_preview()?;
        }
        Ok(changed)
    }

    fn restyle_selected(&mut self, index: usize) -> Result<bool> {
        let style = match self.document.annotation(index) {
            Some(Annotation::Highlighter(_)) => StrokeStyle::new(
                Color::rgba(self.color.red(), self.color.green(), self.color.blue(), 96),
                STROKE_WIDTHS[self.width_index] * 3.5,
            )?,
            Some(Annotation::Text(_)) => StrokeStyle::new(self.color, self.text_size())?,
            _ => StrokeStyle::new(self.color, STROKE_WIDTHS[self.width_index])?,
        };
        let changed = self.document.restyle(index, style);
        if changed {
            self.refresh_committed_preview()?;
        }
        Ok(changed)
    }

    fn commit_text_draft(&mut self) -> Result<bool> {
        let Some(draft) = self.text_draft.take() else {
            return Ok(false);
        };
        if draft.text.trim().is_empty() {
            return Ok(false);
        }
        self.document.add(Annotation::text(
            draft.position,
            draft.text,
            draft.color,
            draft.size,
            draft.callout_anchor,
        )?);
        self.refresh_committed_preview()?;
        Ok(true)
    }

    fn begin_crop(&mut self, point: PixelPoint) -> bool {
        let Some(handle) = selection_resize_handle(self.selection, point, self.hit_radius())
            .or_else(|| self.selection.contains(point).then_some(ResizeHandle::Move))
        else {
            return false;
        };
        self.begin_region_drag(point, handle)
    }

    /// The capture region's own handle under the pointer for the Select tool.
    ///
    /// The selected object's handles win, so an object pushed against the edge
    /// stays resizable; everywhere else the region's eight handles take over.
    fn region_handle_at(&self, point: PixelPoint) -> Option<ResizeHandle> {
        if self.object_handle_at(point).is_some() {
            return None;
        }
        selection_resize_handle(self.selection, point, self.hit_radius())
    }

    fn begin_region_drag(&mut self, point: PixelPoint, handle: ResizeHandle) -> bool {
        self.crop_gesture = Some(CropGesture {
            original: self.selection,
            preview: self.selection,
            start: point,
            handle,
        });
        true
    }

    fn update_crop(&mut self, point: PixelPoint, source_width: u32, source_height: u32) -> bool {
        let Some(gesture) = &mut self.crop_gesture else {
            return false;
        };
        let preview = gesture.handle.resize_pixel_rect(
            gesture.original,
            gesture.start,
            point,
            source_width,
            source_height,
        );
        let changed = preview != gesture.preview;
        gesture.preview = preview;
        changed
    }

    fn commit_crop(&mut self, source: &Frame) -> Result<bool> {
        let Some(gesture) = self.crop_gesture.take() else {
            return Ok(false);
        };
        self.commit_region(gesture.preview, source)
    }

    /// Moves or resizes the capture region and records it in the undo history.
    fn commit_region(&mut self, region: PixelRect, source: &Frame) -> Result<bool> {
        if region == self.selection {
            return Ok(false);
        }
        let from = self.selection;
        self.apply_region(region, source)?;
        self.document.push_marker(self.region_changes.len());
        self.region_changes.push(RegionChange { from, to: region });
        Ok(true)
    }

    /// Re-crops the editor frame to the new region and keeps the annotations
    /// fixed on the screenshot by shifting their local coordinates.
    fn apply_region(&mut self, region: PixelRect, source: &Frame) -> Result<()> {
        let origin = source.origin();
        let rect = PhysicalRect::new(
            PhysicalPoint::new(
                origin.x().saturating_add(region.x),
                origin.y().saturating_add(region.y),
            ),
            region.width,
            region.height,
        )?;
        let frame = source.crop(rect)?;
        let dx = (self.selection.x - region.x) as f32;
        let dy = (self.selection.y - region.y) as f32;
        self.document.rebase(dx, dy);
        self.selection = region;
        self.frame = frame;
        self.refresh_committed_preview()
    }

    fn undo(&mut self, source: &Frame) -> Result<bool> {
        let region = self.document.peek_undo_marker();
        let changed = self.document.undo();
        if changed {
            self.selected = None;
            match region.and_then(|id| self.region_changes.get(id)).copied() {
                Some(change) => self.apply_region(change.from, source)?,
                None => self.refresh_committed_preview()?,
            }
        }
        Ok(changed)
    }

    fn redo(&mut self, source: &Frame) -> Result<bool> {
        let region = self.document.peek_redo_marker();
        let changed = self.document.redo();
        if changed {
            self.selected = None;
            match region.and_then(|id| self.region_changes.get(id)).copied() {
                Some(change) => self.apply_region(change.to, source)?,
                None => self.refresh_committed_preview()?,
            }
        }
        Ok(changed)
    }

    fn clear(&mut self) -> Result<bool> {
        let changed = self.document.clear();
        if changed {
            self.selected = None;
            self.refresh_committed_preview()?;
        }
        Ok(changed)
    }

    fn export_frame(&mut self) -> Result<Frame> {
        self.commit_text_draft()?;
        self.commit_active_gesture()?;
        // Output can be cancelled or fail, in which case the same editor is
        // shown again. Preserve the cache so retries keep every annotation.
        Ok(self.committed_frame().clone())
    }

    fn toolbar_layout(
        &self,
        source_width: u32,
        source_height: u32,
        scale_factor: f64,
    ) -> ToolbarLayout {
        ToolbarLayout::for_selection(self.selection, source_width, source_height, scale_factor)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Tool {
    Select,
    Pen,
    Highlighter,
    Line,
    Arrow,
    Rectangle,
    Ellipse,
    Text,
    Callout,
    Redact,
    Pixelate,
    Eraser,
    Crop,
    Eyedropper,
}

impl Tool {
    const ALL: [Self; 14] = [
        Self::Select,
        Self::Pen,
        Self::Highlighter,
        Self::Line,
        Self::Arrow,
        Self::Rectangle,
        Self::Ellipse,
        Self::Text,
        Self::Callout,
        Self::Redact,
        Self::Pixelate,
        Self::Eraser,
        Self::Crop,
        Self::Eyedropper,
    ];

    const fn shortcut(self) -> &'static str {
        match self {
            Self::Select => "v",
            Self::Pen => "p",
            Self::Highlighter => "h",
            Self::Line => "l",
            Self::Arrow => "a",
            Self::Rectangle => "r",
            Self::Ellipse => "e",
            Self::Text => "t",
            Self::Callout => "q",
            Self::Redact => "b",
            Self::Pixelate => "m",
            Self::Eraser => "d",
            Self::Crop => "g",
            Self::Eyedropper => "i",
        }
    }

    const fn from_preference(tool: EditorTool) -> Self {
        match tool {
            EditorTool::Select => Self::Select,
            EditorTool::Pen => Self::Pen,
            EditorTool::Highlighter => Self::Highlighter,
            EditorTool::Line => Self::Line,
            EditorTool::Arrow => Self::Arrow,
            EditorTool::Rectangle => Self::Rectangle,
            EditorTool::Ellipse => Self::Ellipse,
            EditorTool::Text => Self::Text,
            EditorTool::Callout => Self::Callout,
            EditorTool::Redact => Self::Redact,
            EditorTool::Pixelate => Self::Pixelate,
            EditorTool::Eraser => Self::Eraser,
            EditorTool::Crop => Self::Crop,
            EditorTool::Eyedropper => Self::Eyedropper,
        }
    }

    const fn preference(self) -> EditorTool {
        match self {
            Self::Select => EditorTool::Select,
            Self::Pen => EditorTool::Pen,
            Self::Highlighter => EditorTool::Highlighter,
            Self::Line => EditorTool::Line,
            Self::Arrow => EditorTool::Arrow,
            Self::Rectangle => EditorTool::Rectangle,
            Self::Ellipse => EditorTool::Ellipse,
            Self::Text => EditorTool::Text,
            Self::Callout => EditorTool::Callout,
            Self::Redact => EditorTool::Redact,
            Self::Pixelate => EditorTool::Pixelate,
            Self::Eraser => EditorTool::Eraser,
            Self::Crop => EditorTool::Crop,
            Self::Eyedropper => EditorTool::Eyedropper,
        }
    }
}

struct Gesture {
    tool: Tool,
    style: StrokeStyle,
    shape: GestureShape,
}

impl Gesture {
    fn update(&mut self, point: Point) -> bool {
        match &mut self.shape {
            GestureShape::Path(points) => {
                let should_add = points.last().is_none_or(|previous| {
                    let dx = previous.x() - point.x();
                    let dy = previous.y() - point.y();
                    dx.mul_add(dx, dy * dy) >= 1.5_f32.powi(2)
                });
                if should_add {
                    points.push(point);
                    true
                } else {
                    false
                }
            }
            GestureShape::Segment { current, .. } => {
                let changed = *current != point;
                *current = point;
                changed
            }
            GestureShape::Object { .. } => false,
        }
    }
}

enum GestureShape {
    Path(Vec<Point>),
    Segment {
        start: Point,
        current: Point,
    },
    Object {
        index: usize,
        original: Bounds,
        current: Bounds,
        operation: ObjectOperation,
        start: Point,
        cursor: Point,
        preview: Annotation,
    },
}

#[derive(Clone, Copy, Debug)]
enum ObjectOperation {
    Move,
    Resize(ResizeHandle),
}

#[derive(Clone, Debug)]
struct TextDraft {
    position: Point,
    callout_anchor: Option<Point>,
    text: String,
    color: Color,
    size: f32,
}

impl TextDraft {
    fn new(position: Point, callout_anchor: Option<Point>, color: Color, size: f32) -> Self {
        Self {
            position,
            callout_anchor,
            text: String::new(),
            color,
            size,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CropGesture {
    original: PixelRect,
    preview: PixelRect,
    start: PixelPoint,
    handle: ResizeHandle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResizeHandle {
    Move,
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

impl ResizeHandle {
    fn at(bounds: Bounds, point: Point, hit_radius: f32) -> Option<Self> {
        let centers = [
            (Self::NorthWest, Point::new(bounds.left(), bounds.top())),
            (Self::North, Point::new(bounds.center().x(), bounds.top())),
            (Self::NorthEast, Point::new(bounds.right(), bounds.top())),
            (Self::East, Point::new(bounds.right(), bounds.center().y())),
            (Self::SouthEast, Point::new(bounds.right(), bounds.bottom())),
            (
                Self::South,
                Point::new(bounds.center().x(), bounds.bottom()),
            ),
            (Self::SouthWest, Point::new(bounds.left(), bounds.bottom())),
            (Self::West, Point::new(bounds.left(), bounds.center().y())),
        ];
        centers.into_iter().find_map(|(handle, center)| {
            ((center.x() - point.x()).hypot(center.y() - point.y()) <= hit_radius).then_some(handle)
        })
    }

    const fn cursor_icon(self) -> CursorIcon {
        match self {
            Self::Move => CursorIcon::Move,
            Self::North | Self::South => CursorIcon::NsResize,
            Self::East | Self::West => CursorIcon::EwResize,
            Self::NorthWest | Self::SouthEast => CursorIcon::NwseResize,
            Self::NorthEast | Self::SouthWest => CursorIcon::NeswResize,
        }
    }

    fn resize_bounds(self, original: Bounds, point: Point) -> Bounds {
        let mut left = original.left();
        let mut top = original.top();
        let mut right = original.right();
        let mut bottom = original.bottom();
        match self {
            Self::NorthWest => {
                left = point.x();
                top = point.y();
            }
            Self::North => top = point.y(),
            Self::NorthEast => {
                right = point.x();
                top = point.y();
            }
            Self::East => right = point.x(),
            Self::SouthEast => {
                right = point.x();
                bottom = point.y();
            }
            Self::South => bottom = point.y(),
            Self::SouthWest => {
                left = point.x();
                bottom = point.y();
            }
            Self::West => left = point.x(),
            Self::Move => {}
        }
        if (right - left).abs() < MIN_OBJECT_SIZE {
            if matches!(self, Self::West | Self::NorthWest | Self::SouthWest) {
                left = right - MIN_OBJECT_SIZE;
            } else {
                right = left + MIN_OBJECT_SIZE;
            }
        }
        if (bottom - top).abs() < MIN_OBJECT_SIZE {
            if matches!(self, Self::North | Self::NorthWest | Self::NorthEast) {
                top = bottom - MIN_OBJECT_SIZE;
            } else {
                bottom = top + MIN_OBJECT_SIZE;
            }
        }
        Bounds::new(left, top, right, bottom).expect("resized bounds remain finite")
    }

    fn resize_pixel_rect(
        self,
        original: PixelRect,
        start: PixelPoint,
        point: PixelPoint,
        source_width: u32,
        source_height: u32,
    ) -> PixelRect {
        let max_x = i32::try_from(source_width).unwrap_or(i32::MAX);
        let max_y = i32::try_from(source_height).unwrap_or(i32::MAX);
        if self == Self::Move {
            let dx = point.x - start.x;
            let dy = point.y - start.y;
            let width = i32::try_from(original.width).unwrap_or(i32::MAX);
            let height = i32::try_from(original.height).unwrap_or(i32::MAX);
            return PixelRect {
                x: original
                    .x
                    .saturating_add(dx)
                    .clamp(0, max_x.saturating_sub(width)),
                y: original
                    .y
                    .saturating_add(dy)
                    .clamp(0, max_y.saturating_sub(height)),
                ..original
            };
        }
        let bounds = self.resize_bounds(
            pixel_rect_bounds(original),
            Point::new(
                point.x.clamp(0, max_x) as f32,
                point.y.clamp(0, max_y) as f32,
            ),
        );
        let left = bounds.left().round().clamp(0.0, max_x as f32) as i32;
        let top = bounds.top().round().clamp(0.0, max_y as f32) as i32;
        let right = bounds.right().round().clamp(0.0, max_x as f32) as i32;
        let bottom = bounds.bottom().round().clamp(0.0, max_y as f32) as i32;
        let minimum = i32::try_from(MIN_SELECTION_SIZE).unwrap_or(3);
        let mut x = left.min(right).clamp(0, max_x.saturating_sub(minimum));
        let mut y = top.min(bottom).clamp(0, max_y.saturating_sub(minimum));
        let mut rect_right = left.max(right).clamp(x + minimum, max_x);
        let mut rect_bottom = top.max(bottom).clamp(y + minimum, max_y);
        if rect_right - x < minimum {
            x = rect_right.saturating_sub(minimum).max(0);
            rect_right = (x + minimum).min(max_x);
        }
        if rect_bottom - y < minimum {
            y = rect_bottom.saturating_sub(minimum).max(0);
            rect_bottom = (y + minimum).min(max_y);
        }
        PixelRect {
            x,
            y,
            width: u32::try_from(rect_right - x).unwrap_or(MIN_SELECTION_SIZE),
            height: u32::try_from(rect_bottom - y).unwrap_or(MIN_SELECTION_SIZE),
        }
    }
}

#[derive(Clone, Copy)]
enum ExportKind {
    Save,
    Copy,
    Print,
    Pin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ToolbarButton {
    Select,
    Pen,
    Highlighter,
    Line,
    Arrow,
    Rectangle,
    Ellipse,
    Text,
    Callout,
    Redact,
    Pixelate,
    Eraser,
    Crop,
    Eyedropper,
    Undo,
    Redo,
    Color,
    Width,
    Save,
    Copy,
    Print,
    Pin,
}

impl ToolbarButton {
    const ALL: [Self; TOOLBAR_BUTTONS] = [
        Self::Select,
        Self::Pen,
        Self::Highlighter,
        Self::Line,
        Self::Arrow,
        Self::Rectangle,
        Self::Ellipse,
        Self::Text,
        Self::Callout,
        Self::Redact,
        Self::Pixelate,
        Self::Eraser,
        Self::Crop,
        Self::Eyedropper,
        Self::Undo,
        Self::Redo,
        Self::Color,
        Self::Width,
        Self::Save,
        Self::Copy,
        Self::Print,
        Self::Pin,
    ];

    const fn tool(self) -> Option<Tool> {
        match self {
            Self::Select => Some(Tool::Select),
            Self::Pen => Some(Tool::Pen),
            Self::Highlighter => Some(Tool::Highlighter),
            Self::Line => Some(Tool::Line),
            Self::Arrow => Some(Tool::Arrow),
            Self::Rectangle => Some(Tool::Rectangle),
            Self::Ellipse => Some(Tool::Ellipse),
            Self::Text => Some(Tool::Text),
            Self::Callout => Some(Tool::Callout),
            Self::Redact => Some(Tool::Redact),
            Self::Pixelate => Some(Tool::Pixelate),
            Self::Eraser => Some(Tool::Eraser),
            Self::Crop => Some(Tool::Crop),
            Self::Eyedropper => Some(Tool::Eyedropper),
            _ => None,
        }
    }

    /// The single-key shortcut shown as a small letter in the button's corner.
    fn shortcut_letter(self) -> Option<char> {
        match self {
            Self::Color => Some('K'),
            Self::Save => Some('S'),
            Self::Copy => Some('C'),
            Self::Print => Some('O'),
            Self::Pin => Some('F'),
            _ => self
                .tool()
                .and_then(|tool| tool.shortcut().chars().next())
                .map(|letter| letter.to_ascii_uppercase()),
        }
    }

    /// Buttons that begin a new group get a thin divider on their left edge.
    const fn starts_group(self) -> bool {
        matches!(self, Self::Undo | Self::Color | Self::Save)
    }

    fn tooltip(self) -> &'static str {
        tr(match self {
            Self::Select => Msg::ToolSelect,
            Self::Pen => Msg::ToolPen,
            Self::Highlighter => Msg::ToolHighlighter,
            Self::Line => Msg::ToolLine,
            Self::Arrow => Msg::ToolArrow,
            Self::Rectangle => Msg::ToolRectangle,
            Self::Ellipse => Msg::ToolEllipse,
            Self::Text => Msg::ToolText,
            Self::Callout => Msg::ToolCallout,
            Self::Redact => Msg::ToolRedact,
            Self::Pixelate => Msg::ToolPixelate,
            Self::Eraser => Msg::ToolEraser,
            Self::Crop => Msg::ToolCrop,
            Self::Eyedropper => Msg::ToolEyedropper,
            Self::Undo => Msg::ToolUndo,
            Self::Redo => Msg::ToolRedo,
            Self::Color => Msg::ToolColor,
            Self::Width => Msg::ToolWidth,
            Self::Save => Msg::ToolSave,
            Self::Copy => Msg::ToolCopy,
            Self::Print => Msg::ToolPrint,
            Self::Pin => Msg::ToolPin,
        })
    }
}

#[derive(Clone, Copy)]
struct ToolbarLayout {
    x: i32,
    y: i32,
    padding: i32,
    button_size: i32,
    columns: i32,
    rows: i32,
}

impl ToolbarLayout {
    fn for_selection(
        selection: PixelRect,
        source_width: u32,
        source_height: u32,
        scale_factor: f64,
    ) -> Self {
        let screen_width = i32::try_from(source_width).unwrap_or(i32::MAX);
        let screen_height = i32::try_from(source_height).unwrap_or(i32::MAX);
        let padding = scaled_ui_size(TOOLBAR_PADDING, scale_factor);
        let gap = scaled_ui_size(TOOLBAR_GAP, scale_factor);
        let default_button_size = scaled_ui_size(DEFAULT_BUTTON_SIZE, scale_factor);
        let minimum_button_size = scaled_ui_size(MIN_BUTTON_SIZE, scale_factor);
        let columns = i32::try_from(TOOLBAR_COLUMNS.min(TOOLBAR_BUTTONS)).unwrap_or(1);
        let rows = i32::try_from(TOOLBAR_BUTTONS.div_ceil(TOOLBAR_COLUMNS)).unwrap_or(1);
        let available = (screen_width - padding * 2).max(1);
        let maximum_fitting_button = (available / columns).max(1);
        let button_size = if maximum_fitting_button >= minimum_button_size {
            default_button_size.min(maximum_fitting_button)
        } else {
            maximum_fitting_button
        };
        let toolbar_width = button_size * columns;
        let toolbar_height = button_size * rows;
        let maximum_x = (screen_width - toolbar_width - padding).max(0);
        let minimum_x = padding.min(maximum_x);
        let x = selection.x.clamp(minimum_x, maximum_x);

        let below = selection.bottom() + gap;
        let above = selection.y - gap - toolbar_height;
        let y = if below + toolbar_height + padding <= screen_height {
            below
        } else if above >= padding {
            above
        } else {
            (screen_height - toolbar_height - padding).max(0)
        };
        Self {
            x,
            y,
            padding,
            button_size,
            columns,
            rows,
        }
    }

    /// The painted toolbar background: buttons plus padding, as x, y, width, height.
    fn background(self) -> (i32, i32, i32, i32) {
        (
            self.x - self.padding,
            self.y - self.padding,
            self.button_size * self.columns + self.padding * 2,
            self.button_size * self.rows + self.padding * 2,
        )
    }

    fn button_at(self, point: PixelPoint) -> Option<ToolbarButton> {
        let width = self.button_size * self.columns;
        let height = self.button_size * self.rows;
        if point.x < self.x
            || point.y < self.y
            || point.x >= self.x + width
            || point.y >= self.y + height
        {
            return None;
        }
        let column = (point.x - self.x) / self.button_size;
        let row = (point.y - self.y) / self.button_size;
        let index = usize::try_from(row * self.columns + column).ok()?;
        ToolbarButton::ALL.get(index).copied()
    }
}

/// What a press of Esc did, innermost level first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EscapeStep {
    DiscardedDraft,
    ClosedPopup,
    CancelledInteraction,
    Deselected,
    /// Nothing was left to back out of: cancel the capture.
    Quit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PopupKind {
    Color,
    Width,
}

impl PopupKind {
    const fn button(self) -> ToolbarButton {
        match self {
            Self::Color => ToolbarButton::Color,
            Self::Width => ToolbarButton::Width,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PopupItem {
    Swatch(usize),
    Custom,
    Width(usize),
}

const SWATCH_COLUMNS: usize = 6;

/// Geometry of the color or width popup, in screen pixels.
#[derive(Clone, Copy, Debug)]
struct PopupLayout {
    kind: PopupKind,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    cell: i32,
    gap: i32,
    padding: i32,
}

type PixelBox = (i32, i32, i32, i32);

impl PopupLayout {
    /// Anchors the popup at its toolbar button, on the side of the toolbar
    /// away from the selection when there is room, so the selection stays visible.
    fn new(
        kind: PopupKind,
        selection: PixelRect,
        toolbar: ToolbarLayout,
        screen_width: u32,
        screen_height: u32,
        scale: f64,
    ) -> Self {
        let cell = scaled_ui_size(26, scale);
        let gap = scaled_ui_size(4, scale);
        let padding = scaled_ui_size(6, scale);
        let columns = i32::try_from(SWATCH_COLUMNS).unwrap_or(6);
        let (width, height) = match kind {
            PopupKind::Color => (
                columns * cell + (columns - 1) * gap + padding * 2,
                3 * cell + 2 * gap + padding * 2,
            ),
            PopupKind::Width => {
                let rows = i32::try_from(STROKE_WIDTHS.len()).unwrap_or(4);
                (
                    scaled_ui_size(104, scale) + padding * 2,
                    rows * cell + (rows - 1) * gap + padding * 2,
                )
            }
        };
        let screen_width = i32::try_from(screen_width).unwrap_or(i32::MAX);
        let screen_height = i32::try_from(screen_height).unwrap_or(i32::MAX);
        let index = ToolbarButton::ALL
            .iter()
            .position(|button| *button == kind.button())
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or_default();
        let button_x = toolbar.x + (index % toolbar.columns) * toolbar.button_size;
        let x = button_x.clamp(0, (screen_width - width).max(0));
        let (_, toolbar_y, _, toolbar_height) = toolbar.background();
        let spacing = scaled_ui_size(6, scale);
        let below = toolbar_y + toolbar_height + spacing;
        let above = toolbar_y - spacing - height;
        let toolbar_under_selection = toolbar_y >= selection.y;
        let y = match (
            toolbar_under_selection,
            below + height <= screen_height,
            above >= 0,
        ) {
            (true, true, _) | (false, true, false) => below,
            (_, _, true) => above,
            _ => below.min(screen_height - height).max(0),
        };
        Self {
            kind,
            x,
            y,
            width,
            height,
            cell,
            gap,
            padding,
        }
    }

    fn contains(self, point: PixelPoint) -> bool {
        point.x >= self.x
            && point.y >= self.y
            && point.x < self.x + self.width
            && point.y < self.y + self.height
    }

    fn items(self) -> impl Iterator<Item = PopupItem> {
        let (swatches, custom, widths) = match self.kind {
            PopupKind::Color => (PALETTE.len(), 1, 0),
            PopupKind::Width => (0, 0, STROKE_WIDTHS.len()),
        };
        (0..swatches)
            .map(PopupItem::Swatch)
            .chain((0..custom).map(|_| PopupItem::Custom))
            .chain((0..widths).map(PopupItem::Width))
    }

    fn item_box(self, item: PopupItem) -> PixelBox {
        let step = self.cell + self.gap;
        let left = self.x + self.padding;
        let top = self.y + self.padding;
        let columns = i32::try_from(SWATCH_COLUMNS).unwrap_or(6);
        match item {
            PopupItem::Swatch(index) => {
                let index = i32::try_from(index).unwrap_or_default();
                (
                    left + (index % columns) * step,
                    top + (index / columns) * step,
                    self.cell,
                    self.cell,
                )
            }
            // The footer row: a read-only current-color bar, then the custom button.
            PopupItem::Custom => (
                left + 4 * step,
                top + 2 * step,
                2 * self.cell + self.gap,
                self.cell,
            ),
            PopupItem::Width(index) => (
                left,
                top + i32::try_from(index).unwrap_or_default() * step,
                self.width - self.padding * 2,
                self.cell,
            ),
        }
    }

    /// The read-only bar showing the current color in the color popup's footer.
    fn current_color_box(self) -> PixelBox {
        let step = self.cell + self.gap;
        (
            self.x + self.padding,
            self.y + self.padding + 2 * step,
            4 * self.cell + 3 * self.gap,
            self.cell,
        )
    }

    fn item_at(self, point: PixelPoint) -> Option<PopupItem> {
        self.items().find(|item| {
            let (x, y, width, height) = self.item_box(*item);
            point.x >= x && point.y >= y && point.x < x + width && point.y < y + height
        })
    }
}

fn rgb_value(color: Color) -> u32 {
    (u32::from(color.red()) << 16) | (u32::from(color.green()) << 8) | u32::from(color.blue())
}

fn draw_popup(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    editor: &Editor,
    layout: PopupLayout,
    hovered: Option<PopupItem>,
) {
    fill_rect(
        buffer,
        width,
        height,
        layout.x,
        layout.y,
        layout.width,
        layout.height,
        0x00_171a22,
    );
    draw_rect(
        buffer,
        width,
        height,
        layout.x,
        layout.y,
        layout.width - 1,
        layout.height - 1,
        0x00_5d6578,
        1,
    );
    let ring = (layout.cell / 12).max(1);
    if layout.kind == PopupKind::Color {
        let (x, y, w, h) = layout.current_color_box();
        fill_rect(buffer, width, height, x, y, w, h, rgb_value(editor.color));
        draw_rect(buffer, width, height, x, y, w - 1, h - 1, 0x00_8f98ad, 1);
    }
    for item in layout.items() {
        let (x, y, w, h) = layout.item_box(item);
        let hover = hovered == Some(item);
        match item {
            PopupItem::Swatch(index) => {
                let color = PALETTE[index];
                fill_rect(buffer, width, height, x, y, w, h, rgb_value(color));
                let chosen = color == editor.color;
                let (border, thickness) = match (chosen, hover) {
                    (true, _) => (0x00_ffffff, ring + 1),
                    (false, true) => (0x00_ffffff, ring),
                    (false, false) => (0x00_59617a, 1),
                };
                draw_rect(buffer, width, height, x, y, w - 1, h - 1, border, thickness);
            }
            PopupItem::Custom => {
                let background = if hover { 0x00_3a4050 } else { 0x00_242833 };
                fill_rect(buffer, width, height, x, y, w, h, background);
                let dot = (h / 9).max(2);
                for offset in [-1, 0, 1] {
                    fill_rect(
                        buffer,
                        width,
                        height,
                        x + w / 2 + offset * (dot * 2 + 1) - dot / 2,
                        y + h / 2 - dot / 2,
                        dot,
                        dot,
                        0x00ffffff,
                    );
                }
            }
            PopupItem::Width(index) => {
                let background = if editor.width_index == index {
                    0x00_2d74da
                } else if hover {
                    0x00_3a4050
                } else {
                    0x00_242833
                };
                fill_rect(buffer, width, height, x, y, w, h, background);
                draw_width_sample(buffer, width, height, editor, index, (x, y, w, h));
            }
        }
    }
}

/// One row of the width popup: the number, plus a sample stroke for drawing tools.
fn draw_width_sample(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    editor: &Editor,
    index: usize,
    (x, y, w, h): PixelBox,
) {
    let text_tool = matches!(editor.tool, Tool::Text | Tool::Callout);
    let value = if text_tool {
        TEXT_SIZES[index]
    } else {
        STROKE_WIDTHS[index]
    };
    #[allow(clippy::cast_possible_truncation)]
    let label = value.round() as u32;
    let mut storage = [0_u8; 24];
    let text = {
        use std::io::Write as _;
        let mut cursor = &mut storage[..];
        let _ = write!(cursor, "{label}");
        let used = 24 - cursor.len();
        std::str::from_utf8(&storage[..used]).unwrap_or_default()
    };
    let glyph = (h / 14).clamp(1, 3);
    let inset = h / 4;
    draw_text(
        buffer,
        width,
        height,
        x + inset,
        y + (h - 7 * glyph) / 2,
        text,
        0x00ffffff,
        glyph,
    );
    if text_tool {
        return;
    }
    let factor = if editor.tool == Tool::Highlighter {
        3.5
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_truncation)]
    let thickness = ((value * factor).round() as i32).clamp(1, (h - inset).max(1));
    let line_x = x + w * 2 / 5;
    let line_y = y + h / 2;
    draw_line(
        buffer,
        width,
        height,
        line_x,
        line_y,
        x + w - inset,
        line_y,
        0x00ffffff,
        thickness,
    );
}

fn sanitized_scale(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() {
        scale_factor.clamp(1.0, 8.0)
    } else {
        1.0
    }
}

fn scaled_ui_size(base: i32, scale_factor: f64) -> i32 {
    let scale_factor = sanitized_scale(scale_factor);
    #[allow(clippy::cast_possible_truncation)]
    let scaled = (f64::from(base) * scale_factor).round() as i32;
    scaled.max(1)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PixelPoint {
    x: i32,
    y: i32,
}

impl PixelPoint {
    fn from_position(position: PhysicalPosition<f64>) -> Self {
        #[allow(clippy::cast_possible_truncation)]
        Self {
            x: position.x.floor() as i32,
            y: position.y.floor() as i32,
        }
    }

    /// Clamps to real pixel coordinates for annotation and toolbar input.
    fn clamp_to_pixels(self, frame: &Frame) -> Self {
        let max_x = i32::try_from(frame.width().saturating_sub(1)).unwrap_or(i32::MAX);
        let max_y = i32::try_from(frame.height().saturating_sub(1)).unwrap_or(i32::MAX);
        Self {
            x: self.x.clamp(0, max_x),
            y: self.y.clamp(0, max_y),
        }
    }

    /// Clamps to half-open image edges for selection geometry.
    ///
    /// Unlike a drawable pixel, the right and bottom selection edges may equal
    /// the frame dimensions. This lets a drag reaching the window boundary
    /// include the final source column or row.
    fn clamp_to_edges(self, frame: &Frame) -> Self {
        let max_x = i32::try_from(frame.width()).unwrap_or(i32::MAX);
        let max_y = i32::try_from(frame.height()).unwrap_or(i32::MAX);
        Self {
            x: self.x.clamp(0, max_x),
            y: self.y.clamp(0, max_y),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PixelRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl PixelRect {
    fn between(first: PixelPoint, second: PixelPoint) -> Option<Self> {
        let x = first.x.min(second.x);
        let y = first.y.min(second.y);
        let width = u32::try_from((i64::from(first.x) - i64::from(second.x)).abs()).ok()?;
        let height = u32::try_from((i64::from(first.y) - i64::from(second.y)).abs()).ok()?;
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }

    fn right(self) -> i32 {
        self.x
            .saturating_add(i32::try_from(self.width).unwrap_or(i32::MAX))
    }

    fn bottom(self) -> i32 {
        self.y
            .saturating_add(i32::try_from(self.height).unwrap_or(i32::MAX))
    }

    fn contains(self, point: PixelPoint) -> bool {
        point.x >= self.x && point.y >= self.y && point.x < self.right() && point.y < self.bottom()
    }

    fn to_annotation_point(self, point: PixelPoint) -> Point {
        Point::new((point.x - self.x) as f32, (point.y - self.y) as f32)
    }

    fn to_annotation_point_clamped(self, point: PixelPoint) -> Point {
        let x = point.x.clamp(self.x, self.right().saturating_sub(1));
        let y = point.y.clamp(self.y, self.bottom().saturating_sub(1));
        self.to_annotation_point(PixelPoint { x, y })
    }
}

fn pixel_rect_bounds(rect: PixelRect) -> Bounds {
    Bounds::new(
        rect.x as f32,
        rect.y as f32,
        rect.right() as f32,
        rect.bottom() as f32,
    )
    .expect("pixel rectangle bounds are finite")
}

fn selection_resize_handle(
    selection: PixelRect,
    point: PixelPoint,
    hit_radius: f32,
) -> Option<ResizeHandle> {
    ResizeHandle::at(
        pixel_rect_bounds(selection),
        Point::new(point.x as f32, point.y as f32),
        hit_radius,
    )
}

/// Arrow key offset in pixels: one pixel, or ten with Shift held.
fn arrow_nudge(key: NamedKey, shift: bool) -> Option<(i32, i32)> {
    let step = if shift { 10 } else { 1 };
    match key {
        NamedKey::ArrowLeft => Some((-step, 0)),
        NamedKey::ArrowRight => Some((step, 0)),
        NamedKey::ArrowUp => Some((0, -step)),
        NamedKey::ArrowDown => Some((0, step)),
        _ => None,
    }
}

fn character_is(key: &Key, expected: &str) -> bool {
    matches!(key, Key::Character(value) if value.eq_ignore_ascii_case(expected))
}

fn source_area(source: &Frame) -> (usize, usize) {
    (
        usize::try_from(source.width()).unwrap_or_default(),
        usize::try_from(source.height()).unwrap_or_default(),
    )
}

/// Dims the whole captured monitor into `buffer`, leaving `skip` untouched.
/// Paints the source darkened. [skip] is part of the call's identity: the area is
/// not dimmed because something else owns it. [overpainted] is only an
/// optimization: a later call paints over that area, so dimming it first would be
/// wasted work and the call looks the same either way.
fn draw_dimmed_background(
    buffer: &mut [u32],
    source: &Frame,
    skip: Option<raster::Rect>,
    overpainted: Option<raster::Rect>,
) {
    let (width, height) = source_area(source);
    let Some(screen) = Clip::screen(source.width(), source.height()) else {
        return;
    };
    let skip_key = skip.map(|rect| (rect.x, rect.y, rect.width, rect.height));
    if paint::record_op(Some(screen), false, ("dim", skip_key)) {
        return;
    }
    let skip = skip.or(overpainted);
    let Some(area) = paint::clip().intersect(screen) else {
        return;
    };
    if area == screen {
        raster::dim_rgba_except(buffer, source.rgba(), width, height, skip, DIM_BRIGHTNESS);
        return;
    }
    // Dim the clip minus `skip`: the bands above and below it, then beside it.
    let Some(area) = clip_area(area) else {
        return;
    };
    let skip = skip.and_then(|skip| {
        let left = skip.x.max(area.x);
        let top = skip.y.max(area.y);
        let right = skip.right().min(area.right());
        let bottom = skip.bottom().min(area.bottom());
        (right > left && bottom > top).then(|| raster::Rect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    });
    let bands = match skip {
        None => [Some(area), None, None, None],
        Some(skip) => [
            Some(raster::Rect {
                height: skip.y - area.y,
                ..area
            }),
            Some(raster::Rect {
                y: skip.bottom(),
                height: area.bottom() - skip.bottom(),
                ..area
            }),
            Some(raster::Rect {
                y: skip.y,
                width: skip.x - area.x,
                height: skip.height,
                ..area
            }),
            Some(raster::Rect {
                x: skip.right(),
                y: skip.y,
                width: area.right() - skip.right(),
                height: skip.height,
            }),
        ],
    };
    for band in bands.into_iter().flatten() {
        if band.width > 0 && band.height > 0 {
            raster::dim_rgba_rect(buffer, source.rgba(), width, band, DIM_BRIGHTNESS);
        }
    }
}

/// The buffer area `blit_frame` overwrites with the editor's presentation frame.
fn presentation_area(editor: &Editor, width: u32, height: u32) -> Option<raster::Rect> {
    let frame = editor.presentation_frame();
    let x = i64::from(editor.selection.x.max(0));
    let y = i64::from(editor.selection.y.max(0));
    raster::Rect::from_edges_clipped(
        x,
        y,
        x + i64::from(frame.width()),
        y + i64::from(frame.height()),
        usize::try_from(width).unwrap_or_default(),
        usize::try_from(height).unwrap_or_default(),
    )
}

fn softbuffer_rect(rect: raster::Rect) -> Option<softbuffer::Rect> {
    Some(softbuffer::Rect {
        x: u32::try_from(rect.x).ok()?,
        y: u32::try_from(rect.y).ok()?,
        width: NonZeroU32::new(u32::try_from(rect.width).ok()?)?,
        height: NonZeroU32::new(u32::try_from(rect.height).ok()?)?,
    })
}

/// The part of the region that is on the source's screen.
fn selection_bounds(source: &Frame, region: PixelRect) -> Option<Clip> {
    Clip::from_edges(region.x, region.y, region.right(), region.bottom())
        .zip(Clip::screen(source.width(), source.height()))
        .and_then(|(region, screen)| region.intersect(screen))
}

fn blit_region_undimmed(buffer: &mut [u32], source: &Frame, region: PixelRect) {
    let (width, _) = source_area(source);
    let bounds = selection_bounds(source, region);
    // The region shows the source pixels and nothing else, so a resized region
    // only needs repainting along the edges that moved.
    if paint::record_rect_op(bounds, "undim") {
        return;
    }
    let Some(area) = bounds.and_then(|bounds| paint::clip().intersect(bounds)) else {
        return;
    };
    if let Some(area) = clip_area(area) {
        raster::copy_rgba_rect(buffer, source.rgba(), width, area);
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_frame(
    buffer: &mut [u32],
    target_width: u32,
    target_height: u32,
    source: &Frame,
    revision: u64,
    target_x: i32,
    target_y: i32,
) {
    let (source_width, source_height) = source_area(source);
    let x = target_x.max(0);
    let y = target_y.max(0);
    let bounds = Clip::from_rect(
        x,
        y,
        i32::try_from(source.width()).unwrap_or(i32::MAX),
        i32::try_from(source.height()).unwrap_or(i32::MAX),
    )
    .zip(Clip::screen(target_width, target_height))
    .and_then(|(frame, screen)| frame.intersect(screen));
    let key = ("frame", revision, x, y, source.width(), source.height());
    if paint::record_op(bounds, false, key) {
        return;
    }
    let Some(area) = bounds.and_then(|bounds| paint::clip().intersect(bounds)) else {
        return;
    };
    let Some(area) = clip_area(area) else {
        return;
    };
    raster::blit_rgba_clipped(
        buffer,
        usize::try_from(target_width).unwrap_or_default(),
        usize::try_from(target_height).unwrap_or_default(),
        source.rgba(),
        source_width,
        source_height,
        usize::try_from(target_x.max(0)).unwrap_or_default(),
        usize::try_from(target_y.max(0)).unwrap_or_default(),
        area,
    );
}

fn draw_border(buffer: &mut [u32], width: u32, height: u32, rect: PixelRect, color: u32) {
    let left = rect.x;
    let top = rect.y;
    let right = rect.right().saturating_sub(1);
    let bottom = rect.bottom().saturating_sub(1);
    draw_line(buffer, width, height, left, top, right, top, color, 1);
    draw_line(buffer, width, height, right, top, right, bottom, color, 1);
    draw_line(buffer, width, height, right, bottom, left, bottom, color, 1);
    draw_line(buffer, width, height, left, bottom, left, top, color, 1);
}

/// Geometry of the size readout shown while dragging a selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DimensionLabel {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    /// Integer size of one bitmap-font pixel.
    glyph: i32,
    padding: i32,
}

/// Places the readout just above the selection's top-left corner so it never
/// hides the pixels being captured, and falls back to just inside the top-left
/// corner when the selection touches the top of the screen.
fn dimension_label(
    rect: PixelRect,
    text_len: usize,
    scale: f64,
    screen_width: u32,
) -> DimensionLabel {
    #[allow(clippy::cast_possible_truncation)]
    let glyph = sanitized_scale(scale).round().clamp(1.0, 4.0) as i32;
    let padding = scaled_ui_size(6, scale);
    let gap = scaled_ui_size(4, scale);
    let characters = i32::try_from(text_len).unwrap_or(0);
    // Each glyph is five pixels wide with one pixel of spacing.
    let width = (characters * 6 - 1).max(0) * glyph + padding * 2;
    let height = 7 * glyph + padding * 2;
    let maximum_x = i32::try_from(screen_width)
        .unwrap_or(i32::MAX)
        .saturating_sub(width)
        .max(0);
    let above = rect.y.saturating_sub(height + gap);
    let (x, y) = if above >= 0 {
        (rect.x.clamp(0, maximum_x), above)
    } else {
        (
            rect.x.saturating_add(gap).clamp(0, maximum_x),
            rect.y.saturating_add(gap).max(0),
        )
    };
    DimensionLabel {
        x,
        y,
        width,
        height,
        glyph,
        padding,
    }
}

/// Formats "WIDTHxHEIGHT" into a stack buffer: no allocation per frame.
fn dimension_text(buffer: &mut [u8; 24], rect: PixelRect) -> &str {
    use std::io::Write as _;
    let mut cursor = &mut buffer[..];
    let _ = write!(cursor, "{}x{}", rect.width, rect.height);
    let written = 24 - cursor.len();
    std::str::from_utf8(&buffer[..written]).unwrap_or_default()
}

fn draw_dimensions(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    rect: PixelRect,
    scale: f64,
) -> DimensionLabel {
    let mut storage = [0_u8; 24];
    let text = dimension_text(&mut storage, rect);
    let label = dimension_label(rect, text.len(), scale, width);
    fill_rect(
        buffer,
        width,
        height,
        label.x,
        label.y,
        label.width,
        label.height,
        0x00_15171d,
    );
    draw_text(
        buffer,
        width,
        height,
        label.x + label.padding,
        label.y + label.padding,
        text,
        0x00ffffff,
        label.glyph,
    );
    label
}

fn draw_toolbar(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    editor: &Editor,
    layout: ToolbarLayout,
    hovered: Option<ToolbarButton>,
) {
    let (background_x, background_y, background_width, background_height) = layout.background();
    fill_rect(
        buffer,
        width,
        height,
        background_x,
        background_y,
        background_width,
        background_height,
        0x00_171a22,
    );
    let divider_width = (layout.button_size / 24).max(1) * 2;
    let divider_inset = layout.button_size / 5;

    for (index, button) in ToolbarButton::ALL.iter().copied().enumerate() {
        let index = i32::try_from(index).unwrap_or_default();
        let x = layout.x + (index % layout.columns) * layout.button_size;
        let y = layout.y + (index / layout.columns) * layout.button_size;
        let selected = button.tool().is_some_and(|tool| tool == editor.tool);
        let background = if selected {
            0x00_2d74da
        } else if hovered == Some(button) {
            0x00_3a4050
        } else {
            0x00_242833
        };
        fill_rect(
            buffer,
            width,
            height,
            x + 1,
            y + 1,
            layout.button_size - 2,
            layout.button_size - 2,
            background,
        );
        draw_toolbar_icon(
            buffer,
            width,
            height,
            button,
            x,
            y,
            layout.button_size,
            editor,
        );
        if let Some(letter) = button.shortcut_letter() {
            let color = if selected { 0x00_c6dcff } else { 0x00_8f98ad };
            draw_corner_letter(
                buffer,
                width,
                height,
                letter,
                x,
                y,
                layout.button_size,
                color,
            );
        }
        if button.starts_group() {
            fill_rect(
                buffer,
                width,
                height,
                x - divider_width / 2,
                y + divider_inset,
                divider_width,
                layout.button_size - divider_inset * 2,
                0x00_6a728a,
            );
        }
    }
}

/// Draws a tiny shortcut letter in the bottom-right corner of a toolbar button.
///
/// The bitmap font is 5x7 pixels, which stays legible at 100% scaling; it grows
/// in whole pixels with the button. Buttons too small for it go without.
#[allow(clippy::too_many_arguments)]
fn draw_corner_letter(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    letter: char,
    x: i32,
    y: i32,
    button_size: i32,
    color: u32,
) {
    if button_size < MIN_LETTER_BUTTON_SIZE {
        return;
    }
    let glyph = ((button_size * 2 + DEFAULT_BUTTON_SIZE) / (DEFAULT_BUTTON_SIZE * 2)).clamp(1, 3);
    let mut storage = [0_u8; 4];
    let text: &str = letter.encode_utf8(&mut storage);
    draw_text(
        buffer,
        width,
        height,
        x + button_size - 5 * glyph - 3 * glyph,
        y + button_size - 7 * glyph - 3 * glyph,
        text,
        color,
        glyph,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_toolbar_icon(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    button: ToolbarButton,
    x: i32,
    y: i32,
    size: i32,
    editor: &Editor,
) {
    let mut icon = ToolbarIconPainter::new(buffer, width, height, x, y, size);
    let unavailable = match button {
        ToolbarButton::Undo => !editor.document.can_undo(),
        ToolbarButton::Redo => !editor.document.can_redo(),
        _ => false,
    };
    if unavailable {
        icon.ink = 0x00_5f6678;
    }

    match button {
        ToolbarButton::Select => {
            icon.line(3, 12, 21, 12);
            icon.line(12, 3, 12, 21);
            for segment in [
                (3, 12, 7, 8),
                (3, 12, 7, 16),
                (21, 12, 17, 8),
                (21, 12, 17, 16),
                (12, 3, 8, 7),
                (12, 3, 16, 7),
                (12, 21, 8, 17),
                (12, 21, 16, 17),
            ] {
                icon.line(segment.0, segment.1, segment.2, segment.3);
            }
        }
        ToolbarButton::Pen => {
            icon.polyline(&[(4, 20), (6, 15), (16, 5), (20, 9), (10, 19), (4, 20)]);
            icon.line(14, 7, 18, 11);
            icon.line(6, 15, 10, 19);
        }
        ToolbarButton::Highlighter => {
            icon.polyline(&[(5, 16), (15, 6), (20, 11), (10, 21), (5, 16)]);
            icon.line(13, 8, 18, 13);
            icon.line_width(4, 21, 11, 21, 3);
        }
        ToolbarButton::Line => {
            icon.line(5, 19, 19, 5);
            icon.dot(5, 19, 1, 0x00ffffff);
            icon.dot(19, 5, 1, 0x00ffffff);
        }
        ToolbarButton::Arrow => {
            icon.line(5, 19, 19, 5);
            icon.polyline(&[(12, 5), (19, 5), (19, 12)]);
        }
        ToolbarButton::Rectangle => {
            icon.rect(4, 6, 20, 18);
        }
        ToolbarButton::Ellipse => {
            icon.ellipse(4, 5, 20, 19);
        }
        ToolbarButton::Text => {
            icon.line_width(5, 5, 19, 5, 3);
            icon.line_width(12, 5, 12, 20, 3);
            icon.line(8, 20, 16, 20);
        }
        ToolbarButton::Callout => {
            icon.polyline(&[
                (4, 5),
                (20, 5),
                (20, 16),
                (12, 16),
                (7, 20),
                (8, 16),
                (4, 16),
                (4, 5),
            ]);
            for dot_x in [8, 12, 16] {
                icon.dot(dot_x, 11, 1, 0x00ffffff);
            }
        }
        ToolbarButton::Redact => {
            icon.polyline(&[
                (3, 12),
                (6, 8),
                (10, 6),
                (14, 6),
                (18, 8),
                (21, 12),
                (18, 16),
                (14, 18),
                (10, 18),
                (6, 16),
                (3, 12),
            ]);
            icon.ellipse(9, 9, 15, 15);
            icon.line_width(4, 4, 20, 20, 3);
        }
        ToolbarButton::Pixelate => {
            for (left, top, right, bottom) in [
                (4, 4, 9, 9),
                (11, 4, 15, 8),
                (17, 5, 21, 10),
                (5, 11, 9, 15),
                (11, 10, 17, 16),
                (18, 12, 21, 16),
                (4, 18, 9, 21),
                (11, 18, 15, 21),
                (17, 18, 21, 21),
            ] {
                icon.fill_box(left, top, right, bottom, 0x00ffffff);
            }
        }
        ToolbarButton::Eraser => {
            icon.polyline(&[
                (5, 15),
                (14, 6),
                (20, 12),
                (12, 20),
                (8, 20),
                (5, 17),
                (5, 15),
            ]);
            icon.line(10, 10, 16, 16);
            icon.line(8, 20, 21, 20);
        }
        ToolbarButton::Crop => {
            icon.polyline(&[(7, 4), (7, 17), (20, 17)]);
            icon.polyline(&[(4, 7), (17, 7), (17, 20)]);
        }
        ToolbarButton::Eyedropper => {
            icon.polyline(&[(14, 4), (19, 10), (16, 13), (11, 8), (14, 4)]);
            icon.polyline(&[(12, 9), (5, 16), (5, 20), (9, 20), (16, 13)]);
            icon.line(16, 5, 20, 9);
        }
        ToolbarButton::Undo | ToolbarButton::Redo => {
            let undo = button == ToolbarButton::Undo;
            let mirror = |value: i32| if undo { value } else { 24 - value };
            icon.polyline(&[(mirror(10), 5), (mirror(5), 10), (mirror(10), 15)]);
            icon.polyline(&[
                (mirror(5), 10),
                (mirror(12), 10),
                (mirror(16), 12),
                (mirror(19), 16),
                (mirror(19), 20),
            ]);
        }
        ToolbarButton::Color => {
            let color = editor.color;
            let value = (u32::from(color.red()) << 16)
                | (u32::from(color.green()) << 8)
                | u32::from(color.blue());
            icon.rect(4, 4, 16, 16);
            icon.fill_box(9, 9, 21, 21, value);
            icon.rect(9, 9, 21, 21);
        }
        ToolbarButton::Width => {
            icon.line_width(5, 6, 19, 6, 1);
            icon.line_width(5, 12, 19, 12, 2);
            let active_width = i32::try_from(editor.width_index).unwrap_or(1) + 3;
            icon.line_width(5, 19, 19, 19, active_width);
        }
        ToolbarButton::Save => {
            icon.polyline(&[(4, 3), (17, 3), (21, 7), (21, 21), (4, 21), (4, 3)]);
            icon.rect(7, 3, 17, 9);
            icon.rect(7, 14, 18, 21);
            icon.dot(15, 6, 1, 0x00ffffff);
        }
        ToolbarButton::Copy => {
            icon.rect(5, 4, 16, 17);
            icon.rect(8, 7, 20, 21);
        }
        ToolbarButton::Print => {
            icon.rect(7, 3, 17, 9);
            icon.rect(4, 9, 20, 17);
            icon.rect(7, 15, 17, 21);
            icon.dot(17, 12, 1, 0x00ffffff);
        }
        ToolbarButton::Pin => {
            icon.polyline(&[(8, 3), (16, 3), (15, 9), (19, 13), (5, 13), (9, 9), (8, 3)]);
            icon.line(12, 13, 12, 21);
        }
    }
}

struct ToolbarIconPainter<'a> {
    buffer: &'a mut [u32],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    extent: i32,
    stroke: i32,
    ink: u32,
}

impl<'a> ToolbarIconPainter<'a> {
    fn new(buffer: &'a mut [u32], width: u32, height: u32, x: i32, y: i32, size: i32) -> Self {
        let maximum_extent = size.saturating_sub(4).max(4);
        let extent = (size * 2 / 3).clamp(4, maximum_extent);
        Self {
            buffer,
            width,
            height,
            origin_x: x + (size - extent) / 2,
            origin_y: y + (size - extent) / 2,
            extent,
            stroke: (size / 19).clamp(1, 4),
            ink: 0x00ff_ffff,
        }
    }

    fn coordinate(origin: i32, extent: i32, value: i32) -> i32 {
        origin + (value.clamp(0, 24) * extent + 12) / 24
    }

    fn point(&self, x: i32, y: i32) -> (i32, i32) {
        (
            Self::coordinate(self.origin_x, self.extent, x),
            Self::coordinate(self.origin_y, self.extent, y),
        )
    }

    fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        let (x0, y0) = self.point(x0, y0);
        let (x1, y1) = self.point(x1, y1);
        draw_line(
            self.buffer,
            self.width,
            self.height,
            x0,
            y0,
            x1,
            y1,
            self.ink,
            self.stroke,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn line_width(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, design_width: i32) {
        let (x0, y0) = self.point(x0, y0);
        let (x1, y1) = self.point(x1, y1);
        let thickness = ((design_width * self.extent + 12) / 24).max(1);
        draw_line(
            self.buffer,
            self.width,
            self.height,
            x0,
            y0,
            x1,
            y1,
            self.ink,
            thickness,
        );
    }

    fn polyline(&mut self, points: &[(i32, i32)]) {
        for pair in points.windows(2) {
            self.line(pair[0].0, pair[0].1, pair[1].0, pair[1].1);
        }
    }

    fn rect(&mut self, left: i32, top: i32, right: i32, bottom: i32) {
        let (left, top) = self.point(left, top);
        let (right, bottom) = self.point(right, bottom);
        draw_rect(
            self.buffer,
            self.width,
            self.height,
            left,
            top,
            right - left,
            bottom - top,
            self.ink,
            self.stroke,
        );
    }

    fn ellipse(&mut self, left: i32, top: i32, right: i32, bottom: i32) {
        let (left, top) = self.point(left, top);
        let (right, bottom) = self.point(right, bottom);
        draw_ellipse_preview(
            self.buffer,
            self.width,
            self.height,
            left,
            top,
            right,
            bottom,
            Color::WHITE,
            self.stroke,
        );
    }

    fn fill_box(&mut self, left: i32, top: i32, right: i32, bottom: i32, color: u32) {
        let (left, top) = self.point(left, top);
        let (right, bottom) = self.point(right, bottom);
        fill_rect(
            self.buffer,
            self.width,
            self.height,
            left,
            top,
            (right - left).max(1),
            (bottom - top).max(1),
            color,
        );
    }

    fn dot(&mut self, x: i32, y: i32, radius: i32, color: u32) {
        let (center_x, center_y) = self.point(x, y);
        let radius = ((radius * self.extent + 12) / 24).max(1);
        for offset_y in -radius..=radius {
            for offset_x in -radius..=radius {
                if offset_x * offset_x + offset_y * offset_y <= radius * radius {
                    fill_rect(
                        self.buffer,
                        self.width,
                        self.height,
                        center_x + offset_x,
                        center_y + offset_y,
                        1,
                        1,
                        color,
                    );
                }
            }
        }
    }
}

/// The hint bar message for what the editor is doing right now.
fn hint_message(editor: &Editor) -> Msg {
    if editor.text_draft.is_some() {
        Msg::HintsText
    } else if editor.popup.is_some() {
        Msg::HintsPopup
    } else if editor.selected.is_some() {
        Msg::HintsSelected
    } else {
        Msg::HintsDefault
    }
}

/// Where the shortcut hint bar goes: the bottom-left corner, or the top-left
/// one when the toolbar (or a full-screen selection) would sit under it.
/// Returns the bar's x, y, width and height.
fn hint_bar_rect(
    text_size: (u32, u32),
    scale: f64,
    screen_height: i32,
    toolbar: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let margin = scaled_ui_size(10, scale);
    let padding = scaled_ui_size(5, scale);
    let bar_width = i32::try_from(text_size.0).unwrap_or(i32::MAX / 4) + padding * 2;
    let bar_height = i32::try_from(text_size.1).unwrap_or(i32::MAX / 4) + padding * 2;
    let bottom = (
        margin - padding,
        screen_height - bar_height - margin,
        bar_width,
        bar_height,
    );
    let overlaps = |a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)| {
        a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
    };
    if overlaps(bottom, toolbar) {
        (bottom.0, margin, bar_width, bar_height)
    } else {
        bottom
    }
}

/// Items of the default hint bar, by position, from the least to the most useful to keep.
/// Color, the tools and Save go before Pin, Copy and Cancel.
const HINT_DROP_ORDER: [usize; 8] = [5, 4, 1, 2, 3, 0, 7, 8];

/// The default hint bar text with as few of its lowest-priority items dropped as needed for
/// the bar to fit in the screen width. Items are separated by two spaces. The full text is
/// returned unchanged when it fits.
fn fitted_hints(text: &'static str, size: f32, scale: f64, screen_width: i32) -> Cow<'static, str> {
    let margin = scaled_ui_size(10, scale);
    let padding = scaled_ui_size(5, scale);
    let fits = |candidate: &str| {
        let text_width = i32::try_from(measure_text(candidate, size).0).unwrap_or(i32::MAX / 4);
        margin - padding + text_width + padding * 2 <= screen_width
    };
    if fits(text) {
        return Cow::Borrowed(text);
    }
    let items: Vec<&str> = text.split("  ").collect();
    let mut dropped = vec![false; items.len()];
    let mut candidate = text.to_owned();
    for index in HINT_DROP_ORDER {
        if index >= items.len() {
            continue;
        }
        dropped[index] = true;
        candidate = items
            .iter()
            .enumerate()
            .filter(|(position, _)| !dropped[*position])
            .map(|(_, item)| *item)
            .collect::<Vec<_>>()
            .join("  ");
        if fits(&candidate) {
            break;
        }
    }
    Cow::Owned(candidate)
}

fn draw_shortcut_hints(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    scale: f64,
    toolbar: (i32, i32, i32, i32),
    message: Msg,
) {
    #[allow(clippy::cast_possible_truncation)]
    let size = 13.0 * sanitized_scale(scale) as f32;
    let full = tr(message);
    let fitted = if message == Msg::HintsDefault {
        fitted_hints(full, size, scale, i32::try_from(width).unwrap_or(i32::MAX))
    } else {
        Cow::Borrowed(full)
    };
    let text: &str = &fitted;
    let text_size = measure_text(text, size);
    let (x, y, bar_width, bar_height) = hint_bar_rect(
        text_size,
        scale,
        i32::try_from(height).unwrap_or(i32::MAX),
        toolbar,
    );
    fill_rect(
        buffer,
        width,
        height,
        x,
        y,
        bar_width,
        bar_height,
        0x00_171a22,
    );
    let padding = scaled_ui_size(5, scale);
    draw_text_bgrx(
        buffer,
        width,
        height,
        Point::new((x + padding) as f32, (y + padding) as f32),
        text,
        Color::WHITE,
        size,
    );
}

fn draw_tooltip(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    layout: ToolbarLayout,
    button: ToolbarButton,
    text: &str,
    scale: f64,
) {
    #[allow(clippy::cast_possible_truncation)]
    let size = 13.0 * sanitized_scale(scale) as f32;
    let (text_width, text_height) = measure_text(text, size);
    let pad_x = scaled_ui_size(7, scale);
    let pad_y = scaled_ui_size(5, scale);
    let gap = scaled_ui_size(6, scale);
    let box_width = i32::try_from(text_width).unwrap_or(i32::MAX / 4) + pad_x * 2;
    let box_height = i32::try_from(text_height).unwrap_or(i32::MAX / 4) + pad_y * 2;
    let index = ToolbarButton::ALL
        .iter()
        .position(|candidate| *candidate == button)
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or_default();
    let button_x = layout.x + (index % layout.columns) * layout.button_size;
    let mut x = button_x + (layout.button_size - box_width) / 2;
    let mut y = layout.y - layout.padding - box_height - gap;
    if y < 0 {
        y = layout.y + layout.button_size * layout.rows + layout.padding + gap;
    }
    x = x.clamp(
        0,
        i32::try_from(width)
            .unwrap_or(i32::MAX)
            .saturating_sub(box_width),
    );
    fill_rect(
        buffer,
        width,
        height,
        x,
        y,
        box_width,
        box_height,
        0x00_111319,
    );
    draw_rect(
        buffer,
        width,
        height,
        x,
        y,
        box_width,
        box_height,
        0x00_5d6578,
        1,
    );
    draw_text_bgrx(
        buffer,
        width,
        height,
        Point::new((x + pad_x) as f32, (y + pad_y) as f32),
        text,
        Color::WHITE,
        size,
    );
}

fn draw_text_draft(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    selection: PixelRect,
    draft: &TextDraft,
) {
    let content = if draft.text.is_empty() {
        tr(Msg::TypeText)
    } else {
        &draft.text
    };
    let (text_width, text_height) = measure_text(content, draft.size);
    let (x, y) = annotation_pixel(selection, draft.position);
    fill_rect(
        buffer,
        width,
        height,
        x - 5,
        y - 5,
        i32::try_from(text_width + 10).unwrap_or(i32::MAX),
        i32::try_from(text_height + 10).unwrap_or(i32::MAX),
        0x00_171a22,
    );
    if let Some(anchor) = draft.callout_anchor {
        let (anchor_x, anchor_y) = annotation_pixel(selection, anchor);
        draw_preview_line(
            buffer,
            width,
            height,
            anchor_x,
            anchor_y,
            x,
            y,
            draft.color,
            3,
        );
    }
    draw_text_bgrx(
        buffer,
        width,
        height,
        Point::new(x as f32, y as f32),
        content,
        draft.color,
        draft.size,
    );
}

fn draw_resize_handles(buffer: &mut [u32], width: u32, height: u32, bounds: Bounds, radius: i32) {
    let center = bounds.center();
    for point in [
        Point::new(bounds.left(), bounds.top()),
        Point::new(center.x(), bounds.top()),
        Point::new(bounds.right(), bounds.top()),
        Point::new(bounds.right(), center.y()),
        Point::new(bounds.right(), bounds.bottom()),
        Point::new(center.x(), bounds.bottom()),
        Point::new(bounds.left(), bounds.bottom()),
        Point::new(bounds.left(), center.y()),
    ] {
        let x = point.x().round() as i32;
        let y = point.y().round() as i32;
        fill_rect(
            buffer,
            width,
            height,
            x - radius,
            y - radius,
            radius * 2 + 1,
            radius * 2 + 1,
            0x00_ffffff,
        );
        draw_rect(
            buffer,
            width,
            height,
            x - radius,
            y - radius,
            radius * 2,
            radius * 2,
            0x00_2d74da,
            1,
        );
    }
}

fn draw_object_selection(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    selection: PixelRect,
    local: Bounds,
    handle_radius: i32,
) {
    let bounds = Bounds::new(
        local.left() + selection.x as f32,
        local.top() + selection.y as f32,
        local.right() + selection.x as f32,
        local.bottom() + selection.y as f32,
    )
    .expect("screen object bounds are finite");
    draw_rect(
        buffer,
        width,
        height,
        bounds.left().round() as i32,
        bounds.top().round() as i32,
        bounds.width().round() as i32,
        bounds.height().round() as i32,
        0x00_61a0ff,
        1,
    );
    draw_resize_handles(buffer, width, height, bounds, handle_radius);
}

fn draw_gesture_preview(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    selection: PixelRect,
    gesture: &Gesture,
) {
    let color = gesture.style.color();
    #[allow(clippy::cast_possible_truncation)]
    let thickness = gesture.style.width().round().max(1.0) as i32;

    match &gesture.shape {
        GestureShape::Path(points) => {
            if let [point] = points.as_slice() {
                let (x, y) = annotation_pixel(selection, *point);
                draw_preview_line(buffer, width, height, x, y, x, y, color, thickness);
            }
            for segment in points.windows(2) {
                let (x0, y0) = annotation_pixel(selection, segment[0]);
                let (x1, y1) = annotation_pixel(selection, segment[1]);
                draw_preview_line(buffer, width, height, x0, y0, x1, y1, color, thickness);
            }
        }
        GestureShape::Segment { start, current } => {
            let (x0, y0) = annotation_pixel(selection, *start);
            let (x1, y1) = annotation_pixel(selection, *current);
            match gesture.tool {
                Tool::Line => {
                    draw_preview_line(buffer, width, height, x0, y0, x1, y1, color, thickness)
                }
                Tool::Arrow => {
                    draw_preview_line(buffer, width, height, x0, y0, x1, y1, color, thickness);
                    draw_preview_arrow_head(
                        buffer,
                        width,
                        height,
                        selection,
                        *start,
                        *current,
                        gesture.style,
                    );
                }
                Tool::Rectangle => {
                    draw_preview_line(buffer, width, height, x0, y0, x1, y0, color, thickness);
                    draw_preview_line(buffer, width, height, x1, y0, x1, y1, color, thickness);
                    draw_preview_line(buffer, width, height, x1, y1, x0, y1, color, thickness);
                    draw_preview_line(buffer, width, height, x0, y1, x0, y0, color, thickness);
                }
                Tool::Ellipse => {
                    draw_ellipse_preview(buffer, width, height, x0, y0, x1, y1, color, thickness)
                }
                Tool::Redact => fill_rect(
                    buffer,
                    width,
                    height,
                    x0.min(x1),
                    y0.min(y1),
                    (x1 - x0).abs(),
                    (y1 - y0).abs(),
                    0,
                ),
                Tool::Pixelate => pixelate_buffer_region(
                    buffer,
                    width,
                    height,
                    x0.min(x1),
                    y0.min(y1),
                    x0.max(x1),
                    y0.max(y1),
                    12,
                ),
                Tool::Callout => {
                    draw_preview_line(buffer, width, height, x0, y0, x1, y1, color, 3);
                    draw_preview_arrow_head(
                        buffer,
                        width,
                        height,
                        selection,
                        *start,
                        *current,
                        gesture.style,
                    );
                }
                Tool::Select
                | Tool::Pen
                | Tool::Highlighter
                | Tool::Text
                | Tool::Eraser
                | Tool::Crop
                | Tool::Eyedropper => {}
            }
        }
        GestureShape::Object { preview, .. } => {
            draw_annotation_preview(buffer, width, height, selection, preview);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ellipse_preview(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: Color,
    thickness: i32,
) {
    let center_x = (x0 + x1) as f32 * 0.5;
    let center_y = (y0 + y1) as f32 * 0.5;
    let radius_x = (x1 - x0).abs() as f32 * 0.5;
    let radius_y = (y1 - y0).abs() as f32 * 0.5;
    let mut previous = (
        (center_x + radius_x).round() as i32,
        center_y.round() as i32,
    );
    for step in 1..=48 {
        let angle = step as f32 / 48.0 * std::f32::consts::TAU;
        let current = (
            (center_x + radius_x * angle.cos()).round() as i32,
            (center_y + radius_y * angle.sin()).round() as i32,
        );
        draw_preview_line(
            buffer, width, height, previous.0, previous.1, current.0, current.1, color, thickness,
        );
        previous = current;
    }
}

fn draw_annotation_preview(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    selection: PixelRect,
    annotation: &Annotation,
) {
    match annotation {
        Annotation::Pen(stroke) | Annotation::Highlighter(stroke) => {
            let style = stroke.style();
            let thickness = style.width().round().max(1.0) as i32;
            for segment in stroke.points().windows(2) {
                let (x0, y0) = annotation_pixel(selection, segment[0]);
                let (x1, y1) = annotation_pixel(selection, segment[1]);
                draw_preview_line(
                    buffer,
                    width,
                    height,
                    x0,
                    y0,
                    x1,
                    y1,
                    style.color(),
                    thickness,
                );
            }
        }
        Annotation::Line(segment) | Annotation::Arrow(segment) => {
            let (x0, y0) = annotation_pixel(selection, segment.start());
            let (x1, y1) = annotation_pixel(selection, segment.end());
            let style = segment.style();
            let thickness = style.width().round().max(1.0) as i32;
            draw_preview_line(
                buffer,
                width,
                height,
                x0,
                y0,
                x1,
                y1,
                style.color(),
                thickness,
            );
            if matches!(annotation, Annotation::Arrow(_)) {
                draw_preview_arrow_head(
                    buffer,
                    width,
                    height,
                    selection,
                    segment.start(),
                    segment.end(),
                    style,
                );
            }
        }
        Annotation::Rectangle(rectangle) | Annotation::Ellipse(rectangle) => {
            let (x0, y0) = annotation_pixel(selection, rectangle.first_corner());
            let (x1, y1) = annotation_pixel(selection, rectangle.opposite_corner());
            let style = rectangle.style();
            let thickness = style.width().round().max(1.0) as i32;
            if matches!(annotation, Annotation::Ellipse(_)) {
                draw_ellipse_preview(
                    buffer,
                    width,
                    height,
                    x0,
                    y0,
                    x1,
                    y1,
                    style.color(),
                    thickness,
                );
            } else {
                draw_rect(
                    buffer,
                    width,
                    height,
                    x0.min(x1),
                    y0.min(y1),
                    (x1 - x0).abs(),
                    (y1 - y0).abs(),
                    (u32::from(style.color().red()) << 16)
                        | (u32::from(style.color().green()) << 8)
                        | u32::from(style.color().blue()),
                    thickness,
                );
            }
        }
        Annotation::Text(text) => {
            let (x, y) = annotation_pixel(selection, text.position());
            let (text_width, text_height) = measure_text(text.text(), text.size());
            fill_rect(
                buffer,
                width,
                height,
                x - 5,
                y - 5,
                i32::try_from(text_width + 10).unwrap_or(i32::MAX),
                i32::try_from(text_height + 10).unwrap_or(i32::MAX),
                0x00_171a22,
            );
            if let Some(anchor) = text.callout_anchor() {
                let (anchor_x, anchor_y) = annotation_pixel(selection, anchor);
                draw_preview_line(
                    buffer,
                    width,
                    height,
                    anchor_x,
                    anchor_y,
                    x,
                    y,
                    text.color(),
                    3,
                );
            }
            draw_text_bgrx(
                buffer,
                width,
                height,
                Point::new(x as f32, y as f32),
                text.text(),
                text.color(),
                text.size(),
            );
        }
        Annotation::Redact(effect) => {
            let (x0, y0) = annotation_pixel(selection, effect.first_corner());
            let (x1, y1) = annotation_pixel(selection, effect.opposite_corner());
            fill_rect(
                buffer,
                width,
                height,
                x0.min(x1),
                y0.min(y1),
                (x1 - x0).abs(),
                (y1 - y0).abs(),
                0,
            );
        }
        Annotation::Pixelate(effect) => {
            let (x0, y0) = annotation_pixel(selection, effect.first_corner());
            let (x1, y1) = annotation_pixel(selection, effect.opposite_corner());
            pixelate_buffer_region(
                buffer,
                width,
                height,
                x0.min(x1),
                y0.min(y1),
                x0.max(x1),
                y0.max(y1),
                i32::from(effect.block_size()),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pixelate_buffer_region(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    block: i32,
) {
    let left = left.max(0);
    let top = top.max(0);
    let right = right.min(i32::try_from(width).unwrap_or(i32::MAX));
    let bottom = bottom.min(i32::try_from(height).unwrap_or(i32::MAX));
    let block = block.max(2);
    let bounds = Clip::from_edges(left, top, right, bottom);
    let key = ("pixelate", left, top, right, bottom, block);
    if paint::record_op(bounds, true, key) || !bounds.is_some_and(|b| b.intersects(paint::clip())) {
        return;
    }
    let stride = usize::try_from(width).unwrap_or_default();
    for block_y in (top..bottom).step_by(block as usize) {
        for block_x in (left..right).step_by(block as usize) {
            let end_y = (block_y + block).min(bottom);
            let end_x = (block_x + block).min(right);
            let mut red = 0_u64;
            let mut green = 0_u64;
            let mut blue = 0_u64;
            let mut count = 0_u64;
            for y in block_y..end_y {
                for x in block_x..end_x {
                    let pixel = buffer[y as usize * stride + x as usize];
                    red += u64::from((pixel >> 16) & 0xff);
                    green += u64::from((pixel >> 8) & 0xff);
                    blue += u64::from(pixel & 0xff);
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let color = (((red / count) as u32) << 16)
                | (((green / count) as u32) << 8)
                | (blue / count) as u32;
            fill_rect(
                buffer,
                width,
                height,
                block_x,
                block_y,
                end_x - block_x,
                end_y - block_y,
                color,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_preview_arrow_head(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    selection: PixelRect,
    start: Point,
    end: Point,
    style: StrokeStyle,
) {
    let dx = end.x() - start.x();
    let dy = end.y() - start.y();
    let length = dx.hypot(dy);
    if length <= f32::EPSILON {
        return;
    }

    let head_length = (style.width() * 4.0 + 6.0).min(length * 0.45);
    let angle = dy.atan2(dx);
    let spread = std::f32::consts::FRAC_PI_6;
    let (end_x, end_y) = annotation_pixel(selection, end);
    #[allow(clippy::cast_possible_truncation)]
    let thickness = style.width().round().max(1.0) as i32;
    for head_angle in [angle + spread, angle - spread] {
        let head = Point::new(
            end.x() - head_length * head_angle.cos(),
            end.y() - head_length * head_angle.sin(),
        );
        let (head_x, head_y) = annotation_pixel(selection, head);
        draw_preview_line(
            buffer,
            width,
            height,
            end_x,
            end_y,
            head_x,
            head_y,
            style.color(),
            thickness,
        );
    }
}

#[allow(clippy::cast_possible_truncation)]
fn annotation_pixel(selection: PixelRect, point: Point) -> (i32, i32) {
    (
        selection.x.saturating_add(point.x().round() as i32),
        selection.y.saturating_add(point.y().round() as i32),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_preview_line(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    color: Color,
    thickness: i32,
) {
    let before = thickness.max(1) / 2;
    let after = (thickness.max(1) - 1) / 2;
    let bounds = Clip::from_edges(
        x0.min(x1).saturating_sub(before),
        y0.min(y1).saturating_sub(before),
        x0.max(x1).saturating_add(after + 1),
        y0.max(y1).saturating_add(after + 1),
    );
    let rgba = (color.red(), color.green(), color.blue(), color.alpha());
    if paint::record_op(bounds, false, ("brush", x0, y0, x1, y1, rgba, thickness)) {
        return;
    }
    let Some(clip) = bounds.and_then(|bounds| bounds.intersect(paint::clip())) else {
        return;
    };
    let dx = (x1 - x0).abs();
    let step_x = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let step_y = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;

    loop {
        blend_preview_brush(buffer, width, height, clip, x0, y0, color, thickness);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let doubled = error * 2;
        if doubled >= dy {
            error += dy;
            x0 += step_x;
        }
        if doubled <= dx {
            error += dx;
            y0 += step_y;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_preview_brush(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    clip: Clip,
    x: i32,
    y: i32,
    color: Color,
    thickness: i32,
) {
    let before = thickness.max(1) / 2;
    let after = (thickness.max(1) - 1) / 2;
    for brush_y in y.saturating_sub(before)..=y.saturating_add(after) {
        for brush_x in x.saturating_sub(before)..=x.saturating_add(after) {
            if brush_x >= clip.left
                && brush_x < clip.right
                && brush_y >= clip.top
                && brush_y < clip.bottom
            {
                blend_preview_pixel(buffer, width, height, brush_x, brush_y, color);
            }
        }
    }
}

fn blend_preview_pixel(buffer: &mut [u32], width: u32, height: u32, x: i32, y: i32, color: Color) {
    let Ok(x) = u32::try_from(x) else {
        return;
    };
    let Ok(y) = u32::try_from(y) else {
        return;
    };
    if x >= width || y >= height {
        return;
    }
    let Ok(index) = usize::try_from(u64::from(y) * u64::from(width) + u64::from(x)) else {
        return;
    };
    let Some(destination) = buffer.get_mut(index) else {
        return;
    };

    let alpha = u32::from(color.alpha());
    let inverse = 255 - alpha;
    let red =
        (u32::from(color.red()) * alpha + ((*destination >> 16) & 0xff) * inverse + 127) / 255;
    let green =
        (u32::from(color.green()) * alpha + ((*destination >> 8) & 0xff) * inverse + 127) / 255;
    let blue = (u32::from(color.blue()) * alpha + (*destination & 0xff) * inverse + 127) / 255;
    *destination = (red << 16) | (green << 8) | blue;
}

/// Antialiased UI text; see [rustshot::annotation::draw_text_bgrx].
fn draw_text_bgrx(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    position: Point,
    text: &str,
    color: Color,
    size: f32,
) {
    let bounds = text_bgrx_bounds(position, text, size)
        .and_then(|[left, top, right, bottom]| Clip::from_edges(left, top, right, bottom));
    let rgba = (color.red(), color.green(), color.blue(), color.alpha());
    let key = (
        "text",
        position.x().to_bits(),
        position.y().to_bits(),
        text,
        rgba,
        size.to_bits(),
    );
    if paint::record_op(bounds, false, key) {
        return;
    }
    let Some(clip) = bounds.and_then(|bounds| bounds.intersect(paint::clip())) else {
        return;
    };
    draw_text_bgrx_clipped(
        buffer,
        width,
        height,
        [clip.left, clip.top, clip.right, clip.bottom],
        position,
        text,
        color,
        size,
    );
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    rect_width: i32,
    rect_height: i32,
    color: u32,
) {
    let bounds = Clip::from_rect(x, y, rect_width, rect_height);
    if paint::record_op(
        bounds,
        false,
        ("fill", x, y, rect_width, rect_height, color),
    ) {
        return;
    }
    let Some(area) = bounds.and_then(|bounds| bounds.intersect(paint::clip())) else {
        return;
    };
    let (x, y, rect_width, rect_height) = (area.left, area.top, area.width(), area.height());
    let width_usize = usize::try_from(width).unwrap_or_default();
    let x_start = usize::try_from(x.max(0)).unwrap_or_default();
    let y_start = usize::try_from(y.max(0)).unwrap_or_default();
    let x_end = usize::try_from(x.saturating_add(rect_width).max(0))
        .unwrap_or_default()
        .min(width_usize);
    let y_end = usize::try_from(y.saturating_add(rect_height).max(0))
        .unwrap_or_default()
        .min(usize::try_from(height).unwrap_or_default());
    if x_start >= x_end {
        return;
    }
    for row in y_start..y_end {
        let start = row * width_usize + x_start;
        let end = row * width_usize + x_end;
        buffer[start..end].fill(color);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rect(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    rect_width: i32,
    rect_height: i32,
    color: u32,
    thickness: i32,
) {
    draw_line(
        buffer,
        width,
        height,
        x,
        y,
        x + rect_width,
        y,
        color,
        thickness,
    );
    draw_line(
        buffer,
        width,
        height,
        x + rect_width,
        y,
        x + rect_width,
        y + rect_height,
        color,
        thickness,
    );
    draw_line(
        buffer,
        width,
        height,
        x + rect_width,
        y + rect_height,
        x,
        y + rect_height,
        color,
        thickness,
    );
    draw_line(
        buffer,
        width,
        height,
        x,
        y + rect_height,
        x,
        y,
        color,
        thickness,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    color: u32,
    thickness: i32,
) {
    let radius = (thickness.max(1) - 1) / 2;
    let bounds = Clip::from_edges(
        x0.min(x1).saturating_sub(radius),
        y0.min(y1).saturating_sub(radius),
        x0.max(x1).saturating_add(radius + 1),
        y0.max(y1).saturating_add(radius + 1),
    );
    let key = ("line", x0, y0, x1, y1, color, thickness);
    if paint::record_op(bounds, false, key) || !bounds.is_some_and(|b| b.intersects(paint::clip()))
    {
        return;
    }
    if x0 == x1 || y0 == y1 {
        // The brush is a square, so a straight horizontal or vertical line is one
        // rectangle. Painting it whole keeps clipped repaints of long borders cheap.
        fill_rect(
            buffer,
            width,
            height,
            x0.min(x1) - radius,
            y0.min(y1) - radius,
            (x1 - x0).abs() + radius * 2 + 1,
            (y1 - y0).abs() + radius * 2 + 1,
            color,
        );
        return;
    }
    let dx = (x1 - x0).abs();
    let step_x = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let step_y = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;

    loop {
        fill_rect(
            buffer,
            width,
            height,
            x0 - radius,
            y0 - radius,
            radius * 2 + 1,
            radius * 2 + 1,
            color,
        );
        if x0 == x1 && y0 == y1 {
            break;
        }
        let doubled = error * 2;
        if doubled >= dy {
            error += dy;
            x0 += step_x;
        }
        if doubled <= dx {
            error += dx;
            y0 += step_y;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    buffer: &mut [u32],
    width: u32,
    height: u32,
    mut x: i32,
    y: i32,
    text: &str,
    color: u32,
    scale: i32,
) {
    let characters = i32::try_from(text.chars().count()).unwrap_or(i32::MAX / 8);
    let bounds = Clip::from_rect(
        x,
        y,
        characters.saturating_mul(6).saturating_mul(scale),
        scale.saturating_mul(7),
    );
    if paint::record_op(bounds, false, ("text5x7", x, y, text, color, scale))
        || !bounds.is_some_and(|b| b.intersects(paint::clip()))
    {
        return;
    }
    for character in text.chars() {
        let rows = glyph(character);
        for (row, bits) in rows.into_iter().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) != 0 {
                    fill_rect(
                        buffer,
                        width,
                        height,
                        x + column * scale,
                        y + i32::try_from(row).unwrap_or_default() * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
        x += 6 * scale;
    }
}

fn glyph(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1e, 0x01, 0x01, 0x0e, 0x01, 0x01, 0x1e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x10, 0x1e, 0x01, 0x01, 0x1e],
        '6' => [0x0e, 0x10, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x01, 0x0e],
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'B' => [0x1e, 0x11, 0x11, 0x1e, 0x11, 0x11, 0x1e],
        'C' => [0x0e, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0e],
        'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'G' => [0x0e, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0f],
        'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
        'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'Q' => [0x0e, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0d],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustshot::annotation::flatten;

    #[test]
    fn window_geometry_is_corrected_only_when_it_leaves_the_captured_area() {
        let origin = PhysicalPoint::new(-3840, -200);
        let size = PhysicalSize::new(7680, 2160);
        let at_origin = Some(PhysicalPosition::new(-3840, -200));

        assert!(!geometry_differs(origin, size, at_origin, size));
        assert!(!geometry_differs(origin, size, None, size));
        // A DPI change may rescale the window or move it to the suggested position.
        assert!(geometry_differs(
            origin,
            size,
            at_origin,
            PhysicalSize::new(5120, 1440)
        ));
        assert!(geometry_differs(
            origin,
            size,
            Some(PhysicalPosition::new(-3000, 0)),
            size
        ));
        // Hidden or minimized windows report an empty size and are left alone.
        assert!(!geometry_differs(
            origin,
            size,
            Some(PhysicalPosition::new(0, 0)),
            PhysicalSize::new(0, 0)
        ));
    }

    fn test_editor() -> Editor {
        let frame = Frame::new(PhysicalPoint::new(-20, 30), 8, 8, vec![255; 8 * 8 * 4])
            .expect("test frame is valid");
        Editor {
            selection: PixelRect {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            frame,
            document: AnnotationDocument::new(),
            tool: Tool::Pen,
            color: PALETTE[0],
            width_index: 1,
            gesture: None,
            crop_gesture: None,
            text_draft: None,
            selected: None,
            manipulation_base: None,
            committed_preview: None,
            ui_scale: 1.0,
            popup: None,
            region_changes: Vec::new(),
            presentation_revision: 0,
        }
    }

    fn noisy_frame(width: u32, height: u32) -> Frame {
        let mut state = 0x1234_5678_u32;
        let rgba = (0..width * height * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[1]
            })
            .collect();
        Frame::new(PhysicalPoint::new(0, 0), width, height, rgba).expect("valid frame")
    }

    /// The previous full-screen dim, used as the reference for overlay output.
    fn reference_dimmed(source: &Frame) -> Vec<u32> {
        source
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| {
                let channel = |value: u8| u32::from(value) * u32::from(DIM_BRIGHTNESS) / 100;
                (channel(pixel[0]) << 16) | (channel(pixel[1]) << 8) | channel(pixel[2])
            })
            .collect()
    }

    /// The previous selection frame: dim everything, then decorate.
    fn reference_selection_frame(
        source: &Frame,
        selection: Option<PixelRect>,
        scale: f64,
    ) -> Vec<u32> {
        let mut buffer = reference_dimmed(source);
        if let Some(selection) = selection {
            let width = usize::try_from(source.width()).unwrap();
            for y in selection.y..selection.bottom() {
                for x in selection.x..selection.right() {
                    let index = usize::try_from(y).unwrap() * width + usize::try_from(x).unwrap();
                    let pixel = &source.rgba()[index * 4..index * 4 + 4];
                    buffer[index] = (u32::from(pixel[0]) << 16)
                        | (u32::from(pixel[1]) << 8)
                        | u32::from(pixel[2]);
                }
            }
            draw_border(
                &mut buffer,
                source.width(),
                source.height(),
                selection,
                0x00ffffff,
            );
            draw_dimensions(
                &mut buffer,
                source.width(),
                source.height(),
                selection,
                scale,
            );
        }
        buffer
    }

    #[test]
    fn size_readout_sits_above_the_selection_and_stays_on_screen() {
        let selection = PixelRect {
            x: 200,
            y: 100,
            width: 300,
            height: 200,
        };
        let label = dimension_label(selection, 7, 1.0, 1920);
        assert_eq!((label.x, label.y + label.height < selection.y), (200, true));

        // Near the right edge the label slides left instead of leaving the screen.
        let edge = PixelRect {
            x: 1900,
            ..selection
        };
        let label = dimension_label(edge, 7, 1.0, 1920);
        assert_eq!(label.x + label.width, 1920);

        // At the very top there is no room above, so it moves just inside.
        let top = PixelRect { y: 0, ..selection };
        let label = dimension_label(top, 7, 1.0, 1920);
        assert!(label.y >= top.y && label.y < top.y + label.height);

        // Bigger displays get a bigger readout.
        let large = dimension_label(selection, 7, 2.0, 3840);
        let small = dimension_label(selection, 7, 1.0, 3840);
        assert!(large.height > small.height && large.width > small.width);
    }

    #[test]
    fn dimension_text_formats_without_allocating() {
        let mut storage = [0_u8; 24];
        let rect = PixelRect {
            x: 0,
            y: 0,
            width: u32::MAX,
            height: u32::MAX,
        };
        assert_eq!(dimension_text(&mut storage, rect), "4294967295x4294967295");
        let small = PixelRect {
            width: 460,
            height: 280,
            ..rect
        };
        assert_eq!(dimension_text(&mut storage, small), "460x280");
    }

    fn items_of(text: &str) -> Vec<&str> {
        text.split("  ").collect()
    }

    #[test]
    fn default_hint_bar_fits_small_screens_in_both_languages() {
        use rustshot::i18n::{text_in, Language};
        for language in [Language::English, Language::PortugueseBrazil] {
            let full = text_in(language, Msg::HintsDefault);
            assert_eq!(full.split("  ").count(), 10, "drop order assumes ten items");
            for screen_width in [1024, 1280] {
                for scale in [1.0, 1.5] {
                    #[allow(clippy::cast_possible_truncation)]
                    let size = 13.0 * scale as f32;
                    let shown = fitted_hints(full, size, scale, screen_width);
                    let margin = scaled_ui_size(10, scale);
                    let padding = scaled_ui_size(5, scale);
                    let right = margin - padding
                        + i32::try_from(measure_text(&shown, size).0).unwrap()
                        + padding * 2;
                    assert!(
                        right <= screen_width,
                        "{language:?} at {screen_width} px, scale {scale}: {shown:?} ends at {right}"
                    );
                    // Whole items only, in their original order.
                    let items: Vec<&str> = full.split("  ").collect();
                    let mut rest = items.iter();
                    assert!(shown
                        .split("  ")
                        .all(|item| rest.any(|known| *known == item)));
                    assert!(shown.ends_with(items[9]), "Cancel stays: {shown:?}");
                }
            }
            // Narrow enough that items must go: whole items only, lowest priority first.
            #[allow(clippy::cast_possible_truncation)]
            let size = 13.0 * 1.5_f64 as f32;
            let shown = fitted_hints(full, size, 1.5, 700);
            let right = scaled_ui_size(10, 1.5) - scaled_ui_size(5, 1.5)
                + i32::try_from(measure_text(&shown, size).0).unwrap()
                + scaled_ui_size(5, 1.5) * 2;
            assert!(
                right <= 700,
                "{language:?} at 700 px: {shown:?} ends at {right}"
            );
            assert!(
                shown != full && !shown.contains(items_of(full)[5]),
                "{shown:?}"
            );
            assert!(
                shown.ends_with(items_of(full)[9]),
                "Cancel stays: {shown:?}"
            );
        }
    }

    #[test]
    fn hint_bar_moves_out_from_under_the_toolbar() {
        let toolbar = ToolbarLayout::for_selection(
            PixelRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            1920,
            1080,
            1.5,
        );
        assert!(toolbar.y + toolbar.button_size * toolbar.rows > 1000);
        let (_, y, _, _) = hint_bar_rect((480, 18), 1.5, 1080, toolbar.background());
        assert!(y < 100, "a full-screen selection pushes the bar to the top");
        let (_, y, _, height) = hint_bar_rect((480, 18), 1.5, 1080, (500, 200, 400, 100));
        assert!(
            y + height <= 1080 && y > 900,
            "otherwise it stays at the bottom"
        );
    }

    #[test]
    fn no_two_toolbar_buttons_share_a_shortcut_letter() {
        let mut seen = std::collections::HashSet::new();
        for button in ToolbarButton::ALL {
            if let Some(letter) = button.shortcut_letter() {
                assert!(seen.insert(letter), "{letter} is used twice");
            }
        }
        assert_eq!(ToolbarButton::Pin.shortcut_letter(), Some('F'));
        assert_eq!(ToolbarButton::Pin.tooltip(), "Pin to screen (F)");
    }

    #[test]
    fn every_shortcut_letter_has_a_glyph_and_matches_its_tooltip() {
        for button in ToolbarButton::ALL {
            let Some(letter) = button.shortcut_letter() else {
                continue;
            };
            assert!(glyph(letter).iter().any(|row| *row != 0), "{letter}");
            assert!(
                button.tooltip().contains(&format!("({letter}"))
                    || button.tooltip().contains(&format!("or {letter}")),
                "{button:?} tooltip {:?} should name its shortcut {letter}",
                button.tooltip()
            );
        }
    }

    #[test]
    fn corner_letters_stay_inside_their_button_and_skip_tiny_buttons() {
        let mut buffer = vec![0_u32; 48 * 48];
        draw_corner_letter(&mut buffer, 48, 48, 'P', 4, 4, 38, 0xffffff);
        let painted: Vec<usize> = (0..48 * 48).filter(|index| buffer[*index] != 0).collect();
        assert!(!painted.is_empty());
        assert!(painted.iter().all(|index| {
            let (px, py) = (index % 48, index / 48);
            (4..42).contains(&px) && (4..42).contains(&py)
        }));
        let mut small = vec![0_u32; 48 * 48];
        draw_corner_letter(&mut small, 48, 48, 'P', 4, 4, 24, 0xffffff);
        assert!(small.iter().all(|pixel| *pixel == 0));
    }

    #[test]
    fn popups_stay_on_screen_and_every_item_is_reachable() {
        let selection = PixelRect {
            x: 100,
            y: 100,
            width: 400,
            height: 300,
        };
        for (scale, screen) in [(1.0, (1280, 800)), (1.5, (1280, 800)), (2.0, (3840, 2160))] {
            let toolbar = ToolbarLayout::for_selection(selection, screen.0, screen.1, scale);
            for kind in [PopupKind::Color, PopupKind::Width] {
                let layout = PopupLayout::new(kind, selection, toolbar, screen.0, screen.1, scale);
                assert!(layout.x >= 0 && layout.y >= 0, "{kind:?} at {scale}");
                assert!(layout.x + layout.width <= i32::try_from(screen.0).unwrap());
                assert!(layout.y + layout.height <= i32::try_from(screen.1).unwrap());
                for item in layout.items() {
                    let (x, y, w, h) = layout.item_box(item);
                    let center = PixelPoint {
                        x: x + w / 2,
                        y: y + h / 2,
                    };
                    assert_eq!(layout.item_at(center), Some(item));
                    assert!(layout.contains(center));
                }
            }
        }
    }

    #[test]
    fn popup_opens_on_the_side_of_the_toolbar_with_room() {
        let bottom = PixelRect {
            x: 100,
            y: 500,
            width: 300,
            height: 280,
        };
        let toolbar = ToolbarLayout::for_selection(bottom, 1280, 800, 1.0);
        let layout = PopupLayout::new(PopupKind::Color, bottom, toolbar, 1280, 800, 1.0);
        let (_, toolbar_y, _, _) = toolbar.background();
        assert!(
            layout.y + layout.height <= toolbar_y,
            "the toolbar is above the selection, so the popup goes further up"
        );
        let top = PixelRect {
            y: 20,
            height: 100,
            ..bottom
        };
        let toolbar = ToolbarLayout::for_selection(top, 1280, 800, 1.0);
        let layout = PopupLayout::new(PopupKind::Width, top, toolbar, 1280, 800, 1.0);
        let (_, toolbar_y, _, toolbar_height) = toolbar.background();
        assert!(layout.y >= toolbar_y + toolbar_height);
    }

    #[test]
    fn color_popup_has_a_swatch_per_preset_plus_custom() {
        let toolbar = ToolbarLayout::for_selection(
            PixelRect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            1280,
            800,
            1.0,
        );
        let layout = PopupLayout::new(
            PopupKind::Color,
            PixelRect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            toolbar,
            1280,
            800,
            1.0,
        );
        assert_eq!(layout.items().count(), PALETTE.len() + 1);
        let width = PopupLayout::new(
            PopupKind::Width,
            PixelRect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            toolbar,
            1280,
            800,
            1.0,
        );
        assert_eq!(width.items().count(), STROKE_WIDTHS.len());
        assert!((8..=12).contains(&PALETTE.len()));
    }

    #[test]
    fn cycling_colors_walks_the_palette_and_wraps() {
        let mut editor = test_editor();
        editor.color = PALETTE[PALETTE.len() - 1];
        assert!(editor.cycle_color().expect("cycle"));
        assert_eq!(editor.color, PALETTE[0]);
        assert!(editor.cycle_color().expect("cycle"));
        assert_eq!(editor.color, PALETTE[1]);
        editor.color = Color::rgba(1, 2, 3, 255);
        assert!(editor.cycle_color().expect("cycle from a custom color"));
        assert_eq!(editor.color, PALETTE[0]);
    }

    #[test]
    fn popup_toggles_per_kind() {
        let mut editor = test_editor();
        editor.toggle_popup(PopupKind::Color);
        assert_eq!(editor.popup, Some(PopupKind::Color));
        editor.toggle_popup(PopupKind::Width);
        assert_eq!(editor.popup, Some(PopupKind::Width));
        editor.toggle_popup(PopupKind::Width);
        assert_eq!(editor.popup, None);
    }

    #[test]
    fn popups_draw_without_panicking_at_the_screen_edge() {
        let editor = test_editor();
        let toolbar = ToolbarLayout::for_selection(
            PixelRect {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            64,
            48,
            1.0,
        );
        for kind in [PopupKind::Color, PopupKind::Width] {
            let layout = PopupLayout::new(
                kind,
                PixelRect {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 100,
                },
                toolbar,
                64,
                48,
                1.0,
            );
            let mut buffer = vec![0_u32; 64 * 48];
            draw_popup(&mut buffer, 64, 48, &editor, layout, None);
            assert!(buffer.iter().any(|pixel| *pixel != 0));
        }
    }

    #[test]
    fn escape_backs_out_one_level_at_a_time() {
        let mut editor = test_editor();
        editor.document.add(
            Annotation::line(
                Point::new(0.0, 0.0),
                Point::new(3.0, 3.0),
                StrokeStyle::default(),
            )
            .expect("line"),
        );
        editor.selected = Some(0);
        editor.popup = Some(PopupKind::Color);
        editor.text_draft = Some(TextDraft {
            position: Point::new(1.0, 1.0),
            callout_anchor: None,
            text: "typing".to_owned(),
            color: Color::WHITE,
            size: 14.0,
        });
        editor.gesture = Some(line_gesture(Tool::Line, StrokeStyle::default()));

        let steps: Vec<EscapeStep> = (0..5).map(|_| editor.escape().expect("escape")).collect();
        assert_eq!(
            steps,
            [
                EscapeStep::DiscardedDraft,
                EscapeStep::ClosedPopup,
                EscapeStep::CancelledInteraction,
                EscapeStep::Deselected,
                EscapeStep::Quit,
            ]
        );
        assert_eq!(editor.document.len(), 1, "Esc never deletes annotations");
    }

    #[test]
    fn hint_bar_text_follows_the_editor_state() {
        let mut editor = test_editor();
        assert_eq!(hint_message(&editor), Msg::HintsDefault);
        editor.selected = Some(0);
        assert_eq!(hint_message(&editor), Msg::HintsSelected);
        editor.popup = Some(PopupKind::Width);
        assert_eq!(hint_message(&editor), Msg::HintsPopup);
        editor.text_draft = Some(TextDraft {
            position: Point::new(0.0, 0.0),
            callout_anchor: None,
            text: String::new(),
            color: Color::WHITE,
            size: 14.0,
        });
        assert_eq!(hint_message(&editor), Msg::HintsText);
        let english = |id| rustshot::i18n::text_in(rustshot::i18n::Language::English, id);
        assert!(
            english(Msg::HintsDefault).ends_with("Esc Cancel")
                && english(Msg::HintsSelected).ends_with("Esc Deselect")
        );
    }

    fn region_test_editor(source: &Frame) -> Editor {
        let mut editor = test_editor();
        editor.selection = PixelRect {
            x: 2,
            y: 2,
            width: 8,
            height: 8,
        };
        editor.frame = source
            .crop(PhysicalRect::new(PhysicalPoint::new(2, 2), 8, 8).expect("valid crop rectangle"))
            .expect("crop");
        editor.tool = Tool::Select;
        editor
    }

    #[test]
    fn region_resize_goes_through_undo_and_redo() {
        let source = noisy_frame(16, 16);
        let mut editor = region_test_editor(&source);
        editor.document.add(
            Annotation::rectangle(
                Point::new(1.0, 1.0),
                Point::new(4.0, 4.0),
                StrokeStyle::default(),
            )
            .expect("rectangle"),
        );
        let original_bounds = editor.document.annotation(0).expect("annotation").bounds();
        let original_selection = editor.selection;

        let resized = PixelRect {
            x: 4,
            y: 5,
            width: 10,
            height: 9,
        };
        assert!(editor.commit_region(resized, &source).expect("resize"));
        assert_eq!(editor.selection, resized);
        assert_eq!((editor.frame.width(), editor.frame.height()), (10, 9));
        let shifted = editor.document.annotation(0).expect("annotation").bounds();
        assert_eq!(shifted.left(), original_bounds.left() - 2.0);
        assert_eq!(shifted.top(), original_bounds.top() - 3.0);

        assert!(editor.undo(&source).expect("undo the region"));
        assert_eq!(editor.selection, original_selection);
        assert_eq!(
            editor.document.annotation(0).expect("annotation").bounds(),
            original_bounds
        );
        assert_eq!((editor.frame.width(), editor.frame.height()), (8, 8));

        assert!(editor.redo(&source).expect("redo the region"));
        assert_eq!(editor.selection, resized);
        assert_eq!(
            editor.document.annotation(0).expect("annotation").bounds(),
            shifted
        );
    }

    #[test]
    fn region_changes_interleave_with_annotation_edits_in_undo_order() {
        let source = noisy_frame(16, 16);
        let mut editor = region_test_editor(&source);
        let region = PixelRect {
            x: 0,
            y: 0,
            width: 12,
            height: 12,
        };
        assert!(editor.commit_region(region, &source).expect("resize"));
        editor.document.add(
            Annotation::line(
                Point::new(1.0, 1.0),
                Point::new(5.0, 5.0),
                StrokeStyle::default(),
            )
            .expect("line"),
        );
        assert!(editor.undo(&source).expect("first undo removes the line"));
        assert!(editor.document.is_empty());
        assert_eq!(editor.selection, region, "the region is still resized");
        assert!(editor
            .undo(&source)
            .expect("second undo restores the region"));
        assert_eq!(editor.selection.width, 8);
        assert!(!editor.undo(&source).expect("nothing left"));
        assert!(editor.redo(&source).expect("redo the region first"));
        assert_eq!(editor.selection, region);
        assert!(editor.redo(&source).expect("then the line"));
        assert_eq!(editor.document.len(), 1);
    }

    #[test]
    fn a_new_edit_after_undoing_a_region_drops_the_redo() {
        let source = noisy_frame(16, 16);
        let mut editor = region_test_editor(&source);
        let region = PixelRect {
            x: 0,
            y: 0,
            width: 12,
            height: 12,
        };
        assert!(editor.commit_region(region, &source).expect("resize"));
        assert!(editor.undo(&source).expect("undo"));
        editor.document.add(
            Annotation::line(
                Point::new(1.0, 1.0),
                Point::new(5.0, 5.0),
                StrokeStyle::default(),
            )
            .expect("line"),
        );
        assert!(!editor.redo(&source).expect("redo is gone"));
        assert_eq!(editor.selection.width, 8);
    }

    #[test]
    fn select_tool_grabs_region_handles_unless_an_object_handle_is_there() {
        let mut editor = region_test_editor(&noisy_frame(16, 16));
        editor.selection.width = 60;
        editor.selection.height = 60;
        let corner = PixelPoint { x: 2, y: 2 };
        assert_eq!(
            editor.region_handle_at(corner),
            Some(ResizeHandle::NorthWest)
        );
        assert_eq!(
            editor.hover_handle(corner),
            Some(ResizeHandle::NorthWest),
            "the pointer shows a resize cursor over a region corner"
        );
        let inside = PixelPoint { x: 20, y: 20 };
        assert_eq!(
            editor.hover_handle(inside),
            None,
            "the interior is not a handle"
        );
        // A selected object whose handle sits on the same spot keeps priority.
        editor.document.add(
            Annotation::rectangle(
                Point::new(0.0, 0.0),
                Point::new(5.0, 5.0),
                StrokeStyle::default(),
            )
            .expect("rectangle"),
        );
        editor.selected = Some(0);
        assert!(editor.object_handle_at(corner).is_some());
        assert_eq!(editor.region_handle_at(corner), None);
        assert!(editor.begin_region_drag(PixelPoint { x: 10, y: 10 }, ResizeHandle::SouthEast));
        assert!(editor.crop_gesture.is_some());
    }

    #[test]
    fn fill_rect_ignores_rectangles_entirely_off_screen() {
        let mut buffer = vec![0_u32; 8 * 8];
        fill_rect(&mut buffer, 8, 8, 20, 2, 5, 5, 1);
        fill_rect(&mut buffer, 8, 8, -9, 2, 5, 5, 1);
        fill_rect(&mut buffer, 8, 8, 2, 20, 5, 5, 1);
        assert!(buffer.iter().all(|pixel| *pixel == 0));
    }

    #[test]
    fn handles_scale_with_the_display() {
        let mut editor = test_editor();
        assert_eq!(editor.handle_radius(), HANDLE_RADIUS);
        editor.ui_scale = 2.0;
        assert_eq!(editor.handle_radius(), HANDLE_RADIUS * 2);
        assert!((editor.hit_radius() - HANDLE_HIT_RADIUS * 2.0).abs() < f32::EPSILON);
        editor.ui_scale = f64::NAN;
        assert_eq!(editor.handle_radius(), HANDLE_RADIUS);
    }

    #[test]
    fn unavailable_history_buttons_are_drawn_dimmed() {
        let mut editor = test_editor();
        let paint = |editor: &Editor| {
            let mut buffer = vec![0_u32; 48 * 48];
            draw_toolbar_icon(&mut buffer, 48, 48, ToolbarButton::Undo, 8, 8, 32, editor);
            buffer
        };
        let disabled = paint(&editor);
        let brightest = |buffer: &[u32]| buffer.iter().map(|pixel| pixel & 0xff).max().unwrap_or(0);
        assert!(brightest(&disabled) < 0xff);
        editor.document.add(
            Annotation::line(
                Point::new(0.0, 0.0),
                Point::new(3.0, 3.0),
                StrokeStyle::default(),
            )
            .expect("line"),
        );
        assert_eq!(brightest(&paint(&editor)), 0xff);
    }

    #[test]
    fn editor_background_skips_only_the_overwritten_presentation_area() {
        let source = noisy_frame(40, 30);
        let mut editor = test_editor();
        editor.selection = PixelRect {
            x: 35,
            y: 26,
            width: 8,
            height: 8,
        };
        let covered = presentation_area(&editor, 40, 30);
        assert_eq!(
            covered,
            Some(raster::Rect {
                x: 35,
                y: 26,
                width: 5,
                height: 4
            })
        );
        let mut expected = reference_dimmed(&source);
        blit_frame(
            &mut expected,
            40,
            30,
            editor.presentation_frame(),
            0,
            35,
            26,
        );
        let mut actual = vec![0xdead_beef; 40 * 30];
        draw_dimmed_background(&mut actual, &source, covered, None);
        blit_frame(&mut actual, 40, 30, editor.presentation_frame(), 0, 35, 26);
        assert_eq!(actual, expected);
    }

    fn line_gesture(tool: Tool, style: StrokeStyle) -> Gesture {
        Gesture {
            tool,
            style,
            shape: GestureShape::Segment {
                start: Point::new(1.0, 1.0),
                current: Point::new(6.0, 6.0),
            },
        }
    }

    #[test]
    fn selection_normalizes_drag_direction() {
        let selection =
            PixelRect::between(PixelPoint { x: 90, y: 70 }, PixelPoint { x: 10, y: 20 })
                .expect("non-empty selection");
        assert_eq!(
            selection,
            PixelRect {
                x: 10,
                y: 20,
                width: 80,
                height: 50,
            }
        );
    }

    #[test]
    fn annotation_points_are_local_and_clamped() {
        let selection = PixelRect {
            x: 100,
            y: 50,
            width: 40,
            height: 20,
        };
        assert_eq!(
            selection.to_annotation_point(PixelPoint { x: 110, y: 55 }),
            Point::new(10.0, 5.0)
        );
        assert_eq!(
            selection.to_annotation_point_clamped(PixelPoint { x: 999, y: -20 }),
            Point::new(39.0, 0.0)
        );
    }

    #[test]
    fn selection_edges_can_include_the_last_source_pixel() {
        let frame = test_editor().frame;
        let edge = PixelPoint { x: 99, y: 99 }.clamp_to_edges(&frame);
        assert_eq!(edge, PixelPoint { x: 8, y: 8 });
        assert_eq!(
            PixelPoint { x: 99, y: 99 }.clamp_to_pixels(&frame),
            PixelPoint { x: 7, y: 7 }
        );

        let selection =
            PixelRect::between(PixelPoint { x: 0, y: 0 }, edge).expect("selection is non-empty");
        assert_eq!((selection.width, selection.height), (8, 8));
    }

    #[test]
    fn gesture_preview_draws_directly_into_the_presentation_buffer() {
        let mut buffer = vec![0x00_102030; 8 * 8];
        let selection = PixelRect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        };
        let gesture = line_gesture(
            Tool::Line,
            StrokeStyle::new(Color::rgba(255, 230, 0, 96), 2.0).expect("valid style"),
        );

        draw_gesture_preview(&mut buffer, 8, 8, selection, &gesture);

        assert!(buffer.iter().any(|pixel| *pixel != 0x00_102030));
        assert!(
            buffer.iter().all(|pixel| *pixel != 0x00_ffe600),
            "translucent preview should blend instead of overwriting"
        );
    }

    #[test]
    fn committed_cache_refreshes_only_when_document_changes() {
        let mut editor = test_editor();
        let original = editor.frame.clone();
        editor.gesture = Some(line_gesture(
            Tool::Line,
            StrokeStyle::new(Color::RED, 2.0).expect("valid style"),
        ));

        assert!(editor.commit_active_gesture().expect("gesture commits"));
        let committed = editor
            .document
            .flatten(&original)
            .expect("document flattens");
        assert_eq!(editor.committed_frame(), &committed);

        assert!(editor.undo(&noisy_frame(8, 8)).expect("undo succeeds"));
        assert_eq!(editor.committed_frame(), &original);
        assert!(editor.redo(&noisy_frame(8, 8)).expect("redo succeeds"));
        assert_eq!(editor.committed_frame(), &committed);
        assert!(editor.clear().expect("clear succeeds"));
        assert_eq!(editor.committed_frame(), &original);
    }

    #[test]
    fn gesture_keeps_its_original_tool_and_style_and_exports_exactly() {
        let mut editor = test_editor();
        let style = StrokeStyle::new(Color::rgba(12, 34, 56, 255), 3.0).expect("valid style");
        let gesture = Gesture {
            tool: Tool::Pen,
            style,
            shape: GestureShape::Path(vec![
                Point::new(1.0, 1.0),
                Point::new(3.0, 3.0),
                Point::new(6.0, 2.0),
            ]),
        };
        let annotation =
            Editor::annotation_for_gesture(&gesture).expect("gesture creates an annotation");
        let expected = flatten(&editor.frame, &[annotation]).expect("expected image flattens");
        editor.gesture = Some(gesture);

        // A keyboard tool change during the drag must not reinterpret its shape.
        editor.tool = Tool::Rectangle;
        editor.color = PALETTE[5];
        editor.width_index = 3;

        let exported = editor.export_frame().expect("active gesture exports");
        assert_eq!(exported, expected);
        let retried = editor.export_frame().expect("output can be retried");
        assert_eq!(retried, expected);
        assert_eq!(editor.committed_frame(), &expected);
        assert!(matches!(
            editor.document.annotations(),
            [Annotation::Pen(_)]
        ));
        assert!(editor.gesture.is_none());
    }

    #[test]
    fn gesture_update_reports_only_visible_changes() {
        let style = StrokeStyle::default();
        let mut gesture = line_gesture(Tool::Line, style);
        assert!(!gesture.update(Point::new(6.0, 6.0)));
        assert!(gesture.update(Point::new(5.0, 6.0)));
        assert!(!gesture.update(Point::new(5.0, 6.0)));

        let mut path = Gesture {
            tool: Tool::Pen,
            style,
            shape: GestureShape::Path(vec![Point::new(1.0, 1.0)]),
        };
        assert!(!path.update(Point::new(1.5, 1.5)));
        assert!(path.update(Point::new(3.0, 1.0)));
    }

    #[test]
    fn toolbar_layout_does_not_panic_on_a_narrow_capture() {
        let selection = PixelRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let layout = ToolbarLayout::for_selection(selection, 8, 8, 1.0);
        assert!(layout.button_size > 0);
        assert!(layout.x >= 0);
        assert!(layout.y >= 0);
    }

    #[test]
    fn toolbar_scales_for_high_density_displays() {
        let selection = PixelRect {
            x: 100,
            y: 100,
            width: 500,
            height: 300,
        };
        let normal = ToolbarLayout::for_selection(selection, 1920, 1080, 1.0);
        let high_density = ToolbarLayout::for_selection(selection, 3840, 2160, 2.0);

        assert_eq!(normal.button_size, DEFAULT_BUTTON_SIZE);
        assert_eq!(high_density.button_size, DEFAULT_BUTTON_SIZE * 2);
    }

    #[test]
    fn every_toolbar_button_renders_a_visual_icon() {
        let editor = test_editor();
        for button in ToolbarButton::ALL {
            let mut buffer = vec![0_u32; 48 * 48];
            draw_toolbar_icon(&mut buffer, 48, 48, button, 8, 8, 32, &editor);
            assert!(
                buffer.iter().any(|pixel| *pixel != 0),
                "{button:?} should render visible icon pixels"
            );
        }
    }

    #[test]
    fn extended_shape_gestures_create_the_requested_annotation_types() {
        for (tool, expected) in [
            (Tool::Ellipse, "ellipse"),
            (Tool::Redact, "redact"),
            (Tool::Pixelate, "pixelate"),
        ] {
            let gesture = line_gesture(tool, StrokeStyle::default());
            let annotation = Editor::annotation_for_gesture(&gesture).expect("valid gesture");
            assert!(matches!(
                (expected, annotation),
                ("ellipse", Annotation::Ellipse(_))
                    | ("redact", Annotation::Redact(_))
                    | ("pixelate", Annotation::Pixelate(_))
            ));
        }
    }

    #[test]
    fn text_draft_commits_as_an_editable_object() {
        let mut editor = test_editor();
        editor.text_draft = Some(TextDraft {
            position: Point::new(1.0, 1.0),
            callout_anchor: Some(Point::new(0.0, 0.0)),
            text: "Fast".to_owned(),
            color: Color::WHITE,
            size: 14.0,
        });

        assert!(editor.commit_text_draft().expect("text should commit"));
        assert!(matches!(
            editor.document.annotations(),
            [Annotation::Text(_)]
        ));
        assert!(editor.text_draft.is_none());
    }

    #[test]
    fn clicking_an_object_keeps_it_visible() {
        let mut editor = test_editor();
        let gesture = line_gesture(Tool::Line, StrokeStyle::default());
        editor
            .document
            .add(Editor::annotation_for_gesture(&gesture).expect("line annotation"));
        editor.refresh_committed_preview().expect("preview");
        editor.tool = Tool::Select;
        assert!(editor
            .begin_object_transform(Point::new(3.0, 3.0))
            .expect("click selects the line"));
        assert!(!editor.commit_active_gesture().expect("click commits"));
        assert!(editor.manipulation_base.is_none());
        assert!(
            editor.committed_preview.is_some(),
            "the annotation must stay in the presentation frame after a click"
        );
    }

    #[test]
    fn arrow_keys_nudge_one_pixel_or_ten_with_shift() {
        assert_eq!(arrow_nudge(NamedKey::ArrowLeft, false), Some((-1, 0)));
        assert_eq!(arrow_nudge(NamedKey::ArrowDown, false), Some((0, 1)));
        assert_eq!(arrow_nudge(NamedKey::ArrowRight, true), Some((10, 0)));
        assert_eq!(arrow_nudge(NamedKey::ArrowUp, true), Some((0, -10)));
        assert_eq!(arrow_nudge(NamedKey::Enter, false), None);
    }

    #[test]
    fn resize_handles_map_to_matching_cursors() {
        assert_eq!(ResizeHandle::Move.cursor_icon(), CursorIcon::Move);
        assert_eq!(ResizeHandle::North.cursor_icon(), CursorIcon::NsResize);
        assert_eq!(ResizeHandle::West.cursor_icon(), CursorIcon::EwResize);
        assert_eq!(
            ResizeHandle::SouthEast.cursor_icon(),
            CursorIcon::NwseResize
        );
        assert_eq!(
            ResizeHandle::SouthWest.cursor_icon(),
            CursorIcon::NeswResize
        );
    }

    #[test]
    fn nudging_moves_the_selected_object_and_is_undoable() {
        let source = noisy_frame(16, 16);
        let mut editor = test_editor();
        editor.tool = Tool::Select;
        editor.document.add(
            Annotation::rectangle(
                Point::new(1.0, 1.0),
                Point::new(4.0, 4.0),
                StrokeStyle::default(),
            )
            .expect("rectangle"),
        );
        editor.selected = Some(0);
        let origin = editor.document.annotation(0).expect("annotation").bounds();
        assert!(editor.nudge(3, -1, &source).expect("nudge"));
        let moved = editor.document.annotation(0).expect("annotation").bounds();
        assert_eq!(
            (moved.left() - origin.left(), moved.top() - origin.top()),
            (3.0, -1.0)
        );
        assert!(editor.undo(&noisy_frame(8, 8)).expect("undo"));
        let restored = editor.document.annotation(0).expect("annotation").bounds();
        assert_eq!(restored, origin);
    }

    #[test]
    fn select_tool_nudges_the_region_when_nothing_is_selected() {
        let source = noisy_frame(16, 16);
        let mut editor = test_editor();
        editor.tool = Tool::Select;
        assert!(!editor
            .nudge(0, -1, &source)
            .expect("already at the top edge"));
        assert!(editor.nudge(3, 2, &source).expect("move the region"));
        assert_eq!((editor.selection.x, editor.selection.y), (3, 2));
        assert_eq!(editor.frame.width(), 8);
        assert!(editor.undo(&source).expect("undo the move"));
        assert_eq!((editor.selection.x, editor.selection.y), (0, 0));

        // With an object selected the arrows move the object instead.
        editor.document.add(
            Annotation::rectangle(
                Point::new(1.0, 1.0),
                Point::new(4.0, 4.0),
                StrokeStyle::default(),
            )
            .expect("rectangle"),
        );
        editor.selected = Some(0);
        assert!(editor.nudge(1, 0, &source).expect("move the object"));
        assert_eq!((editor.selection.x, editor.selection.y), (0, 0));
    }

    #[test]
    fn crop_mode_nudge_moves_the_capture_rectangle_inside_the_source() {
        let source = noisy_frame(16, 16);
        let mut editor = test_editor();
        editor.tool = Tool::Crop;
        assert!(!editor
            .nudge(-1, 0, &source)
            .expect("already at the left edge"));
        assert!(editor.nudge(10, 2, &source).expect("move right"));
        assert_eq!((editor.selection.x, editor.selection.y), (8, 2));
        assert_eq!(editor.selection.width, 8);
        assert_eq!(editor.frame.width(), 8);
        assert!(!editor
            .nudge(1, 0, &source)
            .expect("clamped at the right edge"));
    }

    #[test]
    fn crop_resize_is_clamped_inside_the_source() {
        let original = PixelRect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        };
        let resized = ResizeHandle::SouthEast.resize_pixel_rect(
            original,
            PixelPoint { x: 8, y: 8 },
            PixelPoint { x: 99, y: 99 },
            8,
            8,
        );
        assert!(resized.right() <= 8);
        assert!(resized.bottom() <= 8);
        assert!(resized.width >= MIN_SELECTION_SIZE);
        assert!(resized.height >= MIN_SELECTION_SIZE);
    }

    #[test]
    fn object_drag_replaces_the_committed_cache_instead_of_adding_a_third_frame() {
        let mut editor = test_editor();
        let gesture = line_gesture(Tool::Line, StrokeStyle::default());
        let annotation = Editor::annotation_for_gesture(&gesture).expect("line annotation");
        editor.document.add(annotation);
        editor
            .refresh_committed_preview()
            .expect("preview should render");
        editor.tool = Tool::Select;

        assert!(editor
            .begin_object_transform(Point::new(3.0, 3.0))
            .expect("drag preview should initialize"));
        assert!(editor.committed_preview.is_none());
        assert!(editor.manipulation_base.is_some());
        assert!(editor.update_gesture(Point::new(4.0, 4.0)));
        assert!(editor.commit_active_gesture().expect("drag should commit"));
        assert!(editor.manipulation_base.is_none());
        assert!(editor.committed_preview.is_some());
    }

    /// Repaints like the overlay does and checks every frame against a full repaint.
    struct RepaintHarness {
        source: Frame,
        width: u32,
        height: u32,
        scale: f64,
        buffer: Vec<u32>,
        ops: Option<Vec<paint::PaintOp>>,
    }

    impl RepaintHarness {
        fn new(source: Frame, scale: f64) -> Self {
            let (width, height) = (source.width(), source.height());
            Self {
                buffer: vec![0x00ab_cdef; (width * height) as usize],
                source,
                width,
                height,
                scale,
                ops: None,
            }
        }

        /// Renders one editor frame incrementally, asserts it equals a full
        /// repaint, and returns the area that was repainted.
        fn frame(
            &mut self,
            editor: &Editor,
            hovered_button: Option<ToolbarButton>,
            hovered_item: Option<PopupItem>,
            step: &str,
        ) -> paint::Damage {
            let source = self.source.clone();
            let view = EditorView {
                source: &source,
                editor,
                hovered_button,
                hovered_item,
                scale: self.scale,
            };
            let (width, height) = (self.width, self.height);
            self.check(step, |buffer, previous, spare| {
                render_editor_frame(buffer, width, height, &view, previous, spare)
            })
        }

        /// The same for a selection-phase frame, which is also compared with the
        /// reference frame that dims the screen, then decorates the selection.
        fn selection_frame(&mut self, selection: Option<PixelRect>, step: &str) -> paint::Damage {
            let source = self.source.clone();
            let view = SelectionView {
                source: &source,
                selection,
                scale: self.scale,
            };
            let (width, height) = (self.width, self.height);
            let damage = self.check(step, |buffer, previous, spare| {
                render_selection_frame(buffer, width, height, &view, previous, spare)
            });
            assert!(
                self.buffer == reference_selection_frame(&source, selection, self.scale),
                "at {}x, step {step:?}: the selection frame differs from the reference",
                self.scale
            );
            damage
        }

        fn check(
            &mut self,
            step: &str,
            render: impl Fn(
                &mut [u32],
                Option<&[paint::PaintOp]>,
                Vec<paint::PaintOp>,
            ) -> (Vec<paint::PaintOp>, paint::Damage),
        ) -> paint::Damage {
            let (ops, damage) = render(&mut self.buffer, self.ops.as_deref(), Vec::new());
            self.ops = Some(ops);
            let mut full = vec![0x0012_3456; self.buffer.len()];
            render(&mut full, None, Vec::new());
            if let Some(index) = (0..full.len()).find(|index| full[*index] != self.buffer[*index]) {
                let width = self.width as usize;
                panic!(
                    "at {}x, step {step:?}: pixel ({}, {}) is {:06x} after the incremental \
                     repaint but {:06x} after a full one (damage {damage:?})",
                    self.scale,
                    index % width,
                    index / width,
                    self.buffer[index],
                    full[index]
                );
            }
            damage
        }
    }

    fn area(damage: paint::Damage) -> i64 {
        damage.area()
    }

    fn run_scripted_session(scale: f64) {
        let source = noisy_frame(960, 600);
        let screen = 960_i64 * 600;
        let mut editor = test_editor();
        editor.selection = PixelRect {
            x: 50,
            y: 40,
            width: 240,
            height: 150,
        };
        editor.frame = source
            .crop(PhysicalRect::new(PhysicalPoint::new(50, 40), 240, 150).expect("crop rect"))
            .expect("crop");
        editor.ui_scale = scale;
        assert!(
            text_bgrx_bounds(Point::new(0.0, 0.0), "Hi", 14.0).is_some(),
            "the UI font is missing, so text would go untested"
        );
        let mut harness = RepaintHarness::new(source.clone(), scale);
        let mut frame =
            |editor: &Editor, button, item, step: &str| harness.frame(editor, button, item, step);

        assert_eq!(area(frame(&editor, None, None, "first frame")), screen);
        assert!(frame(&editor, None, None, "nothing changed").is_empty());

        // Toolbar hover and tooltips.
        for (step, button) in [
            ("hover a tool", Some(ToolbarButton::ALL[1])),
            ("hover the next tool", Some(ToolbarButton::ALL[2])),
            ("hover the color button", Some(ToolbarButton::ALL[15])),
            ("leave the toolbar", None),
        ] {
            let damage = frame(&editor, button, None, step);
            assert!(area(damage) * 4 < screen, "{step}: {damage:?}");
        }

        // A pen stroke only repaints around its newest segment.
        for (tool, color) in [(Tool::Pen, PALETTE[0]), (Tool::Highlighter, PALETTE[3])] {
            editor.tool = tool;
            editor.color = color;
            editor.gesture = Some(Gesture {
                tool,
                style: editor.style().expect("style"),
                shape: GestureShape::Path(vec![Point::new(20.0, 30.0)]),
            });
            frame(&editor, None, None, "stroke starts");
            for index in 1..12 {
                let x = 20.0 + index as f32 * 15.0;
                let y =
                    30.0 + (index % 3) as f32 * 20.0 + if tool == Tool::Pen { 0.0 } else { 15.0 };
                assert!(editor.update_gesture(Point::new(x, y)));
                let damage = frame(&editor, None, None, "stroke grows");
                let damage = damage.bounding().expect("a new segment repaints something");
                assert!(
                    damage.width() < 80 && damage.height() < 80,
                    "{tool:?}: {damage:?}"
                );
            }
            assert!(editor.commit_active_gesture().expect("commit stroke"));
            frame(&editor, None, None, "stroke committed");
        }

        // Shape previews repaint the union of the old and new shape.
        for tool in [
            Tool::Rectangle,
            Tool::Ellipse,
            Tool::Arrow,
            Tool::Redact,
            Tool::Pixelate,
        ] {
            editor.tool = tool;
            editor.gesture = Some(Gesture {
                tool,
                style: editor.style().expect("style"),
                shape: GestureShape::Segment {
                    start: Point::new(60.0, 20.0),
                    current: Point::new(60.0, 20.0),
                },
            });
            for (x, y) in [(90.0, 50.0), (130.0, 70.0), (110.0, 110.0), (70.0, 60.0)] {
                editor.update_gesture(Point::new(x, y));
                let damage = frame(&editor, None, None, "shape preview");
                assert!(area(damage) * 3 < screen, "{tool:?}: {damage:?}");
            }
            assert!(editor.commit_active_gesture().expect("commit shape"));
            frame(&editor, None, None, "shape committed");
        }

        // Select, move and resize an object (the rectangle at 60,20 .. 70,60).
        editor.tool = Tool::Select;
        assert!(editor
            .begin_object_transform(Point::new(60.0, 40.0))
            .expect("select"));
        assert!(editor.selected.is_some());
        frame(&editor, None, None, "drag starts");
        for (x, y) in [(64.0, 44.0), (75.0, 52.0), (90.0, 47.0)] {
            editor.update_gesture(Point::new(x, y));
            frame(&editor, None, None, "object moves");
        }
        editor.commit_active_gesture().expect("commit move");
        frame(&editor, None, None, "move committed");
        let bounds = editor
            .selected
            .and_then(|index| editor.document.annotation(index))
            .map(Annotation::bounds)
            .expect("selected bounds");
        editor
            .begin_object_transform(Point::new(bounds.right(), bounds.bottom()))
            .expect("resize starts");
        for (dx, dy) in [(5.0, 3.0), (12.0, 9.0)] {
            editor.update_gesture(Point::new(bounds.right() + dx, bounds.bottom() + dy));
            frame(&editor, None, None, "object resizes");
        }
        editor.commit_active_gesture().expect("commit resize");
        frame(&editor, None, None, "resize committed");

        // Text and callout drafts while typing.
        editor.text_draft = Some(TextDraft::new(
            Point::new(30.0, 100.0),
            None,
            editor.color,
            editor.text_size(),
        ));
        frame(&editor, None, None, "text draft opens");
        for character in "Hi there".chars() {
            editor
                .text_draft
                .as_mut()
                .expect("draft")
                .text
                .push(character);
            let damage = frame(&editor, None, None, "typing");
            assert!(area(damage) * 4 < screen, "typing: {damage:?}");
        }
        editor.commit_text_draft().expect("commit text");
        frame(&editor, None, None, "text committed");
        editor.text_draft = Some(TextDraft::new(
            Point::new(150.0, 90.0),
            Some(Point::new(120.0, 60.0)),
            PALETTE[5],
            editor.text_size(),
        ));
        for character in "Note".chars() {
            editor
                .text_draft
                .as_mut()
                .expect("draft")
                .text
                .push(character);
            frame(&editor, None, None, "typing a callout");
        }
        editor.escape().expect("discard the callout");
        frame(&editor, None, None, "callout discarded");

        // Color and width popups with hovered items.
        for kind in [PopupKind::Color, PopupKind::Width] {
            editor.toggle_popup(kind);
            frame(&editor, None, None, "popup opens");
            let layout = editor.popup_layout(960, 600, scale).expect("popup layout");
            for item in layout.items().take(4) {
                frame(&editor, None, Some(item), "popup item hovered");
            }
            editor.toggle_popup(kind);
            frame(&editor, None, None, "popup closes");
        }

        // Resizing the capture region, then undo and redo.
        editor.selected = None;
        let corner = PixelPoint {
            x: editor.selection.right(),
            y: editor.selection.bottom(),
        };
        assert!(editor.begin_region_drag(corner, ResizeHandle::SouthEast));
        frame(&editor, None, None, "region drag starts");
        for (dx, dy) in [(6, 4), (20, 11), (35, 30), (-15, -10)] {
            editor.update_crop(
                PixelPoint {
                    x: corner.x + dx,
                    y: corner.y + dy,
                },
                960,
                600,
            );
            frame(&editor, None, None, "region resizes");
        }
        assert!(editor.commit_crop(&source).expect("commit region"));
        frame(&editor, None, None, "region committed");
        for _ in 0..3 {
            editor.undo(&source).expect("undo");
            frame(&editor, None, None, "undo");
        }
        editor.redo(&source).expect("redo");
        frame(&editor, None, None, "redo");
    }

    fn rect(x1: i32, y1: i32, x2: i32, y2: i32) -> Option<PixelRect> {
        PixelRect::between(PixelPoint { x: x1, y: y1 }, PixelPoint { x: x2, y: y2 })
    }

    fn run_selection_session(scale: f64) {
        let source = noisy_frame(960, 600);
        let screen = 960_i64 * 600;
        let mut harness = RepaintHarness::new(source, scale);
        let mut frame = |selection, step: &str| harness.selection_frame(selection, step);

        assert_eq!(frame(None, "first frame").area(), screen);
        assert_eq!(frame(None, "pointer moves, nothing selected").area(), 0);

        // Drag out a selection from a corner, growing and shrinking it.
        frame(rect(300, 200, 301, 201), "selection starts");
        for step in 1..40 {
            let damage = frame(
                rect(300, 200, 300 + step * 9, 200 + step * 6),
                "selection grows",
            );
            assert!(damage.area() * 4 < screen, "growing: {damage:?}");
        }
        assert_eq!(frame(rect(300, 200, 651, 434), "same size").area(), 0);
        for step in (1..40).rev() {
            frame(
                rect(300, 200, 300 + step * 9, 200 + step * 6),
                "selection shrinks",
            );
        }
        // The dragged corner crosses the anchor on both axes.
        for (x, y) in [(250, 150), (100, 50), (200, 120), (500, 400)] {
            frame(rect(300, 200, x, y), "corner crosses the anchor");
        }
        // The readout slides below when the selection touches the top of the
        // screen, and the selection is clipped at every edge.
        for (a, b) in [
            ((100, 0), (400, 300)),
            ((0, 0), (960, 600)),
            ((900, 500), (960, 600)),
            ((0, 590), (50, 600)),
            ((955, 2), (960, 5)),
        ] {
            frame(rect(a.0, a.1, b.0, b.1), "selection at the screen edge");
        }
        // A highlighted window replaces the drag, then moves to another window.
        for window in [
            rect(60, 40, 500, 380),
            rect(300, 220, 860, 560),
            rect(310, 230, 870, 570),
            rect(100, 100, 120, 110),
        ] {
            frame(window, "window highlight");
        }
        frame(None, "selection disappears");
        frame(rect(10, 10, 950, 590), "large selection");
    }

    #[test]
    fn incremental_selection_repaint_matches_a_full_repaint_at_1x() {
        run_selection_session(1.0);
    }

    #[test]
    fn incremental_selection_repaint_matches_a_full_repaint_at_1_5x() {
        run_selection_session(1.5);
    }

    #[test]
    fn incremental_selection_repaint_matches_a_full_repaint_at_2x() {
        run_selection_session(2.0);
    }

    #[test]
    fn selection_and_editor_frames_can_follow_each_other_in_one_buffer() {
        // The overlay keeps one buffer across the phases, so the first editor
        // frame is diffed against the last selection frame.
        let source = noisy_frame(960, 600);
        let mut harness = RepaintHarness::new(source.clone(), 1.0);
        harness.selection_frame(rect(100, 80, 600, 400), "dragging");
        let mut editor = test_editor();
        editor.selection = rect(100, 80, 600, 400).expect("selection");
        editor.frame = source
            .crop(PhysicalRect::new(PhysicalPoint::new(100, 80), 500, 320).expect("crop"))
            .expect("crop");
        harness.frame(&editor, None, None, "editor opens");
        harness.frame(&editor, Some(ToolbarButton::ALL[2]), None, "hover");
    }

    #[test]
    fn incremental_editor_repaint_matches_a_full_repaint_at_1x() {
        run_scripted_session(1.0);
    }

    #[test]
    fn incremental_editor_repaint_matches_a_full_repaint_at_1_5x() {
        run_scripted_session(1.5);
    }

    #[test]
    fn incremental_editor_repaint_matches_a_full_repaint_at_2x() {
        run_scripted_session(2.0);
    }

    /// The selection-phase rows of [editor_frame_cost].
    fn selection_frame_cost(label: &str, width: u32, height: u32, scale: f64) {
        type Pick = fn(i32, i32, usize) -> PixelRect;
        let scenarios: [(&str, Pick); 3] = [
            (
                "selection: drag out a region, 4 px a frame",
                |w, h, frame| {
                    let f = i32::try_from(frame).unwrap_or_default();
                    PixelRect {
                        x: w / 5,
                        y: h / 5,
                        width: u32::try_from(w * 2 / 5 + f * 4).unwrap_or_default(),
                        height: u32::try_from(h * 2 / 5 + f * 3).unwrap_or_default(),
                    }
                },
            ),
            (
                "selection: highlight jumps between two windows",
                |w, h, frame| {
                    let (x, y) = if frame % 2 == 0 {
                        (w / 10, h / 10)
                    } else {
                        (w * 3 / 10, h * 3 / 10)
                    };
                    PixelRect {
                        x,
                        y,
                        width: u32::try_from(w / 2).unwrap_or_default(),
                        height: u32::try_from(h / 2).unwrap_or_default(),
                    }
                },
            ),
            ("selection: move a region, 4 px a frame", |w, h, frame| {
                let f = i32::try_from(frame).unwrap_or_default();
                PixelRect {
                    x: w / 5 + f * 4,
                    y: h / 5 + f * 2,
                    width: u32::try_from(w * 3 / 5).unwrap_or_default(),
                    height: u32::try_from(h * 3 / 5).unwrap_or_default(),
                }
            }),
        ];
        let source = noisy_frame(width, height);
        let (w, h) = (
            i32::try_from(width).expect("fits"),
            i32::try_from(height).expect("fits"),
        );
        for (name, pick) in scenarios {
            let mut full_buffer = vec![0_u32; (width * height) as usize];
            let mut buffer = vec![0_u32; (width * height) as usize];
            let mut ops = None;
            let (mut full_ms, mut incremental_ms) = (Vec::new(), Vec::new());
            for frame in 0..=60 {
                let view = SelectionView {
                    source: &source,
                    selection: Some(pick(w, h, frame)),
                    scale,
                };
                let started = std::time::Instant::now();
                paint_selection(&mut full_buffer, width, height, &view);
                let full = started.elapsed().as_secs_f64() * 1000.0;
                let started = std::time::Instant::now();
                let (new_ops, _) = render_selection_frame(
                    &mut buffer,
                    width,
                    height,
                    &view,
                    ops.as_deref(),
                    Vec::new(),
                );
                let incremental = started.elapsed().as_secs_f64() * 1000.0;
                ops = Some(new_ops);
                if frame > 0 {
                    full_ms.push(full);
                    incremental_ms.push(incremental);
                }
            }
            assert!(buffer == full_buffer, "{name}: incremental output differs");
            full_ms.sort_by(f64::total_cmp);
            incremental_ms.sort_by(f64::total_cmp);
            let (full, incremental) = (
                full_ms[full_ms.len() / 2],
                incremental_ms[incremental_ms.len() / 2],
            );
            println!(
                "| {label} | {name} | {full:.2} | {incremental:.3} | {:.0}x |",
                full / incremental.max(1e-6)
            );
        }
    }

    /// Per-frame editor paint cost, full repaint (the previous behavior) against the
    /// incremental repaint, for common interactions. Run with
    /// `cargo test --release editor_frame_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing benchmark, run explicitly with --release"]
    fn editor_frame_cost() {
        type Setup = fn(&mut Editor);
        type Step = fn(&mut Editor, usize) -> Option<ToolbarButton>;
        fn start_pen(editor: &mut Editor) {
            editor.tool = Tool::Pen;
            editor.gesture = Some(Gesture {
                tool: Tool::Pen,
                style: editor.style().expect("style"),
                shape: GestureShape::Path(vec![Point::new(40.0, 40.0)]),
            });
        }
        let scenarios: [(&str, Setup, Step); 7] = [
            (
                "pen stroke, one new segment per frame",
                start_pen,
                |editor, frame| {
                    let t = frame as f32;
                    editor.update_gesture(Point::new(
                        40.0 + t * 6.0,
                        40.0 + (t * 0.3).sin() * 60.0 + 80.0,
                    ));
                    None
                },
            ),
            (
                "rectangle preview follows the pointer",
                |editor| {
                    editor.tool = Tool::Rectangle;
                    editor.gesture = Some(Gesture {
                        tool: Tool::Rectangle,
                        style: editor.style().expect("style"),
                        shape: GestureShape::Segment {
                            start: Point::new(100.0, 100.0),
                            current: Point::new(100.0, 100.0),
                        },
                    });
                },
                |editor, frame| {
                    let t = frame as f32;
                    editor.update_gesture(Point::new(200.0 + t * 3.0, 180.0 + t * 2.0));
                    None
                },
            ),
            (
                "drag a selected object",
                |editor| {
                    editor.tool = Tool::Select;
                    editor
                        .begin_object_transform(Point::new(50.0, 70.0))
                        .expect("object drag starts");
                    assert!(editor.gesture.is_some(), "the benchmark drags an object");
                },
                |editor, frame| {
                    let t = frame as f32;
                    editor.update_gesture(Point::new(50.0 + t * 4.0, 70.0 + t * 2.0));
                    None
                },
            ),
            (
                "toolbar hover moves between buttons",
                |_| {},
                |_, frame| Some(ToolbarButton::ALL[frame % 6]),
            ),
            (
                "typing in a text draft",
                |editor| {
                    editor.text_draft = Some(TextDraft::new(
                        Point::new(300.0, 200.0),
                        None,
                        editor.color,
                        editor.text_size(),
                    ));
                },
                |editor, frame| {
                    let draft = editor.text_draft.as_mut().expect("draft");
                    if draft.text.len() > 40 {
                        draft.text.clear();
                    }
                    draft.text.push(char::from(b'a' + (frame % 26) as u8));
                    None
                },
            ),
            (
                "resize the capture region",
                |editor| {
                    editor.tool = Tool::Select;
                    let corner = PixelPoint {
                        x: editor.selection.right(),
                        y: editor.selection.bottom(),
                    };
                    assert!(editor.begin_region_drag(corner, ResizeHandle::SouthEast));
                },
                |editor, frame| {
                    let offset = i32::try_from(frame).unwrap_or_default() * 3;
                    let corner = PixelPoint {
                        x: editor.selection.right() - 100 + offset,
                        y: editor.selection.bottom() - 80 + offset / 2,
                    };
                    editor.update_crop(corner, u32::MAX, u32::MAX);
                    None
                },
            ),
            ("redraw with nothing changed", |_| {}, |_, _| None),
        ];
        const FRAMES: usize = 60;
        let median = |samples: &mut Vec<f64>| {
            samples.sort_by(f64::total_cmp);
            samples[samples.len() / 2]
        };
        println!("| Resolution | Interaction | Full repaint (ms) | Incremental (ms) | Speedup |");
        println!("|---|---|---:|---:|---:|");
        for (label, width, height, scale) in
            [("1080p", 1920_u32, 1080_u32, 1.0), ("4K", 3840, 2160, 2.0)]
        {
            let source = noisy_frame(width, height);
            let selection = PixelRect {
                x: i32::try_from(width / 5).expect("fits"),
                y: i32::try_from(height / 5).expect("fits"),
                width: width * 3 / 5,
                height: height * 3 / 5,
            };
            for (name, setup, step) in scenarios {
                let mut editor = test_editor();
                editor.selection = selection;
                editor.frame = source
                    .crop(
                        PhysicalRect::new(
                            PhysicalPoint::new(selection.x, selection.y),
                            selection.width,
                            selection.height,
                        )
                        .expect("crop rect"),
                    )
                    .expect("crop");
                editor.ui_scale = scale;
                editor.document.add(
                    Annotation::rectangle(
                        Point::new(40.0, 60.0),
                        Point::new(260.0, 200.0),
                        StrokeStyle::default(),
                    )
                    .expect("rectangle"),
                );
                editor.refresh_committed_preview().expect("flatten");
                setup(&mut editor);
                let mut full_buffer = vec![0_u32; (width * height) as usize];
                let mut buffer = vec![0_u32; (width * height) as usize];
                let mut ops = None;
                let (mut full_ms, mut incremental_ms) = (Vec::new(), Vec::new());
                for frame in 0..=FRAMES {
                    let hovered_button = step(&mut editor, frame);
                    let view = EditorView {
                        source: &source,
                        editor: &editor,
                        hovered_button,
                        hovered_item: None,
                        scale,
                    };
                    let started = std::time::Instant::now();
                    paint_editor(&mut full_buffer, width, height, &view);
                    let full = started.elapsed().as_secs_f64() * 1000.0;
                    let started = std::time::Instant::now();
                    let (new_ops, _) = render_editor_frame(
                        &mut buffer,
                        width,
                        height,
                        &view,
                        ops.as_deref(),
                        Vec::new(),
                    );
                    let incremental = started.elapsed().as_secs_f64() * 1000.0;
                    ops = Some(new_ops);
                    // The first frame is a full repaint in both cases.
                    if frame > 0 {
                        full_ms.push(full);
                        incremental_ms.push(incremental);
                    }
                }
                assert!(buffer == full_buffer, "{name}: incremental output differs");
                let (full, incremental) = (median(&mut full_ms), median(&mut incremental_ms));
                println!(
                    "| {label} | {name} | {full:.2} | {incremental:.3} | {:.0}x |",
                    full / incremental.max(1e-6)
                );
            }
            selection_frame_cost(label, width, height, scale);
        }
    }
}
