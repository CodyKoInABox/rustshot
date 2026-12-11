# Windows smoke test before a release

CI builds and tests RustShot, but it cannot use a real desktop or paste into real apps. Run this
checklist on a real Windows 10 or 11 PC before a release, with a release build of the commit to be
released. Tick each item and note the Windows build, display setup and scaling you used.
CONTRIBUTING.md has longer paste and capture checks for changes to those areas.

- [ ] **Paste a copy.** Capture a region with text and a strong color, press `Ctrl+C` or `Enter`,
      and paste with `Ctrl+V` into **Chrome**, **Discord**, **Paint** and **Word or PowerPoint**.
      Each shows the exact image: right way up, not shifted, not transparent or black, red stays red.
- [ ] **Paste as a file.** Set `clipboard_include_file = true` in `config.toml`, restart, copy
      again, and paste into a **File Explorer** folder. It creates a `Rustshot_<time>.png` that opens.
      Turn the option off again afterwards.
- [ ] **Overlay flash.** On a bright screen (a white page), press `Ctrl+Shift+F10`. The dimmed
      overlay appears without a bright flash or a frame of the undimmed screen.
- [ ] **Multi-monitor.** With two monitors, capture a region on each one, including a monitor to
      the left of or above the primary. The overlay opens on the right monitor and the result matches
      the selection. `Ctrl+Shift+F11` captures the monitor under the pointer.
- [ ] **All displays.** Turn on **Region selector covers all displays**, with monitors of different
      scaling. The overlay covers every display with the screenshot aligned, and a drag across
      monitors saves exactly the selected pixels.
- [ ] **Dark mode.** Switch Windows to dark mode. The Settings title bar, background, text, fields,
      buttons and scroll bar are dark, and the tray menu is dark too. Switch back to light.
- [ ] **Per-monitor DPI.** With one monitor at 100% and another at 150% or 200%, the overlay,
      toolbar and Settings are sharp and correctly sized on each monitor, and moving a capture
      between them rescales correctly.
- [ ] **Pins.** Press `F` in the editor.
  - [ ] In dark mode, right-click a pin: its menu is dark and readable.
  - [ ] `Ctrl` + wheel changes the opacity; close the pin and make a new one: it starts with that
        opacity. Zoom with the wheel: zoomed pins look smooth, and 100% is exact.
  - [ ] Open two pins: **Close all pins** appears in the tray menu and closes both, then disappears.
  - [ ] Set `pin_clipboard_shortcut` in `config.toml`, restart, copy an image, and press the
        shortcut: the clipboard image is pinned at the mouse pointer.
- [ ] **Portuguese.** With **Language** on automatic, set the Windows display language to
      Português (Brasil) and restart RustShot. Settings, the tray menu and the editor are in
      Portuguese. Set **Language** to English: it switches at once.
- [ ] **Launch at startup.** Turn on **Launch at Windows startup** in Settings or the tray menu,
      sign out and back in: RustShot starts silently in the tray. Turn it off again and check that it
      no longer starts.
- [ ] **Benchmark against Lightshot.** From the repository root, in an unlocked desktop session:

  ```powershell
  powershell.exe -NoProfile -STA -ExecutionPolicy Bypass `
    -File .\benchmarks\compare.ps1 `
    -RestartRunningApps
  ```

  The run finishes with 30 of 30 successful trials for both apps and writes a report under
  `benchmarks/reports/`. Compare it with the published report; see `benchmarks/README.md`.
