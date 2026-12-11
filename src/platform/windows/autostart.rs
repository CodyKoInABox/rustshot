//! "Launch at Windows startup" through the per-user `Run` registry key.
//!
//! The registry is the single source of truth: the option is not stored in
//! `config.toml`. Enabling writes `"<exe path>" --autostart` to
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, which needs no
//! administrator rights and works for a portable executable.
//!
//! Windows (Task Manager's Startup apps tab and Settings > Apps > Startup) turns
//! a `Run` entry off by writing a `StartupApproved\Run` value whose first byte
//! is odd, leaving the `Run` value itself in place. RustShot treats such an
//! entry as disabled, shows it as off, and never clears that flag on its own.
//! Only an explicit user action inside RustShot enables it again.

#![allow(unsafe_code)]

use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    path::Path,
};

use anyhow::{bail, Context as _, Result};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
        },
        System::Registry::{
            RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_BINARY,
            REG_ROUTINE_FLAGS, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
        },
    },
};

/// Command-line argument added to the startup command.
pub const AUTOSTART_ARGUMENT: &str = "--autostart";

/// Registry value name used for RustShot's startup entry.
pub const VALUE_NAME: &str = "Rustshot";

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Minimal registry access used by the startup logic, so it can be tested
/// without touching the real registry.
pub trait StartupRegistry {
    /// Reads the `Run` command, if the entry exists.
    fn run_command(&self) -> Result<Option<OsString>>;
    /// Writes the `Run` command.
    fn set_run_command(&self, command: &OsStr) -> Result<()>;
    /// Removes the `Run` command. Removing a missing value succeeds.
    fn remove_run_command(&self) -> Result<()>;
    /// Reads the raw `StartupApproved\Run` value, if it exists.
    fn startup_approval(&self) -> Result<Option<Vec<u8>>>;
    /// Removes the `StartupApproved\Run` value. Removing a missing value succeeds.
    fn remove_startup_approval(&self) -> Result<()>;
}

/// Returns the command Windows runs at login for `executable`.
#[must_use]
pub fn startup_command(executable: &Path) -> OsString {
    let mut command = OsString::from("\"");
    command.push(executable.as_os_str());
    command.push("\" ");
    command.push(AUTOSTART_ARGUMENT);
    command
}

/// Extracts the executable path from a stored startup command.
#[must_use]
pub fn command_executable(command: &OsStr) -> OsString {
    let wide: Vec<u16> = command.encode_wide().collect();
    let quote = u16::from(b'"');
    if wide.first() == Some(&quote) {
        let end = wide[1..]
            .iter()
            .position(|unit| *unit == quote)
            .map_or(wide.len(), |index| index + 1);
        return OsString::from_wide(&wide[1..end]);
    }
    // Unquoted legacy value: cut off the autostart argument when present.
    let text = command.to_string_lossy();
    let trimmed = text.trim();
    let without_argument = trimmed
        .strip_suffix(AUTOSTART_ARGUMENT)
        .map_or(trimmed, str::trim_end);
    OsString::from(without_argument)
}

fn same_path(left: &OsStr, right: &OsStr) -> bool {
    // Windows paths are case-insensitive.
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

/// Whether Task Manager or Settings disabled the entry.
fn approval_disables(approval: Option<&[u8]>) -> bool {
    approval
        .and_then(|bytes| bytes.first())
        .is_some_and(|first| first & 1 == 1)
}

/// Whether RustShot will actually start with Windows.
pub fn is_enabled(registry: &impl StartupRegistry) -> Result<bool> {
    if registry.run_command()?.is_none() {
        return Ok(false);
    }
    Ok(!approval_disables(registry.startup_approval()?.as_deref()))
}

/// Applies an explicit user choice from RustShot's settings or tray menu.
pub fn set_enabled(
    registry: &impl StartupRegistry,
    enabled: bool,
    executable: &Path,
) -> Result<()> {
    if enabled {
        registry.set_run_command(&startup_command(executable))?;
        // The user explicitly asked for startup, so clear a previous
        // Task Manager / Settings disable.
        registry.remove_startup_approval()
    } else {
        registry.remove_run_command()?;
        registry.remove_startup_approval()
    }
}

/// Result of checking the stored startup path at launch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathSync {
    /// No startup entry exists.
    NotRegistered,
    /// The stored path already points at this executable.
    UpToDate,
    /// The executable moved, and the stored path was updated.
    Updated,
}

