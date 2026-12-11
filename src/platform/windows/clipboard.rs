//! Windows clipboard export.
//!
//! A hidden message-only window on its own thread owns the clipboard, so the
//! clipboard does not depend on the editor window's lifetime. One clipboard
//! session publishes, in order:
//!
//! 1. `CF_DIB`: a bottom-up, 32-bit `BI_RGB` bitmap with opaque alpha (see
//!    [`crate::dib`]). Every Windows app that accepts images reads it, and
//!    Windows synthesizes `CF_DIBV5` and `CF_BITMAP` from it.
//! 2. The registered `"PNG"` format: browsers, chat apps, Office, GIMP,
//!    Photoshop, and Paint.NET prefer it. It is encoded on a scoped worker
//!    thread while the DIB is built and handed to Windows.
//! 3. Only when [`CopyOptions::include_file`] is set: `CF_HDROP` (delay-rendered,
//!    so the PNG is written to a RustShot temp folder only if an app asks for
//!    a file) plus `"Preferred DropEffect"` = copy.
//!
//! Both image formats are real data rather than delay-rendered, so they stay
//! pasteable even if RustShot is killed. Delayed rendering of the PNG was
//! measured and did not shorten the copy, because the PNG already encodes in
//! parallel with the DIB. `WM_RENDERALLFORMATS` (sent when [`shutdown`]
//! destroys the owner window) writes the file list before the app exits, and
//! `WM_DESTROYCLIPBOARD` frees the cached PNG when another app takes over.

#![allow(unsafe_code)]

use std::{
    cell::RefCell,
    iter,
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    slice,
    sync::{mpsc, OnceLock},
    thread,
    time::{Duration, SystemTime},
};

use anyhow::{anyhow, Context, Result};
use windows::{
    core::{w, Error as WindowsError, PCWSTR},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardOwner, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Ole::{CF_DIB, CF_HDROP},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            PostQuitMessage, RegisterClassExW, SendMessageW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE,
            WINDOW_STYLE, WM_APP, WM_DESTROY, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS,
            WM_RENDERFORMAT, WNDCLASSEXW,
        },
    },
};

use crate::{
    dib,
    encode::{encode_clipboard_png, png_threads, save_atomic},
    frame::Frame,
    platform::windows::clock::LocalTime,
};

/// Clipboard managers, remote-desktop sync and other apps can hold the clipboard open for a few
/// hundred milliseconds after every change. Retrying for about a second costs nothing when the
/// clipboard is free and avoids a "clipboard is busy" failure when it is not.
const OPEN_ATTEMPTS: usize = 50;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(20);
const WM_APP_COPY: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;
const DROPEFFECT_COPY: u32 = 1;
/// Size of `DROPFILES`: pFiles, pt.x, pt.y, fNC, fWide.
const DROPFILES_SIZE: usize = 20;
/// Temp-file captures kept for file pastes; older ones are deleted.
const TEMP_FILES_KEPT: usize = 4;
const TEMP_FILE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What a copy publishes besides the bitmap and PNG.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CopyOptions {
    /// Also offer the screenshot as a PNG file (`CF_HDROP`) for Explorer and
    /// apps that attach files.
    pub include_file: bool,
}

/// The registered clipboard format named "PNG", or `None` if registration failed.
#[must_use]
pub fn png_clipboard_format() -> Option<u32> {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    // SAFETY: the argument is a static, null-terminated UTF-16 string.
    let format = *FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("PNG")) });
    (format != 0).then_some(format)
}

/// The registered "Preferred DropEffect" format Explorer reads for file pastes.
#[must_use]
pub fn drop_effect_clipboard_format() -> Option<u32> {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    // SAFETY: the argument is a static, null-terminated UTF-16 string.
    let format =
        *FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) });
    (format != 0).then_some(format)
}

/// Folder holding PNG files published for `CF_HDROP` pastes.
#[must_use]
pub fn temp_capture_directory() -> PathBuf {
    std::env::temp_dir().join("Rustshot").join("clipboard")
}

