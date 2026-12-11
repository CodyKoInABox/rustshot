# RustShot architecture

RustShot's first backend is Windows. The image model, annotation commands, encoder, and
configuration are platform-independent so another capture, clipboard, or printing backend can be
added without replacing the editor.

## Runtime flow

```text
Idle
 |-- full-screen shortcut --> Capture --> Encode --> Atomic autosave --> Idle
 `-- region shortcut -------> Capture --> Select
                                          |-- automatic copy/save --> Idle
                                          `-- Edit
                                               |-- Save As --> Idle
                                               |-- Copy ----> Idle
                                               |-- Print ---> Idle
                                               |-- Pin -----> Idle (the pin window stays)
                                               `-- Cancel --> Idle
```

The winit event-loop thread owns the tray icon, global-hotkey registration, Save As dialog, and
overlay window. Screen capture, encoding, and printer selection/spooling run on workers. The native
settings dialog has its own UI thread and submits validated candidates back to the event loop;
hotkey replacement and atomic persistence complete before the dialog reports success. The app
ignores repeated capture shortcuts until the current capture or settings session ends.

The tray menu items live in a thread-local on the event-loop thread. The tray click handler runs
before Windows shows the menu, so it refreshes check marks, shortcut text, and the enabled state
(Settings and Quit are disabled while busy) from a few atomics that mirror app state. Left-click
behavior comes from `tray_left_click`; the menu only opens on left-click in "Show the menu" mode.

A named Windows mutex prevents more than one RustShot tray process from running in the same login
session. The process also maintains a bounded local diagnostic log. On request, the tray generates a
plain-text support report from version, architecture, non-secret settings, paths, and recent errors;
captured pixels and clipboard contents are never logged.

## Modules

- `config`: validated, atomically persisted settings, editor preferences, and shortcut parsing.
- `i18n`: interface text. One `messages!` table maps each message id to its English and Brazilian
  Portuguese text and expands to an enum plus two static string arrays, so a lookup is an array
  index and nothing is allocated unless the text has `{0}`-style arguments. Portuguese entries left
  empty fall back to English. The language is the Windows display language (`GetUserDefaultUILanguage`,
  any `pt-*` gives pt-BR) unless `language` in the config says otherwise; Settings applies a change
  with `set_language`, and the UI reads the current language each time it builds text. Log lines and
  configuration keys are not translated.
- `platform/windows/theme`: the dark theme. A pure `resolve` picks the look from the setting, the
  Windows app mode (`AppsUseLightTheme) and high contrast; the glue sets the title bar
  (DWMWA_USE_IMMERSIVE_DARK_MODE), per-control themes (`DarkMode_Explorer`, `DarkMode_CFD`), WM_CTLCOLOR*
  brushes, and the tray menu mode (uxtheme ordinals 135/136, looked up at runtime). Every call fails
  soft, Windows before 1809 and high contrast stay standard, and the standard look touches nothing.
  It runs only when Settings opens, on WM_SETTINGCHANGE inside it, and when the tray menu is shown.
- `frame`: an owned RGBA image with a physical-pixel desktop origin and safe crop operations.
- `annotation`: editable vector objects, inverse-command history, hit testing, system-font text,
  secure raster effects, and flattening.
- `encode`: PNG/JPEG encoding and collision-safe, atomic output writes.
- `png_parallel`: the default and best PNG writer. It filters and deflates bands of rows on
  several threads, ends each band with a sync flush, and joins them into a single zlib stream
  (Adler-32 combined), so the output is a standard PNG. Bands can also be compressed with fdeflate
  (`Compression::Fdeflate`): its header and checksum are cut off, the final-block flag is cleared
  and an empty stored block is appended, which is the same marker a sync flush leaves. The
  clipboard PNG uses the Sub filter with fdeflate bands, or the png crate's own fdeflate mode when only
  one thread is available. Fast mode still uses the png crate's fdeflate path.
- `platform/windows/capture`: monitor and virtual-desktop capture.
- `snap`: platform-independent window snapping. It clips a z-ordered window list to the captured
  frame, answers "topmost window under this point", and tracks the hover/click/drag state.