/// When a startup entry exists and the executable moved (portable installs),
/// rewrites the stored path. The `StartupApproved` flag is never changed, so a
/// disabled entry stays disabled.
pub fn sync_registered_path(
    registry: &impl StartupRegistry,
    executable: &Path,
) -> Result<PathSync> {
    let Some(command) = registry.run_command()? else {
        return Ok(PathSync::NotRegistered);
    };
    if same_path(&command_executable(&command), executable.as_os_str()) {
        return Ok(PathSync::UpToDate);
    }
    registry.set_run_command(&startup_command(executable))?;
    Ok(PathSync::Updated)
}

/// Returns whether this process was launched by the Windows startup entry.
#[must_use]
pub fn launched_by_autostart() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|argument| argument.eq_ignore_ascii_case(AUTOSTART_ARGUMENT))
}

/// Runs [`sync_registered_path`] for the current executable.
pub fn sync_current_executable() -> Result<PathSync> {
    let executable = std::env::current_exe().context("could not locate the Rustshot executable")?;
    sync_registered_path(&WindowsStartupRegistry::default(), &executable)
}

/// Applies a user choice for the current executable.
pub fn set_enabled_for_current_executable(enabled: bool) -> Result<()> {
    let executable = std::env::current_exe().context("could not locate the Rustshot executable")?;
    set_enabled(&WindowsStartupRegistry::default(), enabled, &executable)
}

/// Reads the effective startup state from the registry.
pub fn is_enabled_now() -> Result<bool> {
    is_enabled(&WindowsStartupRegistry::default())
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Real registry access under `HKEY_CURRENT_USER`.
pub struct WindowsStartupRegistry {
    value_name: String,
}

impl Default for WindowsStartupRegistry {
    fn default() -> Self {
        Self {
            value_name: VALUE_NAME.to_owned(),
        }
    }
}

impl WindowsStartupRegistry {
    /// Uses a custom value name, for tests.
    #[must_use]
    pub fn with_value_name(value_name: impl Into<String>) -> Self {
        Self {
            value_name: value_name.into(),
        }
    }

    /// Writes a raw `StartupApproved\Run` value, for tests that simulate
    /// Task Manager disabling the entry.
    pub fn set_startup_approval_for_tests(&self, data: &[u8]) -> Result<()> {
        write_value(STARTUP_APPROVED_KEY, &self.value_name, REG_BINARY.0, data)
    }
}

fn is_missing(status: WIN32_ERROR) -> bool {
    status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND
}

fn read_value(key: &str, name: &str, flags: REG_ROUTINE_FLAGS) -> Result<Option<Vec<u8>>> {
    let key = wide(key);
    let name = wide(name);
    let mut size = 0_u32;
    // SAFETY: key and name are NUL-terminated and live for the call; a null data
    // pointer asks only for the required size.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            flags,
            None,
            None,
            Some(&raw mut size),
        )
    };
    if is_missing(status) {
        return Ok(None);
    }
    if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
        bail!(
            "could not read the registry value (Windows error {})",
            status.0
        );
    }
    let mut data = vec![0_u8; size as usize];
    // SAFETY: `data` has `size` bytes, and `size` receives the byte count read.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            flags,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&raw mut size),
        )
    };
    if is_missing(status) {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        bail!(
            "could not read the registry value (Windows error {})",
            status.0
        );
    }
    data.truncate(size as usize);
    Ok(Some(data))
}

fn write_value(key: &str, name: &str, kind: u32, data: &[u8]) -> Result<()> {
    let key = wide(key);
    let name = wide(name);
    let size = u32::try_from(data.len()).context("registry value is too large")?;
    // SAFETY: key and name are NUL-terminated; `data` holds `size` bytes.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            kind,
            Some(data.as_ptr().cast()),
            size,
        )
    };
    if status != ERROR_SUCCESS {
        bail!(
            "could not write the registry value (Windows error {})",
            status.0
        );
    }
    Ok(())
}

