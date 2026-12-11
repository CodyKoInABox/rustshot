# Changelog

All notable user-visible changes to RustShot are recorded here. RustShot follows semantic
versioning for the desktop application and its persisted configuration, not for the unpublished
internal Rust library crate.

## [Unreleased]

### Added
- **Pin a region while selecting it.** Before the editor opens, pressing `F` while dragging out a region, or while a window is highlighted, pins that region where it is on the screen and closes the overlay without opening the editor. The editor's hint bar now lists `F Pin`.
- **Close all pins** in the tray menu, shown only while at least one pin is open.
- **Optional shortcut to pin the clipboard image.** Set `pin_clipboard_shortcut` in `config.toml`
  (unset by default, and not written to the file while unset). It pins the bitmap image on the clipboard at
  the mouse pointer. It can be set in Settings, under Keyboard shortcuts, with the same key
  recorder and Clear button as the repeat-last-region shortcut.
- Pinned screenshots are smoothed when zoomed in, not only when zoomed out; at 100% the pixels stay
  exact. New pins start with the opacity last chosen on any pin.

- **Pin to screen.** In the editor, the new last toolbar button or the `F` key pins the image,
  annotations included, as a borderless always-on-top window at the place it was captured, and
  closes the editor. Drag to move, mouse wheel to zoom around the pointer (stops at 100%),
  `Ctrl` + wheel for opacity, double-click or `Esc` to close, and a right-click menu with
  Copy, Save As, Zoom 100%, Opacity and Close. Any number of pins can be open. A pin is one Win32
  window with one copy of the pixels and no timer or thread, so it costs no CPU while it sits there.
  It follows the dark theme for its menu and works at any DPI, per monitor. It adds about 25 KiB
  to the executable (1.3%).

### Fixed
- **Editor hint bar on small screens.** In Brazilian Portuguese at 1024 px wide and 144 DPI (under Wine), the
  shortcut hint bar ran past the right edge of the screen and cut off "Esc Cancelar". When the bar
  doesn't fit, it now leaves out its lowest-priority items, whole items only, starting with Color.

### Performance
- **Faster repaints of zoomed pins.** Once the wheel rests, a zoomed pin keeps the smoothed image it
  drew, so later repaints (for example when a window that covered the pin moves away) just copy it
  instead of smoothing the image again. The copy is dropped when the zoom changes, and skipped
  above 64 MiB, where the pin smooths on every repaint as before.

- Smaller executable: the tray menu labels are now set in one loop, the language setting is
  read and written by hand instead of with serde derives, and placeholder filling is simpler.
  No behavior change.

- **Cheaper selection repaints.** The overlay's dim and copy row kernels have an AVX2 build, chosen
  at run time (the baseline x86-64 build had no 32-bit vector multiply, so dimming ran scalar). The
  output is identical. Headless, Wine: the highlight jumping between windows 0.66 / 2.7 ms to
  0.41 / 2.1 ms at 1080p / 4K, and a full repaint of the dimmed screen about 2x cheaper.
- The informational perf job compares the overlay benchmark with a stored baseline and warns in
  the job summary; it never fails.

- **Selecting a region repaints less.** The selection phase now uses the same damage tracking as
  the editor instead of its own special case, and dragging an edge repaints only the strips between
  the old and the new edge. Headless median per frame (Wine, release build; a Windows runner will
  differ), 1080p / 4K: drag out a region 0.77 / 2.40 ms to 0.05 / 0.12 ms, move it 1.19 / 4.24 ms to
  0.07 / 0.20 ms, the highlight jumping between windows 0.87 / 3.05 ms to 0.67 / 2.73 ms, resizing the
  editor's region 1.03 / 2.32 ms to 0.37 / 1.05 ms.
- The informational Windows perf workflow now also reports the overlay's per-frame cost.

### Added

