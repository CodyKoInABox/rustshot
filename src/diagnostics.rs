//! Small local diagnostic log and support-report generator.

use std::{
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::PathBuf,
    sync::Mutex,
};

use rustshot::{
    config::{config_path, Config},
    i18n::{self, Language, Msg},
    platform::windows::clock::LocalTime,
};

const LOG_FILE_NAME: &str = "rustshot.log";
const OLD_LOG_FILE_NAME: &str = "rustshot.old.log";
const REPORT_FILE_NAME: &str = "rustshot-diagnostics.txt";
const MAX_LOG_BYTES: u64 = 1024 * 1024;
const MAX_LOG_MESSAGE_CHARS: usize = 8192;
const REPORT_LOG_LINES: usize = 40;
static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Initializes bounded local logging and records the current application version.
pub fn initialize() {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if let Err(error) = initialize_inner() {
        eprintln!("RustShot could not initialize diagnostics: {error}");
    }
}

fn initialize_inner() -> io::Result<()> {
    let directory = directory();
    let log_path = prepare_log(&directory)?;
    append_line(
        &log_path,
        &format!("started RustShot {}", env!("CARGO_PKG_VERSION")),
    )
}

fn prepare_log(directory: &std::path::Path) -> io::Result<PathBuf> {
    fs::create_dir_all(directory)?;
    let log_path = directory.join(LOG_FILE_NAME);
    if fs::metadata(&log_path).is_ok_and(|metadata| metadata.len() >= MAX_LOG_BYTES) {
        let old_log = directory.join(OLD_LOG_FILE_NAME);
        if old_log.exists() {
            fs::remove_file(&old_log)?;
        }
        fs::rename(&log_path, old_log)?;
    }
    Ok(log_path)
}

/// Records an error without collecting screenshots or clipboard contents.
pub fn record_error(title: &str, description: &str) {
    record(&format!(
        "ERROR {title}: {}",
        description.replace(['\r', '\n'], " ")
    ));
}

/// Records a concise application lifecycle event.
pub fn record(message: &str) {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let directory = directory();
    if let Ok(log_path) = prepare_log(&directory) {
        let bounded: String = message.chars().take(MAX_LOG_MESSAGE_CHARS).collect();
        let _ = append_line(&log_path, &bounded);
    }
}

fn append_line(path: &std::path::Path, message: &str) -> io::Result<()> {
    let timestamp = LocalTime::now().rfc3339_millis();
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{timestamp} {message}")
}

/// Writes a support report beside the bounded log and returns its path.
pub fn write_report(config: &Config) -> io::Result<PathBuf> {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let directory = directory();
    fs::create_dir_all(&directory)?;
    let log_path = directory.join(LOG_FILE_NAME);
    let recent_log = fs::read_to_string(&log_path)
        .ok()
        .map(|log| tail_lines(&log, REPORT_LOG_LINES))
        .unwrap_or_else(|| i18n::text(Msg::DiagNoLog).to_owned());
    let report = report_text(i18n::language(), config, &log_path, &recent_log);
    let report_path = directory.join(REPORT_FILE_NAME);
    fs::write(&report_path, report)?;
    Ok(report_path)
}

/// Returns the directory containing Rustshot's log and generated support report.
pub fn directory() -> PathBuf {
    config_path()
        .ok()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| std::env::temp_dir().join("Rustshot"))
}

fn tail_lines(contents: &str, count: usize) -> String {
    let lines: Vec<_> = contents.lines().collect();
    let start = lines.len().saturating_sub(count);
    let mut tail = lines[start..].join("\n");
    tail.push('\n');
    tail
}