fn delete_value(key: &str, name: &str) -> Result<()> {
    let key = wide(key);
    let name = wide(name);
    // SAFETY: key and name are NUL-terminated and live for the call.
    let status = unsafe {
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
        )
    };
    if status != ERROR_SUCCESS && !is_missing(status) {
        bail!(
            "could not delete the registry value (Windows error {})",
            status.0
        );
    }
    Ok(())
}

fn decode_sz(data: &[u8]) -> OsString {
    let mut units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    OsString::from_wide(&units)
}

impl StartupRegistry for WindowsStartupRegistry {
    fn run_command(&self) -> Result<Option<OsString>> {
        Ok(read_value(RUN_KEY, &self.value_name, RRF_RT_REG_SZ)?.map(|data| decode_sz(&data)))
    }

    fn set_run_command(&self, command: &OsStr) -> Result<()> {
        let data: Vec<u8> = wide(command)
            .iter()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        write_value(RUN_KEY, &self.value_name, REG_SZ.0, &data)
    }

    fn remove_run_command(&self) -> Result<()> {
        delete_value(RUN_KEY, &self.value_name)
    }

    fn startup_approval(&self) -> Result<Option<Vec<u8>>> {
        read_value(STARTUP_APPROVED_KEY, &self.value_name, RRF_RT_REG_BINARY)
    }

    fn remove_startup_approval(&self) -> Result<()> {
        delete_value(STARTUP_APPROVED_KEY, &self.value_name)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, ffi::OsString, path::Path};

    use super::{
        command_executable, is_enabled, set_enabled, startup_command, sync_registered_path,
        PathSync, StartupRegistry,
    };

    #[derive(Default)]
    struct FakeRegistry {
        run: RefCell<Option<OsString>>,
        approval: RefCell<Option<Vec<u8>>>,
        writes: RefCell<usize>,
    }

