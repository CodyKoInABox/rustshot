//! Drives a built RustShot through several region captures and logs its memory after each stage.
//!
//! Usage: mem_stages <path-to-rustshot.exe> [captures]   (Windows only, needs an interactive desktop)
//!
//! Stages, per capture: overlay open (selecting), editor open (after a drag), after close. The
//! overlay is opened by posting the region hotkey to RustShot's hotkey window, the drag is
//! posted as mouse messages and the close is a WM_CLOSE, so no real input is injected. The
//! numbers are the process's private bytes (the same counter as Task Manager's "commit"),
//! working set and peak working set, as Markdown. If the overlay never opens (for example on a
//! session without a desktop) the table says so and the exit code is still 0.

#![allow(unsafe_code)]

#[cfg(windows)]
mod probe {
    use std::{
        os::windows::io::AsRawHandle,
        process::{Child, Command},
        thread::sleep,
        time::{Duration, Instant},
    };

    use global_hotkey::hotkey::{Code, HotKey, Modifiers};
    use windows::{
        core::{w, BOOL},
        Win32::{
            Foundation::{HANDLE, HWND, LPARAM, RECT, WPARAM},
            System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            UI::WindowsAndMessaging::{
                EnumWindows, FindWindowW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
                PostMessageW, WM_CLOSE, WM_HOTKEY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
            },
        },
    };

    const MK_LBUTTON: usize = 1;

    struct Sample {
        stage: String,
        private_mib: f64,
        working_set_mib: f64,
        peak_working_set_mib: f64,
    }

    fn sample(child: &Child, stage: &str) -> Sample {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: the handle belongs to the child we spawned and stays valid while `child`
        // lives; `counters` is a correctly sized, writable PROCESS_MEMORY_COUNTERS_EX.
        let result = unsafe {
            GetProcessMemoryInfo(
                HANDLE(child.as_raw_handle()),
                (&raw mut counters).cast(),
                counters.cb,
            )
        };
        result.expect("GetProcessMemoryInfo failed");
        let mib = |bytes: usize| bytes as f64 / 1_048_576.0;
        Sample {
            stage: stage.to_owned(),
            private_mib: mib(counters.PrivateUsage),
            working_set_mib: mib(counters.WorkingSetSize),
            peak_working_set_mib: mib(counters.PeakWorkingSetSize),
        }
    }

    struct Search {
        pid: u32,
        found: Option<(HWND, RECT)>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the `&mut Search` passed to EnumWindows below.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0;
        // SAFETY: plain query on a window handle handed out by EnumWindows.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        let mut rect = RECT::default();
        // SAFETY: as above; `rect` is writable.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if pid == search.pid && visible && unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_ok() {
            // Overlays cover a whole monitor; the tray's helper windows are tiny or hidden.
            if rect.right - rect.left >= 640 && rect.bottom - rect.top >= 480 {
                search.found = Some((hwnd, rect));
                return false.into();
            }
        }
        true.into()
    }

    fn overlay_window(pid: u32) -> Option<(HWND, RECT)> {
        let mut search = Search { pid, found: None };
        // SAFETY: the callback only dereferences the pointer we pass, during this call.
        let _ = unsafe { EnumWindows(Some(visit), LPARAM((&raw mut search) as isize)) };
        search.found
    }

    fn wait_for(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if condition() {
                return true;
            }
            sleep(Duration::from_millis(100));
        }
        false
    }

    fn pack(x: i32, y: i32) -> LPARAM {
        LPARAM((((y as u32 & 0xffff) << 16) | (x as u32 & 0xffff)) as isize)
    }

    fn post(hwnd: HWND, message: u32, wparam: usize, lparam: LPARAM) {
        // SAFETY: posting a message to a window owned by the child process.
        let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(wparam), lparam) };
    }

    fn open_overlay(child: &Child) -> Option<(HWND, RECT)> {
        let id = HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::F10).id();
        // SAFETY: FindWindowW with a constant class name.
        let hotkey_window = unsafe { FindWindowW(w!("global_hotkey_app"), None) }.ok()?;
        post(hotkey_window, WM_HOTKEY, id as usize, LPARAM(0));
        let pid = child.id();
        let mut found = None;
        wait_for(Duration::from_secs(12), || {
            found = overlay_window(pid);
            found.is_some()
        });
        found
    }

    fn drag_selection(overlay: HWND, rect: RECT) {
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let (x0, y0) = (width / 5, height / 5);
        let (x1, y1) = (width * 3 / 5, height * 3 / 5);
        post(overlay, WM_MOUSEMOVE, 0, pack(x0, y0));
        post(overlay, WM_LBUTTONDOWN, MK_LBUTTON, pack(x0, y0));
        for step in 1..=8 {
            let x = x0 + (x1 - x0) * step / 8;
            let y = y0 + (y1 - y0) * step / 8;
            post(overlay, WM_MOUSEMOVE, MK_LBUTTON, pack(x, y));
            sleep(Duration::from_millis(30));
        }
        post(overlay, WM_LBUTTONUP, 0, pack(x1, y1));
    }

    pub fn run(exe: &str, captures: u32) {
        let mut child = Command::new(exe).spawn().expect("could not start RustShot");
        sleep(Duration::from_secs(6));
        let mut samples = vec![sample(&child, "idle")];
        let mut note = String::new();

        'captures: for index in 1..=captures {
            let Some((overlay, rect)) = open_overlay(&child) else {
                note = format!("The overlay did not open for capture {index}, so later stages were skipped (no interactive desktop?).");
                break 'captures;
            };
            sleep(Duration::from_millis(1500));
            samples.push(sample(&child, &format!("capture {index}: overlay open")));
            drag_selection(overlay, rect);
            sleep(Duration::from_millis(1500));
            samples.push(sample(&child, &format!("capture {index}: editor open")));
            post(overlay, WM_CLOSE, 0, LPARAM(0));
            let pid = child.id();
            wait_for(Duration::from_secs(5), || overlay_window(pid).is_none());
            sleep(Duration::from_secs(2));
            samples.push(sample(&child, &format!("capture {index}: after close")));
        }
        if let Ok(Some(status)) = child.try_wait() {
            note.push_str(&format!(" RustShot exited early with {status}."));
        }
        let _ = child.kill();

        println!("| Stage | Private bytes (MiB) | Working set (MiB) | Peak working set (MiB) |");
        println!("|---|---:|---:|---:|");
        for s in &samples {
            println!(
                "| {} | {:.1} | {:.1} | {:.1} |",
                s.stage, s.private_mib, s.working_set_mib, s.peak_working_set_mib
            );
        }
        if !note.is_empty() {
            println!();
            println!("{}", note.trim());
        }
    }
}

#[cfg(windows)]
fn main() {
    let mut args = std::env::args().skip(1);
    let exe = args
        .next()
        .expect("usage: mem_stages <rustshot.exe> [captures]");
    let captures = args
        .next()
        .map_or(3, |v| v.parse().expect("captures must be a number"));
    probe::run(&exe, captures);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("mem_stages needs Windows");
}