/// Copies a frame to the Windows clipboard.
pub fn copy_to_clipboard(frame: &Frame, options: CopyOptions) -> Result<()> {
    let owner = owner_window()?;
    let mut request = CopyRequest {
        frame: Some(frame),
        options,
        result: None,
    };
    // SAFETY: SendMessageW blocks until the owner thread has handled the
    // message, so the request pointer stays valid for the whole call.
    unsafe {
        SendMessageW(
            owner,
            WM_APP_COPY,
            None,
            Some(LPARAM(std::ptr::from_mut(&mut request) as isize)),
        );
    }
    request
        .result
        .unwrap_or_else(|| Err(anyhow!("the clipboard thread is not running")))
}

/// Destroys the clipboard owner window so Windows asks it to render every
/// delayed format first. Call once before the process exits.
pub fn shutdown() {
    if let Some(Ok(owner)) = OWNER.get() {
        // SAFETY: the owner handles WM_APP_SHUTDOWN by destroying itself; a
        // stale handle makes SendMessageW fail harmlessly.
        unsafe {
            SendMessageW(HWND(*owner as *mut _), WM_APP_SHUTDOWN, None, None);
        }
    }
}

struct CopyRequest<'frame> {
    frame: Option<&'frame Frame>,
    options: CopyOptions,
    result: Option<Result<()>>,
}

/// Data behind the delay-rendered file list of the current clipboard contents.
struct Pending {
    png: Vec<u8>,
    file: Option<PathBuf>,
    stem: String,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

static OWNER: OnceLock<Result<isize, String>> = OnceLock::new();

fn owner_window() -> Result<HWND> {
    let owner = OWNER.get_or_init(|| {
        let (ready, started) = mpsc::channel();
        thread::Builder::new()
            .name("rustshot-clipboard".to_owned())
            .spawn(move || run_owner_thread(&ready))
            .map_err(|error| format!("could not start the clipboard thread: {error}"))?;
        started
            .recv()
            .map_err(|_| "the clipboard thread exited during startup".to_owned())?
    });
    match owner {
        Ok(handle) => Ok(HWND(*handle as *mut _)),
        Err(error) => Err(anyhow!("{error}")),
    }
}

fn run_owner_thread(ready: &mpsc::Sender<Result<isize, String>>) {
    let window = create_owner_window();
    let started = window.is_ok();
    let _ = ready.send(
        window
            .map(|hwnd| hwnd.0 as isize)
            .map_err(|error| format!("could not create the clipboard window: {error:#}")),
    );
    if !started {
        return;
    }
    prune_temp_files(
        &temp_capture_directory(),
        TEMP_FILES_KEPT,
        TEMP_FILE_MAX_AGE,
        SystemTime::now(),
    );

    let mut message = MSG::default();
    // SAFETY: standard message loop for windows created on this thread.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        // SAFETY: `message` was filled by GetMessageW.
        unsafe { DispatchMessageW(&message) };
    }
}

fn create_owner_window() -> Result<HWND> {
    let class_name = w!("RustshotClipboardOwner");
    // SAFETY: a null module name returns this executable's handle.
    let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null()) }?.0);
    let class = WNDCLASSEXW {
        cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).expect("WNDCLASSEXW size fits u32"),
        lpfnWndProc: Some(owner_window_proc),
        hInstance: instance,
        lpszClassName: class_name,
        ..Default::default()
    };
    // SAFETY: `class` is fully initialized and its strings are static. The
    // class is registered once because the owner window is created once.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(WindowsError::from_thread()).context("RegisterClassExW failed");
    }
    // SAFETY: a message-only window (HWND_MESSAGE parent) of the class above.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("RustShot clipboard"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    }
    .context("CreateWindowExW failed")?;
    Ok(hwnd)
}

