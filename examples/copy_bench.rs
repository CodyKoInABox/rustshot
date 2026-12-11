//! Times the real clipboard export (`copy_to_clipboard`) on a synthetic screenshot.
//!
//! Usage: copy_bench [width height]   (Windows only; needs an interactive window station)

#[cfg(windows)]
fn main() {
    use std::time::Instant;

    use rustshot::{
        frame::{Frame, PhysicalPoint},
        platform::windows::clipboard::{copy_to_clipboard, CopyOptions},
    };

    let mut args = std::env::args().skip(1);
    let width: u32 = args.next().map_or(3840, |v| v.parse().unwrap());
    let height: u32 = args.next().map_or(2160, |v| v.parse().unwrap());
    let mut state = 0x9e37_79b9_u32;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let panel = (x / 320 + y / 180) % 4;
            let base = [240_u8, 225, 60, 30][panel as usize];
            let mut pixel = [base, base, base.wrapping_add((y / 8) as u8), 255];
            if (y / 14) % 3 == 0 && (x / 7) % 9 != 0 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                if state.is_multiple_of(5) {
                    pixel = [20, 20, 20, 255];
                }
            }
            rgba.extend_from_slice(&pixel);
        }
    }
    let frame = Frame::new(PhysicalPoint::new(0, 0), width, height, rgba).unwrap();
    for include_file in [false, true] {
        let options = CopyOptions { include_file };
        let mut times = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            copy_to_clipboard(&frame, options).expect("clipboard copy failed");
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{width}x{height} include_file={include_file}: median {:.1} ms (min {:.1}, max {:.1})",
            times[3], times[0], times[6]
        );
    }
    rustshot::platform::windows::clipboard::shutdown();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("copy_bench needs Windows");
}
