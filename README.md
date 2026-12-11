<p align="center">
  <img src="assets/rustshot-logo-light.png" alt="RustShot logo" width="420">
</p>

<p align="center">
  <a href="https://github.com/CodyKoInABox/rustshot/actions/workflows/ci.yml"><img src="https://github.com/CodyKoInABox/rustshot/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4" alt="Windows 10 and 11">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-orange" alt="MIT license"></a>
</p>

RustShot is a fast, lightweight screenshot and annotation tool for Windows. It combines familiar
region capture with a native editor, configurable global shortcuts, automatic workflows, and
low-overhead tray operation.

**[Visit the RustShot website](https://codykoinabox.github.io/rustshot/)**

## RustShot vs. Lightshot

- **86.46% less RAM**
- **64.76% faster startup**
- **70.61% faster copying**
- **45.49% faster screenshot activation**

[See the full benchmark.](benchmarks/reports/20260802-112030.md)

## Download

RustShot is distributed through [GitHub Releases](https://github.com/CodyKoInABox/rustshot/releases/latest)
as a portable 64-bit Windows application. The latest published release is v1.0.0. Changes listed
under *Unreleased* in the [changelog](CHANGELOG.md), such as the clipboard fixes, launch at Windows
startup, and the redesigned Settings and tray, ship with the next release. No installer is required: extract the ZIP and run
`rustshot.exe` on Windows 10 or Windows 11.

## What's new since v1.0.0

These changes are on `main` and ship with the next release:

- Copy puts a PNG and a classic bitmap on the clipboard, which fixes screenshots that pasted
  transparent, flipped, or shifted ([#5](https://github.com/CodyKoInABox/rustshot/issues/5)).
  Optionally, it can also offer the screenshot as a file (a checkbox in Settings).
- Optional launch at Windows startup.
- Redesigned Settings dialog and tray menu, with quick toggles, a configurable left-click action,
  friendly shortcut labels, and a first-run tip.
- Faster PNG saving, faster release builds overall, and less repainting while dragging a selection.
- A lighter editor: drawing, previews, dragging, typing and hovering repaint only the pixels that
  changed, so each editor frame does far less work, especially on 4K screens.
- Faster copying: copy shares the image instead of copying it, compresses the clipboard PNG in
  parallel, and converts the bitmap on several threads. On a 3840x2160 screenshot under Wine, the
  editor export, bitmap and PNG together went from about 53 ms to 16 ms. Since then the clipboard
  PNG uses fdeflate bands, which under Wine were 1.9x faster than the old path on 2 cores and 4.5x
  on 8; on 1 core the copy keeps the old path.
- Cheaper selection repaints: dragging or moving a region repaints only what changed, and on CPUs
  with AVX2 the overlay dims and copies screen rows with AVX2 code (same pixels).
- Pin to screen (`F` or the last toolbar button), with a tray item to close all pins and an optional
  shortcut that pins the image on the clipboard.
- English and Português (Brasil), chosen from the Windows language or in Settings.
- With Select and nothing selected, the arrow keys move the captured region.

See the [changelog](CHANGELOG.md) for details.

## Highlights

- Full-screen capture for the monitor under the pointer or the complete virtual desktop.
- Resizable region selection with move and edge controls. Hover a window to highlight it and click
  to capture exactly that window, or drag for a free region.
- Pen, highlighter, line, arrow, rectangle, ellipse, text, and callout tools.
- Secure redaction, pixelation, crop, object editing, and undo/redo.
- Lossless clipboard export (PNG plus a classic bitmap, so it pastes into any app), PNG/JPEG saving,
  and native printing. *(Clipboard formats improved since v1.0.0; see the next release.)*
- **Pin to screen:** keep a capture, annotations included, floating above your windows (see below).
- Optional automatic copy and automatic save after region selection.
- Configurable global shortcuts and remembered editor preferences.
- Native Windows interface with no browser or webview runtime.
- English and Português (Brasil), chosen from the Windows language or in Settings.
- Local-only operation with no telemetry or upload service.

## Quick start

RustShot starts in the system tray. The default shortcuts are:

| Shortcut | Action |
| --- | --- |
| `Ctrl+Shift+F10` | Select and edit a region |
| `Ctrl+Shift+F11` | Capture and save the current monitor |

An optional third shortcut, **Repeat last region**, captures the area you selected last time again
with no overlay, using the same copy and save settings as a region capture. It is off until you set
one in **Settings > Keyboard shortcuts**; the tray menu item of the same name works either way.
RustShot remembers the region in memory only, so it starts empty after a restart.

The first time RustShot starts it shows a one-time tray notification with your shortcuts. The tray
tooltip shows your current shortcuts. Left-clicking the tray icon starts a region capture
by default; **Settings** can change that to a full-screen capture or to opening the tray menu.
The tray menu provides capture commands (with their shortcuts), the screenshots folder, settings,
quick toggles for automatic copy, automatic save, and launch at Windows startup, diagnostics, and
quit. Settings and Quit are disabled while a capture is in progress.
Shortcuts, output format, monitor scope, cursor capture, automatic copy, and automatic save are all
configurable from **Settings**, which is grouped into General, Keyboard shortcuts, Capture, and
Saving and image quality. It follows the Windows message font and scales with display DPI, and
works from the keyboard: Tab moves between controls, underlined letters are Alt shortcuts, Enter
saves, and Esc cancels. Focus rectangles and the underlined letters are always shown, each field is
named by the label before it, and hovering the Reset, Clear and Browse buttons says what they do.
Settings and the tray menu follow the Windows app theme (dark or light) and change live when
you switch it; **Color theme** in Settings can force light or dark. In a high-contrast theme
RustShot uses the system colours.

**Português (Brasil):** a interface inteira também está em português do Brasil. O RustShot usa o
idioma do Windows e, se preferir, **Idioma** nas Configurações troca na hora.

## Region editor

After selecting a region, annotations remain editable until export.

| Key | Action |
| --- | --- |
| `V` | Select, move, resize, or restyle an object |
| `P`, `H`, `L`, `A` | Pen, highlighter, line, arrow |
| `R`, `E` | Rectangle, ellipse |
| `T`, `Q` | Text box, callout; `Shift+Enter` inserts a line break |
| `B`, `M` | Secure redaction, pixelation |
| `D` | Eraser tool; click an object to delete it |
| `Delete` | Delete the selected object |
| `G` | Crop the captured region (also: drag the region's handles with Select to resize it; undo covers it) |
| `I` | Eyedropper |
| `K` / `Shift+K` | Cycle the preset colors / open the custom color dialog |
| `U` / `Ctrl+Z` | Undo |
| `Y` / `Ctrl+Y` / `Ctrl+Shift+Z` | Redo |
| `X` | Clear annotations |
| `S`, `C`, `O` (or `Ctrl+S`, `Ctrl+C`, `Ctrl+P`) | Save As, copy, print |
| `F` | Pin the image to the screen (also the last toolbar button). While selecting, before the editor opens, `F` pins the region being dragged out, or the highlighted window, where it is |
| Arrow keys | Nudge the selected object by 1 px (10 px with `Shift`); with the crop tool, or with Select and nothing selected, move the captured region |
| `Enter` | Copy |
| `Escape` | Step back: close a popup or discard the text being typed, then cancel a drag, then deselect the selected object, and only then cancel the capture |

### Pinned screenshots

`F` (or the pin button, the last one on the toolbar) turns the image, annotations included, into a
borderless window that stays on top of other windows at the place where it was captured, and
closes the editor. Pin as many as you like; they stay until you close them.

| Action | What it does |
|---|---|
| Drag | Move the pin |
| Mouse wheel | Zoom in or out around the pointer (10% to 800%, stops at 100%) |
| `Ctrl` + wheel | Change the opacity |
| Double-click, or `Esc` | Close the pin |
| Right-click | Copy, Save As, Zoom 100%, Opacity, Close |
| `Ctrl+C`, `Ctrl+S`, `0` or `1`, `+` / `-` | The same from the keyboard, once the pin has focus (click it first) |

A pin holds one copy of the image in memory (a 1920x1080 image is 7.9 MiB) and does nothing while
it sits there: no timer, no thread, no repaint. Copy and Save As use the original image, not the zoomed one.

Zoomed pins are smoothed: above or below 100% the image is drawn with Windows' halftone filter,
which softens enlarged pixels and averages shrunken ones. At 100% the pixels are copied exactly.
While the wheel is still turning the pin uses a faster filter and redraws smoothly once the wheel
rests, and keeps that smoothed image until the zoom changes, so later repaints are cheap. A new pin starts with the opacity you last chose on any pin (kept until RustShot exits).

**Close all pins** appears in the tray menu while at least one pin is open.

**Pin the clipboard image** with an optional global shortcut, off by default. Set it in
Settings > Keyboard shortcuts > **Pin clipboard image** (press the keys, or use **Clear** to turn it
off), or set `pin_clipboard_shortcut` in `config.toml` (for example
`pin_clipboard_shortcut = "Ctrl+Shift+F9"`). It pins the bitmap on the clipboard, from RustShot or
any other program, at the mouse pointer. The key is left out of `config.toml` while it is unset.

Secure redaction is flattened into opaque black pixels in the exported image. Pixelation is also
applied directly to exported pixels rather than stored as a removable overlay.

## Settings and files

RustShot stores its configuration and bounded diagnostic log in the current Windows user's
application configuration directory. Screenshots are never included in logs.

Supported settings include:

- independent full-screen and region shortcuts, plus an optional repeat-last-region shortcut;
- current-monitor or virtual-desktop capture;
- optional cursor inclusion;
- PNG compression and JPEG quality;
- automatic region copy and save;
- window snapping in the region selector (on by default);
- the colour theme of Settings and the tray menu: follow Windows (default), light, or dark (`theme` in
  `config.toml`);
- the interface language: automatic from the Windows display language (default), English, or
  Português (Brasil) (`language` = `"auto"`, `"en"` or `"pt-BR"` in `config.toml`);
- letting the region selector cover all displays so one selection can span monitors (off by default);
- optionally copying screenshots as a file too (a checkbox in Settings, `clipboard_include_file` in
  `config.toml`, off by default);
- launch at Windows startup (off by default);
- what a left-click on the tray icon does (region capture by default);
- autosave destination; and
- last-used editor tool, color, and stroke width.

### Launch at Windows startup

**Launch at Windows startup** is off by default. Turn it on with the checkbox in **Settings** or
the checkable **Launch at Windows startup** item in the tray menu. RustShot adds a per-user entry
under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` that starts the current executable
with `--autostart`, so it opens silently in the tray. No administrator rights are needed, and it
works with the portable ZIP.

The registry is the only place this option is stored. If you move the portable executable while the
option is on, RustShot updates the stored path the next time it starts. If you disable RustShot in
Task Manager's **Startup apps** tab or in **Settings > Apps > Startup**, RustShot shows the option
as off and does not turn it back on. Turning it on again from RustShot re-enables it.

### Copying

**Copy** puts the screenshot on the clipboard as a PNG and as a classic bitmap, so it pastes as an
image into browsers, chat apps, Office, Paint, and image editors. To also paste it as a file into
File Explorer or an attachment field, set `clipboard_include_file = true` in `config.toml`. The
file is written to `%TEMP%\Rustshot\clipboard` only when an app asks for it, and only the four
newest files from the last day are kept. The option is off by default because some apps, such as
Outlook, attach a file instead of inserting the image when a file is offered.

The **Create diagnostic report** tray command produces a reviewable text report containing version,
architecture, relevant settings, paths, and recent errors.

## Performance

The repository includes a repeatable, black-box Windows benchmark against Lightshot. In the
published 30-iteration run, both applications completed every measured trial successfully:

| Metric | Lightshot | RustShot |
| --- | ---: | ---: |
| Overlay activation, median | 94.46 ms | 51.49 ms |
| Overlay activation, p95 | 100.24 ms | 62.86 ms |
| Copy completion, median | 122.16 ms | 35.90 ms |
| Private memory | 20.91 MiB | 2.83 MiB |

Results are specific to the recorded machine and configuration. The complete methodology and
environment are available in the [benchmark report](benchmarks/reports/20260802-112030.md).

## Build from source

Requirements:

- 64-bit Windows 10 or Windows 11
- Rust 1.90 or newer
- Visual Studio Build Tools with the **Desktop development with C++** workload

```powershell
cargo build --release --locked
.\target\release\rustshot.exe
```

## Project information

- [Website](https://codykoinabox.github.io/rustshot/)
- [Changelog](CHANGELOG.md)
- [Support and diagnostics](SUPPORT.md)
- [Security policy](SECURITY.md)
- [Contributing](CONTRIBUTING.md)
- [Architecture](ARCHITECTURE.md)
- [Brand assets](BRANDING.md)

## License

RustShot is available under the [MIT License](LICENSE).
