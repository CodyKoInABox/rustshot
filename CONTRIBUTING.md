# Contributing to RustShot

Bug fixes, documentation improvements, performance work, and focused feature contributions are
welcome. Large UI changes, new platform backends, and changes to persisted configuration are best
discussed in a GitHub issue before implementation.

## Development environment

RustShot targets 64-bit Windows 10 and Windows 11. Development requires Rust 1.90 or newer and the
Visual Studio C++ build tools.

The standard validation suite is:

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --release --locked
```

Pull requests are expected to describe user-visible behavior, include appropriate tests, and note
any Windows configurations exercised manually. Commits and issue attachments must not contain
private screenshots, unreviewed diagnostic data, signing credentials, or private keys.

Security vulnerabilities follow the private reporting process in [SECURITY.md](SECURITY.md).

Before a release, run the checklist in [docs/windows-smoke-test.md](docs/windows-smoke-test.md).

## Manual paste smoke test (Windows, about 5 minutes)

CI cannot paste into real apps, so check this on a real Windows desktop before a release that
touches clipboard or encoding code. Capture a region containing text and a strong color (for example
a red button), press **Ctrl+C** or **Enter** in the editor, then paste with **Ctrl+V** into each
target. Each one should show the exact image: the right way up, not shifted, not transparent or
black, with no color swap (red stays red).

| Target | Expected result |
| --- | --- |
| Paint | Image pastes at full size. |
| Word or PowerPoint | Image is inserted inline as a picture, not as an icon. |
| Outlook new mail body | Image is inserted inline. |
| Chrome or Edge: a Gmail draft, or any page with a paste box | Image is inserted inline. |
| Discord, Slack, Teams | Image upload preview appears. |
| Telegram and WhatsApp desktop | Image preview appears, offered as a photo. |
| GIMP (**Edit > Paste as > New Image**), Photoshop, or Paint.NET | Image opens with no transparency. |
| **Win+V** clipboard history | Shows a thumbnail; pasting from it works. |

Then:

1. Quit RustShot from the tray and paste into Paint again. The image must still paste.
2. Set `clipboard_include_file = true` in `config.toml`, restart, and copy again. Pasting into a
   File Explorer folder creates `Rustshot_<time>.png`. Recheck Word, Outlook, Discord, and Chrome
   above, and note any app that now shows a file or attachment instead of the image.
3. Save once as PNG and once as JPEG into a folder with non-ASCII characters (for example
   `C:\Capturas ação`). Both files open in Photos and in a browser.

## Manual capture smoke test (Windows, about 5 minutes)

Run this on a real desktop before a release that touches capture or DPI code. Capture a
region with **Ctrl+Shift+F10** and a full screen with **Ctrl+Shift+F11** in each case. The saved
or pasted image must match what was on screen: same size in pixels, nothing shifted or cropped.

| Setup | Expected result |
| --- | --- |
| One monitor at 100% and one at 150% or 200% scaling (**Settings > System > Display**) | Each monitor captures at its native pixel size and the region lines up with the selection on both. |
| A secondary monitor to the left of or above the primary (negative coordinates) | The overlay opens on that monitor and the saved region is the part you selected. |
| Monitor scope set to **Virtual desktop** with monitors of different sizes | One image of the whole desktop; unused gaps are black, not transparent. |
| Region selector with several overlapping windows open | Hovering highlights the topmost window under the pointer (not a minimized one or one on another virtual desktop); a click captures exactly that window; a drag still makes a free region. |
| Set **Repeat last region** in Settings, capture a region, then press the shortcut (or use the tray item) | The same screen area is captured with no overlay and handled like a region capture. Before any region exists, a balloon says there is nothing to repeat. After unplugging a monitor the region was on, an error says it is no longer on screen. |
| **Region selector covers all displays** on, with two monitors of different scaling and one to the left of the primary | The overlay covers both monitors with the screenshot exactly aligned (no shift or zoom when the pointer crosses monitors); a drag from one monitor into the other saves one image of exactly the selected pixels. Toolbar and handles use one monitor's scale. |
| Windows **Settings > Personalization > Colors > Choose your mode**: switch Dark and Light while RustShot Settings is open, then open the tray menu | Settings changes at once: title bar, background, text, fields, buttons and the scroll bar (on 1809 or newer); the tray menu matches the mode. **Color theme** in Settings forces light or dark. With a high-contrast theme on, the dialog uses system colors. No flicker or unreadable control in either mode, also at 150% scaling. |
| Narrator or NVDA on Settings, tabbing through every control | Each field is read with its label and value (a shortcut field reads its key combination, and again after you press a new one); Reset, Clear and Browse show a tooltip; focus rectangles are visible. |
| Windows **Settings > Time & language > Language** set to Português (Brasil) (or **Language** in RustShot Settings set to Português), then open Settings, the tray menu, the editor and hover its toolbar | Everything reads in Portuguese with no clipped or overlapping text at 100% and 150% scaling, the first-run tip and error dialogs are Portuguese, and **Language** switches both ways at once. |
| A semi-transparent window, a tooltip and an open context menu on screen | They appear in the capture. If any is missing, note which app and Windows build. |
| **HDR** turned on for the monitor (**Settings > System > Display > HDR**) | Ordinary windows look correct. HDR video or HDR-rendering apps can look washed out or too bright, which is a known GDI limit (see the website FAQ). |
| A protected video (Netflix or Prime Video in Edge) or a window excluded from capture | The area is black or missing, and RustShot does not crash or hang. |
| Capture while a UAC prompt is open or the PC is locked | Nothing is captured, or an error dialog appears. RustShot stays running and works again afterwards. |
