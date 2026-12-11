# RustShot vs. Lightshot benchmark

This is an interactive Windows black-box benchmark. It drives the installed applications through
the same visible region-capture workflow instead of comparing RustShot internals with unavailable
Lightshot internals.

The benchmark creates an 800x600 deterministic color pattern, opens each application's capture
overlay, selects the same 480x320 physical-pixel rectangle, copies it, and validates sampled pixels
and dimensions. It also samples startup readiness, idle resources, executable size, and reliability.

## Quick start

Run this from the repository root in an unlocked, interactive desktop session:

```powershell
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass `
  -File .\benchmarks\compare.ps1 `
  -RestartRunningApps
```

`-RestartRunningApps` temporarily stops running RustShot and Lightshot processes, benchmarks clean
instances sequentially, and relaunches the original executables when the run ends. Without this
switch, both applications must already be closed.

The default run builds RustShot in release mode under the isolated `target/benchmark-build`
directory, performs 3 warmups and 30 measured iterations per application, and randomly chooses
which application runs first. The isolated build avoids replacing a RustShot executable that may
already be running. Do not use the mouse or keyboard, cover the pattern window, lock the desktop, or
change display settings until it finishes.

Results are written under `benchmarks/results/<timestamp>/`:

- `summary.json` contains environment details and median/p95 application summaries.
- `trials.csv` contains every warmup and measured iteration, including failures and pixel checks.
- `process.csv` contains cold readiness and the idle resource sample.
- `report.md` is a shareable Markdown report with highlights, comparison tables, percentage
  differences, reliability, methodology notes, and links to the raw artifacts.

Every new benchmark also writes a sanitized, commit-ready copy to `benchmarks/reports/<timestamp>.md`
and refreshes [the public report index](reports/README.md). Raw result folders remain ignored so
machine names and user-specific executable paths are not accidentally published.

To add an existing result to the public report directory, run:

```powershell
.\benchmarks\report.ps1 `
  -ResultsDirectory .\benchmarks\results\20260802-111818
```

When `-ResultsDirectory` is omitted, `report.ps1` uses the newest folder under
`benchmarks/results`. Pass `-OutputPath comparison.md` to choose a different filename inside that
result folder. `-SkipPublicCopy` keeps the report local. Full benchmark runs publish a commit-ready
copy by default; `-SkipPublicReport` creates a disposable smoke run.

## Useful commands

Validate paths, hotkey discovery, C# compilation, and pattern rendering without driving either app:

```powershell
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass `
  -File .\benchmarks\compare.ps1 -ValidateOnly -SkipBuild
```

Run a quick two-iteration smoke benchmark:

```powershell
powershell.exe -NoProfile -STA -ExecutionPolicy Bypass `
  -File .\benchmarks\compare.ps1 `
  -RestartRunningApps -SkipBuild -WarmupIterations 1 -Iterations 2
```

Benchmark one application:

```powershell
.\benchmarks\compare.ps1 -Applications Rustshot -RestartRunningApps
.\benchmarks\compare.ps1 -Applications Lightshot -RestartRunningApps -SkipBuild
```

Override discovery for a portable or customized installation:

```powershell
.\benchmarks\compare.ps1 `
  -RustshotPath .\target\release\rustshot.exe `
  -LightshotPath 'C:\Tools\Lightshot\Lightshot.exe' `
  -RustshotHotkey 'Alt+BracketRight' `
  -LightshotHotkey 'Shift+Backspace' `
  -RestartRunningApps
```

An explicit `-RustshotPath` is treated as an existing executable and is not rebuilt; build it first
or omit the path to use the benchmark's isolated release build.

Pass `-OutputDirectory <path>` to choose the result location and `-TargetOrder RustshotFirst` or
`-TargetOrder LightshotFirst` to make run order deterministic. Run `Get-Help
.\benchmarks\compare.ps1 -Detailed` or inspect the parameter block for timing controls.

## What the metrics mean

- **Cold readiness**: process start until an injected region hotkey produces a capture overlay. The
  driver probes the hotkey during startup, so treat this as user-visible readiness rather than pure
  process initialization time.
- **Activation**: hotkey injection until the application's large overlay window is visible. This is
  the cleanest comparable capture-latency number.
- **Copy**: copy action until a new clipboard bitmap is readable. RustShot receives its documented
  `C` command. Lightshot 5.5 uses its visible Copy toolbar button because its `Ctrl+C` handler does
  not accept synthetic input reliably.
- **Workflow**: hotkey through validated clipboard output. It includes identical fixed settling and
  mouse-drag timing, so compare applications within one run rather than treating it as human speed.
- **Success rate**: iterations whose clipboard bitmap was produced, within two pixels of 480x320,
  and within a mean RGB error of 4 against the deterministic source pattern.
- **Idle resources**: private bytes, working set, normalized CPU percentage, handles, and GDI/USER
  objects after the configured settling interval.

Warmups remain in `trials.csv` with `warmup=True`, but summaries exclude them. Percentile results use
the nearest-rank definition.

## Hotkeys and safety

RustShot's region hotkey is read from its normal `config.toml`; the built-in default is used when no
saved config exists. Lightshot's enabled region hotkey is read from its per-user Skillbrains registry
settings. Explicit command-line hotkeys take precedence.

The script refuses to start when a selected application is already running unless
`-RestartRunningApps` is supplied. Only processes matching the selected executable names are stopped,
and executables that were running beforehand are relaunched in a `finally` block. Partial CSV/JSON
files are still useful when an individual iteration fails; the `error` column explains the failure.

For credible comparisons, keep the display topology, DPI scaling, power mode, foreground workload,
and benchmark parameters fixed. Run several complete benchmark sessions and compare their medians,
not one isolated trial.

## Headless micro-benchmarks

`examples/perf_bench.rs` times RustShot's own hot paths without a desktop session: overlay
dimming and redraw frames, region crop, annotation flattening, and PNG/JPEG encoding, at 1080p,
1440p, and 4K, on synthetic screenshot-like content. It needs no Lightshot install.

```powershell
cargo run --release --example perf_bench              # all resolutions
cargo run --release --example perf_bench -- 4K --markdown
```

`examples/png_bench.rs` compares the PNG writers on a directory of raw RGB files, such as
real screenshots and photos, because synthetic gradients say little about compression
(`cargo run --release --example png_bench -- <dir> [width height] [filter]`).

`examples/mem_stages.rs` starts a built `rustshot.exe`, opens the region overlay with the hotkey
message, drags a selection, closes it, repeats, and prints private bytes, working set and peak
working set after every stage (`cargo run --release --example mem_stages -- target\release\rustshot.exe 3`).
It needs an interactive desktop; the `Performance` job runs it and adds the table to its summary.

The informational `Performance` workflow (`.github/workflows/perf.yml`) builds the release
executable on `windows-latest` and writes its size plus a `--quick` benchmark run to the job
summary for every pull request and push to `main`. Shared runners are noisy, so treat those
numbers as trends; the job never fails a pull request.
