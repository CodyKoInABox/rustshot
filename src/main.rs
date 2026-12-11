#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(target_os = "windows")]
mod app;
#[cfg(target_os = "windows")]
mod diagnostics;
#[cfg(target_os = "windows")]
mod overlay;
#[cfg(target_os = "windows")]
mod settings;
#[cfg(target_os = "windows")]
mod single_instance;

#[cfg(target_os = "windows")]
use rustshot::i18n::{text as tr, Msg};

#[cfg(target_os = "windows")]
fn main() {
    diagnostics::initialize();
    // Until the settings are read, dialogs follow the Windows display language.
    rustshot::i18n::set_language(rustshot::i18n::system_language());
    install_panic_dialog();
    let launched_by_autostart = rustshot::platform::windows::autostart::launched_by_autostart();
    let _single_instance = match single_instance::SingleInstance::acquire() {
        Ok(Some(instance)) => instance,
        // A startup launch while RustShot already runs just exits quietly.
        Ok(None) if launched_by_autostart => return,
        Ok(None) => {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Info)
                .set_title(tr(Msg::AlreadyRunningTitle))
                .set_description(tr(Msg::AlreadyRunningText))
                .show();
            return;
        }
        Err(error) => {
            diagnostics::record_error("Single-instance check failed", &error.to_string());
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title(tr(Msg::CouldNotStart))
                .set_description(error.to_string())
                .show();
            std::process::exit(1);
        }
    };
    // Keeps a portable startup entry pointing at this executable if it moved.
    // One registry read when startup is off; never clears a Task Manager disable.
    if let Err(error) = rustshot::platform::windows::autostart::sync_current_executable() {
        diagnostics::record_error(
            "Could not update the launch-at-startup entry",
            &error.to_string(),
        );
    }
    let result = app::run();
    // Turns delay-rendered clipboard formats into real data before exiting.
    rustshot::platform::windows::clipboard::shutdown();
    if let Err(error) = result {
        diagnostics::record_error("RustShot could not start", &error.to_string());
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(tr(Msg::CouldNotStart))
            .set_description(error.to_string())
            .show();
        std::process::exit(1);
    }
}

#[cfg(target_os = "windows")]
fn install_panic_dialog() {
    std::panic::set_hook(Box::new(|panic| {
        diagnostics::record_error("Unexpected panic", &panic.to_string());
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(tr(Msg::UnexpectedError))
            .set_description(panic.to_string())
            .show();
    }));
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("RustShot currently supports Windows only.");
}