- `platform/windows/windows_list`: enumerates visible top-level windows once, right after a region
  capture, using `EnumWindows` (topmost first) and the DWM extended frame bounds. It skips
  minimized, cloaked, click-through, fully transparent, desktop and RustShot's own windows.
- `dib`: platform-independent packed `CF_DIB` serialization (bottom-up, 32-bit `BI_RGB`, opaque).
- `platform/windows/clipboard`: lossless clipboard export from a hidden message-only owner window
  on its own thread. One session publishes `CF_DIB` and the registered `PNG` format as real data
  (Windows synthesizes `CF_DIBV5` and `CF_BITMAP`). With `clipboard_include_file`, it adds a
  delay-rendered `CF_HDROP` and `Preferred DropEffect`. `shutdown` destroys the owner window so
  `WM_RENDERALLFORMATS` writes delayed data before exit.
- `platform/windows/print`: native printer selection and aspect-fit raster printing.
- `platform/windows/pin`: pinned screenshots, one borderless topmost popup window per pin on the
  UI thread. The pin owns its pixels as a single top-down 32-bit DIB section (no second copy of the
  frame) and GDI paints from it with `BitBlt` at 100% and `StretchBlt` otherwise: nearest while
  enlarging or while the wheel is turning, halftone once it rests (a one-shot 150 ms timer that is
  killed again; nothing else ever runs while a pin is idle). The first smooth repaint after that rest keeps a copy of what it drew in a second DIB, and later repaints copy it with BitBlt; the copy is dropped on any zoom change and is not made above 64 MiB, so at most one extra scaled buffer exists per zoomed pin. The window is in physical pixels, so
  it appears at the capture's size and place under PerMonitorV2, and 100% is one image pixel per
  screen pixel (`WM_DPICHANGED` is ignored, so a pin dragged to a monitor with another scale
  keeps its pixel size). Hit testing answers `HTCAPTION`, so Windows runs the drag, and a double click
  on it closes the pin. Copy and Save As rebuild the original frame from the DIB and go to the app
  over the event-loop proxy, which owns the clipboard options and the save dialog. The context menu
  is a plain popup menu, so it follows the process-wide dark menu mode the tray menu already sets.
  Closing is posted, never done inside a handler, so the window state is only freed in
  `WM_NCDESTROY`.
- `platform/windows/autostart`: optional per-user `Run` startup entry, `StartupApproved` handling,
  and stored-path refresh for portable installs. The registry is its source of truth.
- `overlay`: region selection, handles, annotation gestures, toolbar, and object manipulation.
- `settings`: native Windows settings dialog, control validation, and folder-picker bridge. Its
  controls are created at runtime from a declarative `layout::Spec` (no resource template), so
  sizes follow the message font and window DPI. `settings/native` holds the Win32 plumbing: the
  in-memory dialog template, per-window DPI and font handling, and `WM_DPICHANGED` relayout.
- `platform/windows/balloon`: one-off tray balloon notifications through Shell_NotifyIcon. The
  tray crate owns the icon and exposes no balloons, so the icon id is found by trying the few ids
  its counter hands out; no WinRT toast.
- `menu_icons`: 16x16 tray menu icons drawn in code.
- `layout`: pure, unit-tested dialog layout engine (dialog units, groups, rows, tab order,
  mnemonics) with no Windows dependency.
- `app`: tray lifecycle, workers, automatic region actions, preference persistence, and exports.
- `single_instance`: per-session named-mutex ownership for the tray process.
- `diagnostics`: bounded local error logging and on-demand support-report generation.

## Compatibility boundaries

The persisted configuration carries an explicit schema version. Unversioned pre-1.0 files map to
schema 1, while unsupported future schemas are rejected before any overwrite. The desktop workflow
and schema follow the compatibility policy in `SUPPORT.md`.

The library target exists to separate and test internal modules. The Cargo package is not published,
so its Rust module API is not part of the 1.x compatibility promise.

## Annotation and history model