unsafe extern "system" fn owner_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_APP_COPY => {
            // SAFETY: `copy_to_clipboard` passes a live, exclusive request and
            // waits in SendMessageW until this returns.
            let request = unsafe { &mut *(lparam.0 as *mut CopyRequest<'_>) };
            if let Some(frame) = request.frame.take() {
                request.result = Some(publish(hwnd, frame, request.options));
            }
            LRESULT(0)
        }
        WM_RENDERFORMAT => {
            let format = wparam.0 as u32;
            if let Some(mut memory) = render(format) {
                // SAFETY: Windows asked this owner to render `format` and has
                // the clipboard open for it; on success Windows owns the memory.
                if unsafe { SetClipboardData(format, Some(HANDLE(memory.handle().0))) }.is_ok() {
                    memory.release();
                }
            }
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            render_all_formats(hwnd);
            LRESULT(0)
        }
        WM_DESTROYCLIPBOARD => {
            PENDING.with_borrow_mut(Option::take);
            LRESULT(0)
        }
        WM_APP_SHUTDOWN => {
            // SAFETY: destroying this thread's own window; Windows sends
            // WM_RENDERALLFORMATS first if delayed formats are outstanding.
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for every other message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn publish(owner: HWND, frame: &Frame, options: CopyOptions) -> Result<()> {
    let png_format = png_clipboard_format();
    thread::scope(|scope| {
        let png_worker = png_format.map(|format| {
            (
                format,
                scope.spawn(|| encode_clipboard_png(frame, png_threads())),
            )
        });
        let mut dib = create_dib(frame)?;
        let drop_effect = if options.include_file {
            drop_effect_clipboard_format().zip(
                global_memory_from(4, |output| {
                    output.copy_from_slice(&DROPEFFECT_COPY.to_le_bytes());
                    Ok(())
                })
                .ok(),
            )
        } else {
            None
        };

        let _clipboard = ClipboardGuard::open(owner)?;
        // SAFETY: the guard proves that this thread currently has the clipboard
        // open. If RustShot already owned it, this sends WM_DESTROYCLIPBOARD,
        // which frees the previous pending data.
        unsafe { EmptyClipboard() }.context("failed to empty the Windows clipboard")?;

        // SAFETY: the handle is movable global memory holding a packed CF_DIB.
        // On success Windows owns it, and `release` prevents a second free.
        unsafe { SetClipboardData(u32::from(CF_DIB.0), Some(HANDLE(dib.handle().0))) }
            .context("failed to place the screenshot on the Windows clipboard")?;
        dib.release();

        // The PNG finishes encoding while Windows copies the DIB. It is an
        // extra: if it cannot be produced, the DIB alone still pastes.
        let png = png_worker.and_then(|(format, worker)| {
            let bytes = worker.join().ok()?;
            Some((format, bytes))
        });
        let Some((format, png)) = png else {
            return Ok(());
        };
        if let Ok(mut memory) = global_memory_from(png.len(), |output| {
            output.copy_from_slice(&png);
            Ok(())
        }) {
            // SAFETY: as above, for movable global memory holding a PNG stream.
            if unsafe { SetClipboardData(format, Some(HANDLE(memory.handle().0))) }.is_ok() {
                memory.release();
            }
        }

        if options.include_file {
            // SAFETY: a null handle requests delayed rendering; its NULL return
            // value is not an error indicator in that case.
            let _ = unsafe { SetClipboardData(u32::from(CF_HDROP.0), None) };
            if let Some((format, mut memory)) = drop_effect {
                // SAFETY: movable global memory holding one DWORD.
                if unsafe { SetClipboardData(format, Some(HANDLE(memory.handle().0))) }.is_ok() {
                    memory.release();
                }
            }
            PENDING.with_borrow_mut(|pending| {
                *pending = Some(Pending {
                    png,
                    file: None,
                    stem: LocalTime::now().file_name_millis(),
                });
            });
        }
        Ok(())
    })
}

impl Pending {
    fn file(&mut self) -> Option<PathBuf> {
        if self.file.is_none() {
            let directory = temp_capture_directory();
            let path = (0..100).find_map(|suffix| {
                let name = if suffix == 0 {
                    format!("Rustshot_{}.png", self.stem)
                } else {
                    format!("Rustshot_{}_{suffix}.png", self.stem)
                };
                let path = directory.join(name);
                save_atomic(&path, &self.png).ok().map(|()| path)
            })?;
            prune_temp_files(
                &directory,
                TEMP_FILES_KEPT,
                TEMP_FILE_MAX_AGE,
                SystemTime::now(),
            );
            self.file = Some(path);
        }
        self.file.clone()
    }
}

/// Produces the data for one delayed format, if RustShot still has it.
fn render(format: u32) -> Option<OwnedGlobalMemory> {
    if format != u32::from(CF_HDROP.0) {
        return None;
    }
    PENDING.with_borrow_mut(|pending| {
        let payload = drop_files_payload(&pending.as_mut()?.file()?);
        global_memory_from(payload.len(), |output| {
            output.copy_from_slice(&payload);
            Ok(())
        })
        .ok()
    })
}

fn render_all_formats(owner: HWND) {
    if PENDING.with_borrow(Option::is_none) {
        return;
    }
    let Ok(_clipboard) = ClipboardGuard::open(owner) else {
        return;
    };
    // Another app may have taken the clipboard since the last copy.
    // SAFETY: a simple query while this thread holds the clipboard open.
    if unsafe { GetClipboardOwner() }.ok() != Some(owner) {
        return;
    }
    let format = u32::from(CF_HDROP.0);
    if let Some(mut memory) = render(format) {
        // SAFETY: this thread has the clipboard open and owns it.
        if unsafe { SetClipboardData(format, Some(HANDLE(memory.handle().0))) }.is_ok() {
            memory.release();
        }
    }
}

/// Builds a `DROPFILES` structure followed by one wide, double-null-terminated path.
fn drop_files_payload(path: &Path) -> Vec<u8> {
    let mut payload = Vec::with_capacity(DROPFILES_SIZE + 2 * (path.as_os_str().len() + 2));
    payload.extend_from_slice(&(DROPFILES_SIZE as u32).to_le_bytes()); // pFiles
    payload.extend_from_slice(&0_i32.to_le_bytes()); // pt.x
    payload.extend_from_slice(&0_i32.to_le_bytes()); // pt.y
    payload.extend_from_slice(&0_u32.to_le_bytes()); // fNC
    payload.extend_from_slice(&1_u32.to_le_bytes()); // fWide
    for unit in path.as_os_str().encode_wide().chain(iter::repeat_n(0, 2)) {
        payload.extend_from_slice(&unit.to_le_bytes());
    }
    payload
}

/// Deletes RustShot temp captures beyond the newest `keep` or older than `max_age`.
fn prune_temp_files(directory: &Path, keep: usize, max_age: Duration, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("Rustshot_") && name.ends_with(".png")
        })
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.0));
    for (index, (modified, path)) in files.into_iter().enumerate() {
        let too_old = now.duration_since(modified).is_ok_and(|age| age > max_age);
        if index >= keep || too_old {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Threads for the DIB conversion. The PNG workers run at the same time, so this stays modest.
const DIB_THREADS: usize = 4;

fn create_dib(frame: &Frame) -> Result<OwnedGlobalMemory> {
    let length = dib::packed_len(frame)?;
    global_memory_from(length, |output| {
        Ok(dib::write_packed_with_threads(frame, output, DIB_THREADS)?)
    })
}

/// Allocates movable global memory of `length` bytes and lets `fill` write it.
fn global_memory_from(
    length: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<OwnedGlobalMemory> {
    if length == 0 {
        return Err(anyhow!("clipboard payload is empty"));
    }
    // SAFETY: the returned handle is managed by `OwnedGlobalMemory` until
    // Windows takes ownership.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, length) }
        .context("failed to allocate clipboard memory")?;
    let memory = OwnedGlobalMemory::new(memory);

    // SAFETY: the handle is valid movable global memory allocated above.
    let base = unsafe { GlobalLock(memory.handle()) }.cast::<u8>();
    if base.is_null() {
        return Err(WindowsError::from_thread()).context("failed to lock clipboard memory");
    }
    // SAFETY: `base` addresses at least `length` writable bytes while locked,
    // and nothing else aliases the fresh allocation.
    let result = fill(unsafe { slice::from_raw_parts_mut(base, length) });
    // GlobalUnlock reports zero both for a successful final unlock and for an
    // error, so the windows-rs Result is intentionally ignored here.
    // SAFETY: this balances the successful `GlobalLock` above.
    let _ = unsafe { GlobalUnlock(memory.handle()) };
    result.map(|()| memory)
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: HWND) -> Result<Self> {
        let mut last_error = None;
        for attempt in 0..OPEN_ATTEMPTS {
            // SAFETY: `owner` is the live clipboard owner window.
            match unsafe { OpenClipboard(Some(owner)) } {
                Ok(()) => return Ok(Self),
                Err(error) => last_error = Some(error),
            }
            if attempt + 1 < OPEN_ATTEMPTS {
                thread::sleep(OPEN_RETRY_DELAY);
            }
        }

        let error = last_error.unwrap_or_else(WindowsError::from_thread);
        Err(error).context("the Windows clipboard is busy")
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is created only after OpenClipboard succeeds and is
        // neither cloneable nor movable across threads.
        let _ = unsafe { CloseClipboard() };
    }
}

struct OwnedGlobalMemory {
    handle: Option<HGLOBAL>,
}

impl OwnedGlobalMemory {
    const fn new(handle: HGLOBAL) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn handle(&self) -> HGLOBAL {
        self.handle
            .expect("global memory handle must exist while owned")
    }

    fn release(&mut self) {
        self.handle = None;
    }
}

impl Drop for OwnedGlobalMemory {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: this object has unique ownership unless `release` was called.
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_the_png_and_drop_effect_formats() {
        let format = png_clipboard_format().expect("PNG format should register");
        // Registered formats live in 0xC000..=0xFFFF.
        assert!(format >= 0xC000);
        assert_eq!(png_clipboard_format(), Some(format));
        assert!(drop_effect_clipboard_format().is_some_and(|format| format >= 0xC000));
    }

    #[test]
    fn drop_files_payload_is_a_wide_double_null_terminated_list() {
        let payload = drop_files_payload(Path::new(r"C:\Temp\Ação.png"));
        let field =
            |offset: usize| u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap());
        assert_eq!(field(0), 20, "pFiles");
        assert_eq!((field(4), field(8), field(12)), (0, 0, 0), "pt and fNC");
        assert_eq!(field(16), 1, "fWide");
        let wide: Vec<u16> = payload[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|unit| u16::from_le_bytes(*unit))
            .collect();
        let expected: Vec<u16> = r"C:\Temp\Ação.png".encode_utf16().chain([0, 0]).collect();
        assert_eq!(wide, expected);
    }

    #[test]
    fn prunes_old_and_excess_temp_captures_only() {
        let directory = std::env::temp_dir().join(format!("rustshot-prune-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        for index in 0..6 {
            std::fs::write(directory.join(format!("Rustshot_{index}.png")), b"x").unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(directory.join("keep-me.txt"), b"x").unwrap();

        prune_temp_files(&directory, 4, TEMP_FILE_MAX_AGE, SystemTime::now());
        let mut left: Vec<String> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "Rustshot_2.png",
                "Rustshot_3.png",
                "Rustshot_4.png",
                "Rustshot_5.png",
                "keep-me.txt"
            ]
        );

        let later = SystemTime::now() + TEMP_FILE_MAX_AGE + Duration::from_secs(60);
        prune_temp_files(&directory, 4, TEMP_FILE_MAX_AGE, later);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
