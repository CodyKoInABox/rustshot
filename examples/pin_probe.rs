//! Opens synthetic pins and sits idle, for measuring what a pin costs and for screenshots.
//!
//! `pin_probe <pins> <width>x<height> <seconds>`: creates the pins staggered from the
//! top-left, prints `ready`, then waits in the message loop (no timers) and exits after
//! the given seconds. Sample the process from outside while it waits.

#![allow(unsafe_code)]

#[cfg(windows)]
fn main() {
    use std::rc::Rc;

    use rustshot::{
        frame::{Frame, PhysicalPoint},
        platform::windows::pin::{pin_frame, PinHost},
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, KillTimer, SetTimer, TranslateMessage, MSG, WM_TIMER,
    };

    let mut arguments = std::env::args().skip(1);
    let count: i32 = arguments.next().and_then(|v| v.parse().ok()).unwrap_or(1);
    let size = arguments.next().unwrap_or_else(|| "1920x1080".to_owned());
    let seconds: u32 = arguments.next().and_then(|v| v.parse().ok()).unwrap_or(30);
    let (width, height) = size
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
        .unwrap_or((1920, 1080));

    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let stripe = u8::try_from(((x / 40 + y / 40) % 2) * 60).unwrap_or(0);
            rgba.extend_from_slice(&[
                u8::try_from(x * 255 / width).unwrap_or(255),
                u8::try_from(y * 255 / height).unwrap_or(255),
                stripe.saturating_add(90),
                255,
            ]);
        }
    }
    let host = Rc::new(PinHost {
        on_action: Box::new(|action, _| eprintln!("pin action: {action:?}")),
        prepare_menu: Box::new(|| eprintln!("menu opens")),
    });
    for index in 0..count {
        let frame = Frame::new(
            PhysicalPoint::new(40 + index * 48, 40 + index * 48),
            width,
            height,
            rgba.clone(),
        )
        .expect("frame");
        pin_frame(&frame, Rc::clone(&host)).expect("pin");
    }
    drop(rgba);
    // One timer, set once, only to end the run.
    // SAFETY: standard thread timer and message loop.
    unsafe {
        let timer = SetTimer(None, 0, seconds * 1000, None);
        println!("ready");
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_TIMER && message.hwnd.is_invalid() {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = KillTimer(None, timer);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("pin_probe only runs on Windows");
}