Annotations remain editable vector objects until export. Select-mode hit testing walks them from
front to back, while move, resize, style, add, delete, and clear operations record compact inverse
commands. Undo/redo therefore moves owned objects between history entries instead of cloning the
whole document or storing screen-sized bitmap snapshots.

Flattening preserves object order. Vector runs are rasterized together; text, solid redaction, and
pixelation flush those runs before changing pixels. This makes secure redaction part of the final
pixel data and prevents later export paths from accidentally revealing the covered source.

Crop applies to the original captured monitor once and rebases all remaining objects, avoiding
quality loss from repeatedly resampling an already-cropped bitmap.

## Memory and rendering model

RustShot keeps no screen-sized buffer while idle. A region session owns the captured monitor, its
selected crop, a small vector of objects, and the reusable presentation surface. The editor caches
the committed flattened crop and refreshes it only when history changes.

Window snapping adds no per-move work beyond a linear scan of at most a few dozen rectangles: the
window list is built once on the capture worker, so pointer moves never call into Windows. Only
the previous and the new highlight area are repainted, through the same incremental path as a drag.

By default the region selector covers only the monitor under the cursor, so the frozen screenshot and
the overlay window stay as small as possible. With `region_all_displays` the capture thread uses the
virtual-desktop capture instead: the overlay window is placed at the desktop's physical origin
(possibly negative) with the desktop's size, selections are cropped in absolute desktop
coordinates, and the exported frame keeps that origin. Windows can rescale or move a window that
spans monitors with different DPI, so the overlay answers `ScaleFactorChanged` with the screenshot's
size and puts the window back on the captured area if it was moved or resized (at most four
corrections, so a window the system keeps adjusting cannot loop). Toolbar and handle sizes follow
the window's own scale factor, so on mixed-DPI setups they use the scale of one monitor.

Repeat last region keeps one `PhysicalRect` in memory (not in `config.toml`, so it can never point at monitors
from an earlier session). The shortcut or tray item captures just that rectangle on the worker
thread, checks it still lies inside the virtual desktop, and sends the frame through the same
copy/autosave path as a region selection. No overlay or screen-sized buffer is involved.

Object dragging temporarily replaces that cache with one base frame that excludes the manipulated
object plus one small vector preview. It does not retain a third region-sized frame. Pointer moves
mutate the preview object in place, so idle movement and dragging do not clone the document.

System glyph rasterization is cached in a bounded 2,048-entry cache. Capture, encoding, and printer
work stay off the event loop, while the overlay uses a software buffer sized to the active monitor.
Softbuffer keeps that buffer between presents, so while a selection is dragged the overlay repaints
and presents only the pixels that changed.

Selection and editor frames are drawn by one routine each (`paint_selection` and `paint_editor`)
through a handful of primitives, and each frame runs it twice (`src/overlay/paint.rs`). First it
records a display list: one entry per drawing call, holding a hash of the call's arguments and the pixels it can touch, with nothing
painted. Diffing that list against the previous frame's gives the pixels that can differ (a pixel
touched only by calls that match, in order, comes out the same), kept as a few damage rectangles.
Then the routine runs again clipped to each rectangle, where every primitive writes exactly what
an unclipped call would, and only those rectangles are presented. Calls that read their
neighbours (pixelation) are repainted whole, the committed frame's blit carries a revision that
changes whenever its pixels may. A call that paints exactly its bounds with content that depends
only on those bounds (the undimmed region) is recorded as a "slot": replacing it with the same
call at other bounds damages only the strips between the two rectangles, so dragging an edge
repaints the edge and not the region. The dimmed background is one constant call that skips the
area the undimmed region will cover anyway. Tests compare every frame of scripted selection and
editor sessions with a full repaint at 1x, 1.5x and 2x.

The pixel kernels live in the platform-independent `raster` module; `examples/perf_bench.rs`
measures them headlessly. The editor's per-frame cost (full against incremental repaint) is
measured by an ignored test in the binary, since the overlay is Windows-only code:
`cargo test --release editor_frame_cost -- --ignored --nocapture`. It covers the selection phase
too, and the informational perf workflow runs it on a Windows runner.