- **Português (Brasil).** The whole interface (Settings, tray menu and tooltip, balloons, error
  dialogs, the editor's tooltips and hint bar, and the headings of the diagnostic report) is also
  available in Brazilian Portuguese. It is picked from the Windows display language (any Portuguese
  gives pt-BR), and a new **Language** setting (`language` = `"auto"`, `"en"` or `"pt-BR"` in
  `config.toml`, omitted while it is `"auto"`) can force either one. A change applies at once.
  The strings live in one compile-time table (`src/i18n.rs`), with English as the fallback and
  tests for placeholders, menu and Settings shortcut letters, and label widths. Log lines and
  configuration keys stay English, and the system message-box buttons follow the Windows language.
  The release exe (mingw build) grows by about 36 KB, from 2,119,168 to 2,155,520 bytes:
  about 12 KB of Portuguese text and string tables, and about 22 KB of lookup and formatting code
  and of code for the new setting.
- With the **Select tool and nothing selected, the arrow keys move the capture region** by 1 px
  (10 px with Shift), as they already did with Crop. The move can be undone.
- **Dark mode** for Settings and the tray menu. They follow the Windows app theme
  (Settings > Personalization > Colors) and switch live when it changes. A new **Color theme**
  setting (`theme` = `"system"`, `"light"` or `"dark"` in `config.toml`, omitted while it is the default
  "follow Windows") can force either. It dark-themes the title bar, background, text, fields,
  buttons and scroll bar, and the tray menu where Windows allows it (1809 or newer). Older builds,
  and high-contrast themes, keep the standard system look. It adds no crate and does no work
  until Settings opens or the tray menu is shown. The system message boxes (errors, confirmations)
  and Notepad (for diagnostics) stay light; Windows does not theme them.
- **Settings accessibility**: focus rectangles and the underlined Alt letters are always shown,
  fields are tied to their labels (checked by tests), screen readers are told when a shortcut
  field or the shortcut hint changes, and the Reset, Clear, Browse, Restore defaults buttons and
  shortcut fields have hover text.
- **The region can be resized while editing.** The Select tool (and the Crop tool) now show
  resize handles on the capture region; drag a corner or edge to grow or shrink it, with a live
  size readout. Region changes go through undo and redo in order with your annotations.
- **Selections across monitors** (opt-in). Turn on **Region selector covers all displays** in Settings
  (`region_all_displays = true` in `config.toml`, omitted while off) and the region selector covers
  the whole virtual desktop, so one selection can span monitors, including monitors with negative
  coordinates or a different scale. Off by default: it freezes every display instead of one, which
  uses more memory.
- **Repeat last region**: an optional global shortcut (off by default; set it in Settings under
  Keyboard shortcuts) and a tray menu item that capture the last selected region again with no
  overlay, then copy and/or autosave like a normal region capture. The region is remembered in
  memory only. If it is no longer on screen, for example after unplugging a monitor, RustShot says
  so instead of capturing something else. The new `repeat_region_shortcut` key in `config.toml` is
  omitted while unset, so older versions can still read the file.
- **Color and width popups.** Clicking the editor's color button opens a palette of 12 preset
  swatches (the current one is ringed), a bar showing the current color, and a "..." button for
  the custom color dialog; clicking the width button opens a list of the four stroke widths (or
  text sizes with the text tools). They close when you pick, press Esc, or click elsewhere, scale
  with the display, and open on the side of the toolbar away from the selection.
- Tiny **shortcut letters** in the corner of the toolbar buttons (and in the tooltips), for
  example the P on the pen. They are drawn with the built-in 5x7 bitmap font, so they stay
  legible at 100% scaling, and are skipped on buttons too narrow for them.
- The hint bar changes with what you are doing: typing text, a popup being open, or an object
  being selected.
- **Snap to windows** in the region selector. Before you drag, RustShot highlights the visible
  window under the pointer, using its real frame bounds (without the invisible resize border).
  Click once to select exactly that window, or drag for a free region as before. Minimized,
  cloaked (other virtual desktops), click-through and fully transparent windows, the desktop and
  RustShot's own windows are ignored, and overlapping windows follow their on-screen order. The
  window list is read once when the overlay opens, so pointer moves stay cheap. Turn it off with
  **Snap to windows** in Settings (or `snap_to_windows = false` in `config.toml`).
- Editor keyboard: **Ctrl+C**, **Ctrl+S** and **Ctrl+P** copy, save and print (they did nothing
  before), **Ctrl+Shift+Z** redoes, and the **arrow keys** nudge the selected object by 1 px
  (10 px with Shift) or, with the crop tool, move the captured region.
- The pointer over the crop rectangle and over object handles now shows matching resize and move
  cursors instead of always a crosshair.
- Optional **Launch at Windows startup**. Turn it on in Settings or with the checkable
  "Launch at Windows startup" tray menu item. It is off by default and uses the per-user
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry, so it needs no administrator
  rights and works with the portable executable. The entry starts RustShot silently in the tray
  with `--autostart`. If the executable is moved, the stored path is updated the next time
  RustShot starts. Disabling RustShot in Task Manager's Startup apps or in Windows Settings is
  respected and shown as off.
- Optional **copy as file**: tick **Also copy as a file** in Settings (or set `clipboard_include_file = true` in `config.toml`) to also offer
  copied screenshots as a PNG file, so pasting into File Explorer or a mail attachment field
  works. It is off by default because some apps (for example Outlook) attach a file instead of
  inserting the image when a file is offered. The file is written only when an app asks for it,
  into `%TEMP%\Rustshot\clipboard`, which keeps at most the four newest files from the last day.
- **Tray left-click action.** Settings now lets you choose what a left-click on the tray icon does:
  capture a region (the default), capture the full screen, or show the tray menu. The tray
  tooltip lists your current shortcuts.
- Quick **Auto-copy selected region** and **Auto-save selected region** toggles in the tray menu,
  and the capture items show their shortcuts.
- A one-time tray notification on first run says RustShot is running and which shortcuts to use.
  It is remembered in `config.toml` (`first_run_tip_shown`) and never repeats. Note that a build
  older than this change refuses a config file that contains that key.
- Small **Reset** buttons next to each shortcut field restore the default shortcut.
- Tiny monochrome icons on the main tray menu items.
- Settings now scrolls when it does not fit the screen, for example with large text scaling or on
  a small display, and scrolls to keep the focused control visible.

### Changed

- **The editor repaints only what changed.** Drawing, shape previews, dragging or resizing an
  object, typing, popups, tooltips, toolbar hover and region resizing now repaint (and present)
  just the affected pixels instead of the whole screen. In a headless benchmark of the editor's
  paint code (median per frame, no GPU or window), a pen stroke went from 1.9 ms to 0.08 ms at
  1080p and from about 8 ms to 0.1 ms at 4K; resizing the capture region, the heaviest case, went
  from about 12 ms to 2.3 ms at 4K. A test compares every frame of a scripted editing session with a
  full repaint at 100%, 150% and 200% scaling.
- Copying a screenshot is faster. The clipboard PNG is now compressed in parallel bands (zlib level 1,
  Sub filter, plain RGB instead of RGBA), the bitmap is converted on several threads, and the editor
  no longer copies the whole image when you press copy, save or print. On a 3840x2160 screenshot under
  Wine on an 8-thread box that is about 3x less encode work on the critical path (about 53 ms down to
  16 ms for the editor export, bitmap and PNG together). The clipboard PNG is also smaller on UI content.
- The clipboard PNG is now compressed with fdeflate bands instead of zlib level 1. fdeflate only
  codes literals and runs of zeros, and the bands are filtered and compressed 64 KiB at a time
  while still in cache. On a 3840x2160 corpus of six screenshots under Wine, pinned to 1, 2, 4 and
  8 cores, the total time to build the clipboard PNG was 1.1x, 1.9x, 2.9x and 4.5x faster than the
  old single-threaded png crate path, and 1.8x, 1.7x, 1.5x and 1.5x faster than the zlib level 1
  bands. The files are about a third larger than zlib level 1 on UI content (still about 11%
  smaller than the old path overall). With a single thread the copy keeps the old png crate path,
  because the bands are slower there on Windows. Real Windows numbers are in the pull request.
- **Esc steps back one level at a time**: it closes an open popup or discards the text or
  callout being typed, then cancels a drag, then deselects the selected object, and only then
  cancels the capture. Esc never deletes annotations.
- **K now cycles the preset colors** (the palette grew from 6 to 12) and **Shift+K** opens the
  custom color dialog. K used to open the dialog; right-clicking the color button still does.
- The selection size readout now sits just above the selection's top-left corner instead of over
  its top-right pixels, scales with the display, and slides inside only when the selection
  touches the top of the screen. Formatting it no longer allocates on every drag frame.
- The editor toolbar shows thin dividers between its tool, history, style and output groups, and
  dims the Undo and Redo icons when there is nothing to undo or redo.
- Saving a PNG at the default and best compression settings now uses every core (up to 8): the
  image is filtered and compressed in horizontal bands in parallel and joined into one standard
  zlib stream. File sizes are within 1% of before (usually 0.1–1.5% smaller) and the files read in
  every PNG decoder. On a 3840x2160 screenshot under Wine on an 8-thread Linux box it took
  72 ms instead of 502 ms (mixed content) and 20 ms instead of 99 ms (a UI shot). On Windows CI
  it is in the `Performance` job summary. Fast mode is unchanged.
- The clipboard is now owned by a small hidden window on its own thread instead of the editor
  window, so clipboard data does not depend on the editor's lifetime.
- The Settings dialog is regrouped into General, Keyboard shortcuts, Capture, and Saving and image
  quality. It now follows the Windows message font, scales correctly on high-DPI and
  mixed-DPI displays (including when it is dragged to another monitor), and has a proper tab
  order, Alt mnemonics, Enter to save, and Esc to cancel.
- Shortcuts are shown in the familiar form (Ctrl+Shift+F10, in Ctrl, Alt, Shift, Win order) in
  Settings, the tray menu, and the tray tooltip. The `config.toml` format is unchanged.
- Shortcut problems appear as a red line under the shortcut fields instead of a popup: both
  shortcuts the same, or a shortcut that another app already owns. If another app owns a shortcut
  when RustShot starts, a tray notification says so instead of a dialog.
- The global shortcuts are released while Settings is open, so the current combinations can be
  typed into the shortcut fields again.
- The JPEG quality and PNG compression rows, and the hint under them, follow the selected format.
- The right-hand column of the Capture options is aligned.
- Settings and Quit are greyed out in the tray menu while a capture is in progress, instead of
  showing an error message.
- The product name is spelled **RustShot** in all dialogs, menus, and messages.
- Saving a PNG is faster: about 2.2x at the default setting and 2.6x at the fast setting on a
  3840x2160 screenshot, with files about 6-8% smaller.
- Release builds use fat link-time optimization and speed-optimized code generation. Annotation
  flattening is about 3x faster, JPEG encoding about 2x, and PNG encoding up to 2.5x, for a ~3%
  larger executable.
- The region overlay repaints only the area that changed while you drag a selection, and skips
  dimming pixels the editor immediately covers. Selection drag frames take about a third of the
  time at 4K.
- The tray icon is decoded when RustShot is built instead of at every start, which also drops
  the image-decoding code from the executable (120-250 KB smaller).
- Including the mouse pointer in a capture (on by default) no longer copies the whole screen
  through a GDI bitmap twice; only the pixels under the pointer are touched, which takes the
  pointer step from tens of milliseconds to well under one at 4K.
- Screen capture uses GDI directly instead of the `xcap` crate. Each capture no longer queries
  the display driver's mode several times, and the pixels are converted in one pass instead of
  two.

### Fixed

- The region overlay now keeps its window exactly over the captured pixels when Windows rescales or
  moves it because of a DPI change (a monitor with a different scale), instead of letting the
  selection drift from the screenshot.
- The region overlay no longer risks showing an unpainted (black or white) window for a moment
  when it opens: the dimmed screenshot is now painted in the same call that shows the window,
  instead of waiting for the event loop's first redraw message. This needs a look on real Windows
  (the compositor cannot be observed under Wine).
- A drawing helper no longer panics when asked to fill a rectangle that lies entirely off the
  right edge of the screen.
- On high-DPI displays the editor's resize handles, their hit areas, the tooltips and the
  shortcut hint bar stayed at their 96 DPI size. They now scale with the display like the
  toolbar. The hint bar also no longer covers the toolbar's bottom row when the selection fills
  the screen; it moves to the top-left corner instead.
- Clicking an object with the Select tool no longer makes every annotation disappear from the
  editor until the next edit (the export was always correct).
- A pointer image Windows cannot describe (some hidden or custom cursors) no longer aborts the
  whole capture with "failed to inspect the native cursor image"; the capture is taken without it.
- Left-clicking the tray icon could open the tray menu and start a capture at the same time.
- Copied screenshots now paste correctly in more apps
  ([#5](https://github.com/CodyKoInABox/rustshot/issues/5)). The clipboard now carries a real PNG
  (preferred by browsers, Discord, Slack, Teams, Office, GIMP, Photoshop, and Paint.NET) plus a
  classic bottom-up 32-bit bitmap that older apps such as Paint read. The previous top-down
  `BI_BITFIELDS` bitmap could paste flipped, shifted, or transparent in some apps.
- Saved PNGs now include an sRGB color tag and are stored as plain RGB when the image has no
  transparency, which is smaller and supported by every viewer.
- Copying no longer fails with "the clipboard is busy" when a clipboard manager or remote-desktop
  sync holds the clipboard for a moment. RustShot now retries for about a second instead of a
  tenth of a second, which costs nothing when the clipboard is free.
- The app manifest now also declares per-monitor DPI awareness the way Windows 10 version 1607
  expects, so captures are in real pixels there too (newer builds already used the newer setting).
- When a screenshot fails, for example on the lock screen or a secure desktop, the error dialog
  now includes the Windows reason (such as "Access is denied") instead of only "failed to capture".

## [1.0.1] - 2026-11-06

### Fixed

- Screenshots copied to the clipboard or saved as PNG could appear transparent or broken
  ([#5](https://github.com/CodyKoInABox/rustshot/issues/5)). Captures and clipboard images are now
  always opaque.
- An unreadable `config.toml`, such as one written by a newer schema, is no longer overwritten when
  editor preferences change. The first explicit Settings save copies the original file to
  `config.toml.bak` before repairing it.
- The screenshot folder opens through `%SystemRoot%\explorer.exe` instead of a bare command name
  resolved through the search path.
- README shortcut table: `D` selects the eraser tool, and `Delete` removes the selected object.

## [1.0.0] - 2026-08-03

### Added

- Full-screen and region capture workflows for 64-bit Windows.
- Vector annotation, secure redaction, pixelation, cropping, clipboard export, and printing.
- Configurable global shortcuts, image encoding, automatic copy, and automatic save.
- Single-instance enforcement for each Windows login session.
- Bounded local diagnostic logging and an on-demand support report.
- A versioned configuration schema and explicit compatibility policy.

- Locked-dependency CI, dependency advisory and license checks, native integration coverage, and
  automated portable Windows release packaging.

[1.0.1]: https://github.com/CodyKoInABox/rustshot/releases/tag/v1.0.1
[1.0.0]: https://github.com/CodyKoInABox/rustshot/releases/tag/v1.0.0