fn report_text(
    language: Language,
    config: &Config,
    log_path: &std::path::Path,
    recent_log: &str,
) -> String {
    let line = |report: &mut String, id: Msg, value: &dyn std::fmt::Display| {
        let _ = writeln!(
            report,
            "{}",
            i18n::format_in(language, id, &[&value.to_string()])
        );
    };
    let mut report = String::new();
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let title = i18n::text_in(language, Msg::DiagTitle);
    let _ = writeln!(report, "{title}");
    let _ = writeln!(report, "{}", "=".repeat(title.chars().count()));
    line(&mut report, Msg::DiagVersion, &env!("CARGO_PKG_VERSION"));
    line(
        &mut report,
        Msg::DiagTarget,
        &format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
    );
    line(&mut report, Msg::DiagProfile, &profile);
    line(&mut report, Msg::DiagSchema, &config.config_version);
    line(
        &mut report,
        Msg::DiagConfigPath,
        &config_path().map_or_else(
            |error| i18n::format_in(language, Msg::DiagUnavailable, &[&error.to_string()]),
            |path| path.display().to_string(),
        ),
    );
    line(&mut report, Msg::DiagLogPath, &log_path.display());
    line(
        &mut report,
        Msg::DiagAutosaveDir,
        &config.autosave_directory.display(),
    );
    line(
        &mut report,
        Msg::DiagFullscreenShortcut,
        &config.fullscreen_shortcut,
    );
    line(
        &mut report,
        Msg::DiagRegionShortcut,
        &config.region_shortcut,
    );
    line(
        &mut report,
        Msg::DiagImageFormat,
        &format!("{:?}", config.image_format),
    );
    line(
        &mut report,
        Msg::DiagMonitorScope,
        &format!("{:?}", config.monitor_scope),
    );
    line(&mut report, Msg::DiagIncludeCursor, &config.include_cursor);
    line(&mut report, Msg::DiagSnap, &config.snap_to_windows);
    line(
        &mut report,
        Msg::DiagAllDisplays,
        &config.region_all_displays,
    );
    line(
        &mut report,
        Msg::DiagRepeat,
        &config.repeat_region_shortcut.as_ref().map_or_else(
            || i18n::text_in(language, Msg::DiagOff).to_owned(),
            |shortcut| shortcut.display_label(),
        ),
    );
    line(&mut report, Msg::DiagAutoCopy, &config.region_auto_copy);
    line(
        &mut report,
        Msg::DiagCopyFile,
        &config.clipboard_include_file,
    );
    line(&mut report, Msg::DiagAutosave, &config.region_autosave);
    line(
        &mut report,
        Msg::DiagTrayClick,
        &format!("{:?}", config.tray_left_click),
    );
    let _ = writeln!(report);
    let heading = i18n::text_in(language, Msg::DiagRecentLog);
    let _ = writeln!(report, "{heading}");
    let _ = writeln!(report, "{}", "-".repeat(heading.chars().count()));
    report.push_str(recent_log);
    report
}

#[cfg(test)]
mod tests {
    use super::{report_text, tail_lines};
    use rustshot::{config::Config, i18n::Language};
    use std::path::Path;

    #[test]
    fn diagnostic_report_contains_version_schema_and_recent_log() {
        let report = report_text(
            Language::English,
            &Config::default(),
            Path::new(r"C:\Rustshot\rustshot.log"),
            "a recent error\n",
        );

        assert!(report.contains(concat!("Version: ", env!("CARGO_PKG_VERSION"))));
        assert!(report.contains("Configuration schema: 1"));
        assert!(report.contains("a recent error"));
    }

    #[test]
    fn diagnostic_report_headings_follow_the_language_and_keep_the_data() {
        let report = report_text(
            Language::PortugueseBrazil,
            &Config::default(),
            Path::new(r"C:\Rustshot\rustshot.log"),
            "a recent error\n",
        );

        assert!(report.starts_with("Diagnóstico do RustShot\n=======================\n"));
        assert!(report.contains(concat!("Versão: ", env!("CARGO_PKG_VERSION"))));
        assert!(report.contains("Esquema da configuração: 1"));
        assert!(report.contains("Atalho de repetir região: "));
        assert!(report.contains("Registro de diagnóstico recente\n-----------"));
        assert!(report.contains("a recent error"));
    }

    #[test]
    fn log_tail_is_bounded_to_the_requested_line_count() {
        assert_eq!(tail_lines("one\ntwo\nthree\n", 2), "two\nthree\n");
    }
}