    impl StartupRegistry for FakeRegistry {
        fn run_command(&self) -> anyhow::Result<Option<OsString>> {
            Ok(self.run.borrow().clone())
        }
        fn set_run_command(&self, command: &std::ffi::OsStr) -> anyhow::Result<()> {
            *self.run.borrow_mut() = Some(command.to_owned());
            *self.writes.borrow_mut() += 1;
            Ok(())
        }
        fn remove_run_command(&self) -> anyhow::Result<()> {
            *self.run.borrow_mut() = None;
            Ok(())
        }
        fn startup_approval(&self) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(self.approval.borrow().clone())
        }
        fn remove_startup_approval(&self) -> anyhow::Result<()> {
            *self.approval.borrow_mut() = None;
            Ok(())
        }
    }

    const EXE: &str = r"C:\Tools\Rust Shot\rustshot.exe";

    #[test]
    fn default_is_off() {
        let registry = FakeRegistry::default();
        assert!(!is_enabled(&registry).unwrap());
        assert_eq!(
            sync_registered_path(&registry, Path::new(EXE)).unwrap(),
            PathSync::NotRegistered
        );
        assert_eq!(*registry.writes.borrow(), 0);
    }

    #[test]
    fn command_is_quoted_and_silent() {
        assert_eq!(
            startup_command(Path::new(EXE)),
            OsString::from(r#""C:\Tools\Rust Shot\rustshot.exe" --autostart"#)
        );
        assert_eq!(
            command_executable(&startup_command(Path::new(EXE))),
            OsString::from(EXE)
        );
        assert_eq!(
            command_executable(&OsString::from(r"C:\a\rustshot.exe --autostart")),
            OsString::from(r"C:\a\rustshot.exe")
        );
    }

    #[test]
    fn enabling_and_disabling_round_trip() {
        let registry = FakeRegistry::default();
        set_enabled(&registry, true, Path::new(EXE)).unwrap();
        assert!(is_enabled(&registry).unwrap());
        assert_eq!(
            registry.run.borrow().as_deref(),
            Some(startup_command(Path::new(EXE)).as_os_str())
        );
        set_enabled(&registry, false, Path::new(EXE)).unwrap();
        assert!(!is_enabled(&registry).unwrap());
        assert!(registry.run.borrow().is_none());
    }

    #[test]
    fn task_manager_disable_is_respected() {
        let registry = FakeRegistry::default();
        set_enabled(&registry, true, Path::new(EXE)).unwrap();
        *registry.approval.borrow_mut() = Some(vec![3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(!is_enabled(&registry).unwrap());

        // Startup sync after the exe moved must not re-enable it.
        let moved = Path::new(r"D:\Apps\rustshot.exe");
        assert_eq!(
            sync_registered_path(&registry, moved).unwrap(),
            PathSync::Updated
        );
        assert!(!is_enabled(&registry).unwrap());
        assert!(registry.approval.borrow().is_some());
        assert_eq!(
            registry.run.borrow().as_deref(),
            Some(startup_command(moved).as_os_str())
        );

        // An explicit enable in RustShot clears the disable flag.
        set_enabled(&registry, true, moved).unwrap();
        assert!(is_enabled(&registry).unwrap());
    }

    #[test]
    fn enabled_approval_values_count_as_enabled() {
        let registry = FakeRegistry::default();
        set_enabled(&registry, true, Path::new(EXE)).unwrap();
        for first in [2_u8, 6] {
            *registry.approval.borrow_mut() = Some(vec![first, 0, 0, 0]);
            assert!(is_enabled(&registry).unwrap());
        }
        *registry.approval.borrow_mut() = Some(Vec::new());
        assert!(is_enabled(&registry).unwrap());
    }

    #[test]
    fn unchanged_path_is_not_rewritten() {
        let registry = FakeRegistry::default();
        set_enabled(&registry, true, Path::new(EXE)).unwrap();
        let writes = *registry.writes.borrow();
        assert_eq!(
            sync_registered_path(&registry, Path::new(&EXE.to_ascii_uppercase())).unwrap(),
            PathSync::UpToDate
        );
        assert_eq!(*registry.writes.borrow(), writes);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod registry_tests {
    use std::path::Path;

    use super::{
        is_enabled, set_enabled, startup_command, sync_registered_path, PathSync, StartupRegistry,
        WindowsStartupRegistry,
    };

    #[test]
    fn real_registry_round_trip() {
        let name = format!("RustshotAutostartTest-{}", std::process::id());
        let registry = WindowsStartupRegistry::with_value_name(&name);
        let exe = Path::new(r"C:\Teste Área\rustshot.exe");
        let moved = Path::new(r"D:\Other\rustshot.exe");

        // Start clean even if an earlier aborted run left values behind.
        set_enabled(&registry, false, exe).unwrap();
        assert!(!is_enabled(&registry).unwrap());

        set_enabled(&registry, true, exe).unwrap();
        assert_eq!(
            registry.run_command().unwrap().as_deref(),
            Some(startup_command(exe).as_os_str())
        );
        assert!(is_enabled(&registry).unwrap());

        assert_eq!(
            sync_registered_path(&registry, moved).unwrap(),
            PathSync::Updated
        );
        assert_eq!(
            registry.run_command().unwrap().as_deref(),
            Some(startup_command(moved).as_os_str())
        );

        // Simulate Task Manager disabling the entry.
        registry
            .set_startup_approval_for_tests(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        assert_eq!(
            registry.startup_approval().unwrap().map(|value| value[0]),
            Some(3)
        );
        assert!(!is_enabled(&registry).unwrap());
        sync_registered_path(&registry, exe).unwrap();
        assert!(!is_enabled(&registry).unwrap());

        set_enabled(&registry, true, exe).unwrap();
        assert!(is_enabled(&registry).unwrap());
        assert!(registry.startup_approval().unwrap().is_none());

        registry
            .set_startup_approval_for_tests(&[2, 0, 0, 0])
            .unwrap();
        assert!(is_enabled(&registry).unwrap());

        set_enabled(&registry, false, exe).unwrap();
        assert!(registry.run_command().unwrap().is_none());
        assert!(registry.startup_approval().unwrap().is_none());
    }
}
