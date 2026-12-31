#![cfg(feature = "test-support")]

use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::sync::Mutex;

#[cfg(windows)]
use config::ConfigError;
use config::test_support::{ConfigService, TestEnv};
use contracts::{AppConfig, ConfigWarning, LogLevel, StorageMode};
use tempfile::TempDir;

/// Serializes all tests in this binary because `log::set_logger` / `log::set_max_level`
/// is process-global state.
static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock_logging() -> std::sync::MutexGuard<'static, ()> {
    LOG_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn new_standard_service() -> (TempDir, TempDir, ConfigService<TestEnv>) {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));
    (exe_dir, app_data, service)
}

/// Verifies the `YYYY-MM-DD HH:MM:SS.mmm LEVEL <target>: <msg>` line prefix format.
fn assert_valid_log_line_format(line: &str) {
    let bytes = line.as_bytes();
    assert!(
        bytes.len() >= 25,
        "log line too short for timestamp prefix: {line:?}"
    );
    assert!(
        bytes[0..4].iter().all(u8::is_ascii_digit),
        "year in {line:?}"
    );
    assert_eq!(bytes[4], b'-', "dash1 in {line:?}");
    assert!(
        bytes[5..7].iter().all(u8::is_ascii_digit),
        "month in {line:?}"
    );
    assert_eq!(bytes[7], b'-', "dash2 in {line:?}");
    assert!(
        bytes[8..10].iter().all(u8::is_ascii_digit),
        "day in {line:?}"
    );
    assert_eq!(bytes[10], b' ', "date/time sep in {line:?}");
    assert!(
        bytes[11..13].iter().all(u8::is_ascii_digit),
        "hour in {line:?}"
    );
    assert_eq!(bytes[13], b':', "colon1 in {line:?}");
    assert!(
        bytes[14..16].iter().all(u8::is_ascii_digit),
        "min in {line:?}"
    );
    assert_eq!(bytes[16], b':', "colon2 in {line:?}");
    assert!(
        bytes[17..19].iter().all(u8::is_ascii_digit),
        "sec in {line:?}"
    );
    assert_eq!(bytes[19], b'.', "dot in {line:?}");
    assert!(
        bytes[20..23].iter().all(u8::is_ascii_digit),
        "millis in {line:?}"
    );
    assert_eq!(bytes[23], b' ', "time/level sep in {line:?}");

    let rest = &line[24..];
    let (level, after_level) = rest
        .split_once(' ')
        .unwrap_or_else(|| panic!("missing space after level in {line:?}"));
    assert!(
        matches!(level, "ERROR" | "WARN" | "INFO" | "DEBUG" | "TRACE"),
        "unexpected level {level:?} in {line:?}"
    );
    let (target, _msg) = after_level
        .split_once(": ")
        .unwrap_or_else(|| panic!("missing '<target>: <msg>' delimiter in {line:?}"));
    assert!(!target.is_empty(), "empty target in {line:?}");
}

#[test]
fn level_priority_cli_overrides_config_which_overrides_warn_default() {
    let _guard = lock_logging();

    // 1. Default level (neither CLI nor config specified) -> WARN.
    {
        let (_exe_dir, _app_data, service) = new_standard_service();
        let config = AppConfig::default();
        let handle = service
            .init_logging(None, &config)
            .expect("init_logging with default level");

        log::error!(target: "slice1::default", "default-err-visible");
        log::warn!(target: "slice1::default", "default-warn-visible");
        log::info!(target: "slice1::default", "default-info-hidden");
        log::debug!(target: "slice1::default", "default-debug-hidden");
        log::trace!(target: "slice1::default", "default-trace-hidden");

        // Must be flushed immediately per line (readable before LogHandle drops).
        let log_path = service.logs_dir().join("desktop-widgets.log");
        let content = fs::read_to_string(&log_path).expect("read log before drop");
        assert!(
            content.contains("default-err-visible"),
            "content:\n{content}"
        );
        assert!(
            content.contains("default-warn-visible"),
            "content:\n{content}"
        );
        assert!(
            !content.contains("default-info-hidden"),
            "content:\n{content}"
        );
        assert!(
            !content.contains("default-debug-hidden"),
            "content:\n{content}"
        );
        assert!(
            !content.contains("default-trace-hidden"),
            "content:\n{content}"
        );

        let lines: Vec<&str> = content.lines().collect();
        assert!(
            lines.len() >= 3,
            "expected header + 2 log lines, got:\n{content}"
        );
        for line in &lines {
            assert_valid_log_line_format(line);
        }
        assert!(
            lines[0].contains(env!("CARGO_PKG_VERSION")),
            "header: {}",
            lines[0]
        );
        assert!(lines[0].contains("Standard"), "header: {}", lines[0]);
        assert!(lines[0].contains("WARN"), "header: {}", lines[0]);
        assert!(lines[0].contains("default"), "header: {}", lines[0]);
        assert!(lines[1].contains("ERROR slice1::default: default-err-visible"));
        assert!(lines[2].contains("WARN slice1::default: default-warn-visible"));

        drop(handle);
    }

    // 2. config.log_level overrides default WARN -> INFO.
    {
        let (_exe_dir, _app_data, service) = new_standard_service();
        let config = AppConfig {
            log_level: Some(LogLevel::Info),
            ..AppConfig::default()
        };
        let handle = service
            .init_logging(None, &config)
            .expect("init_logging with config level");

        log::warn!(target: "slice1::cfg", "cfg-warn-visible");
        log::info!(target: "slice1::cfg", "cfg-info-visible");
        log::debug!(target: "slice1::cfg", "cfg-debug-hidden");
        drop(handle);

        let content = fs::read_to_string(service.logs_dir().join("desktop-widgets.log"))
            .expect("read config-level log");
        let lines: Vec<&str> = content.lines().collect();
        assert!(lines[0].contains("INFO"), "header: {}", lines[0]);
        assert!(lines[0].contains("config"), "header: {}", lines[0]);
        assert!(content.contains("cfg-warn-visible"));
        assert!(content.contains("cfg-info-visible"));
        assert!(!content.contains("cfg-debug-hidden"));
    }

    // 3. cli_override overrides config.log_level (even when stricter or more verbose).
    {
        let (_exe_dir, _app_data, service) = new_standard_service();
        let config = AppConfig {
            log_level: Some(LogLevel::Error),
            ..AppConfig::default()
        };
        let handle = service
            .init_logging(Some(LogLevel::Trace), &config)
            .expect("init_logging with cli override Trace");

        log::debug!(target: "slice1::cli", "cli-debug-visible");
        log::trace!(target: "slice1::cli", "cli-trace-visible");
        drop(handle);

        let content = fs::read_to_string(service.logs_dir().join("desktop-widgets.log"))
            .expect("read cli-trace log");
        let lines: Vec<&str> = content.lines().collect();
        assert!(lines[0].contains("TRACE"), "header: {}", lines[0]);
        assert!(lines[0].contains("cli"), "header: {}", lines[0]);
        assert!(content.contains("cli-debug-visible"));
        assert!(content.contains("cli-trace-visible"));
    }
}

#[test]
fn startup_header_is_written_even_at_error_level_and_replays_suppressed_warnings() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    service.seed_suppressed_warnings(vec![
        ConfigWarning::SchemaTooNew { found_version: 9 },
        ConfigWarning::CorruptBackedUp {
            backup_path: r"C:\Temp\config.toml.bak".into(),
        },
    ]);

    let config = AppConfig {
        log_level: Some(LogLevel::Trace),
        ..AppConfig::default()
    };
    let handle = service
        .init_logging(Some(LogLevel::Error), &config)
        .expect("init_logging with cli Error override");

    // Buffered suppressed warnings must be drained once replayed.
    assert!(service.suppressed_warnings().is_empty());

    log::error!(target: "slice1::err", "fatal-problem");
    log::warn!(target: "slice1::err", "warn-filtered-out");
    log::info!(target: "slice1::err", "info-filtered-out");
    drop(handle);

    let content = fs::read_to_string(service.logs_dir().join("desktop-widgets.log"))
        .expect("read error-level log");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "expected header + 2 replayed warnings + 1 error:\n{content}"
    );
    for line in &lines {
        assert_valid_log_line_format(line);
    }

    // Line 0: startup header written unconditionally despite Error level.
    assert!(
        lines[0].contains(env!("CARGO_PKG_VERSION")),
        "header: {}",
        lines[0]
    );
    assert!(lines[0].contains("Standard"), "header: {}", lines[0]);
    assert!(lines[0].contains("ERROR"), "header: {}", lines[0]);
    assert!(lines[0].contains("cli"), "header: {}", lines[0]);

    // Lines 1-2: replayed suppressed warnings immediately after startup header as WARN lines.
    assert!(lines[1].contains(" WARN "), "line 1: {}", lines[1]);
    assert!(lines[1].contains('9'), "line 1: {}", lines[1]);
    assert!(lines[2].contains(" WARN "), "line 2: {}", lines[2]);
    assert!(lines[2].contains("config.toml.bak"), "line 2: {}", lines[2]);

    // Line 3: ERROR record emitted, WARN/INFO caller records filtered out.
    assert!(lines[3].contains("ERROR slice1::err: fatal-problem"));
    assert!(!content.contains("warn-filtered-out"));
    assert!(!content.contains("info-filtered-out"));
}

#[test]
fn writer_redacts_mac_addresses_guids_in_device_paths_and_user_profile_paths() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    service.seed_suppressed_warnings(vec![ConfigWarning::CorruptBackedUp {
        backup_path: r"C:\Users\Grace\AppData\Roaming\DesktopWidgets\config.toml.bak".into(),
    }]);

    let config = AppConfig::default();
    let handle = service
        .init_logging(Some(LogLevel::Info), &config)
        .expect("init_logging for redaction test");

    // MAC addresses (colon and hyphen, upper and lower case).
    log::warn!(
        target: "slice2::mac",
        "nic primary=AA:BB:CC:DD:EE:FF backup=00-1a-2b-3c-4d-5e inline:11:22:33:44:55:66"
    );

    // GUIDs / UUIDs standalone, braced, and embedded inside Windows device paths.
    log::warn!(
        target: "slice2::guid",
        "bare=550e8400-e29b-41d4-a716-446655440000 monitor=\\\\?\\DISPLAY#DELA001#5&12345678&0&UID256#{{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}} vol=\\\\?\\Volume{{12345678-9abc-def0-1234-56789abcdef0}}\\"
    );

    // User profile paths across casing, drives, spaces, Unicode, slashes, extended prefix, and Debug escaping.
    log::warn!(
        target: "slice2::user",
        "std=C:\\Users\\Alice\\AppData\\Roaming\\DesktopWidgets\\config.toml low=c:\\users\\bob\\Desktop\\x.exe drv=D:\\Users\\Carol\\logs\\a.log"
    );
    log::warn!(
        target: "slice2::user2",
        "space=C:\\Users\\John Doe\\Documents\\note.txt uni=C:\\Users\\张三\\AppData\\f.toml fwd=C:/Users/Dave/AppData/c.toml ext=\\\\?\\C:\\Users\\Eve\\Desktop\\w.exe dbg={:?}",
        r"C:\Users\Frank\AppData\config.toml"
    );
    drop(handle);

    let content = fs::read_to_string(service.logs_dir().join("desktop-widgets.log"))
        .expect("read redacted log");

    // Every line still has an intact timestamp prefix (no false-positive redaction on dates/times).
    for line in content.lines() {
        assert_valid_log_line_format(line);
    }

    // No raw MAC addresses remain.
    for leaked in [
        "AA:BB:CC:DD:EE:FF",
        "00-1a-2b-3c-4d-5e",
        "11:22:33:44:55:66",
    ] {
        assert!(
            !content.contains(leaked),
            "MAC {leaked} leaked into log:\n{content}"
        );
    }

    // No raw GUIDs/UUIDs remain, while surrounding device path context stays intact.
    for leaked in [
        "550e8400-e29b-41d4-a716-446655440000",
        "e6f07b5f-ee97-4a90-b076-33f57bf4eaa7",
        "12345678-9abc-def0-1234-56789abcdef0",
    ] {
        assert!(
            !content.contains(leaked),
            "GUID {leaked} leaked into log:\n{content}"
        );
    }
    assert!(
        content.contains(r"DISPLAY#DELA001#5&12345678&0&UID256#"),
        "content:\n{content}"
    );

    // No usernames remain and paths are rewritten to %USERPROFILE%\.
    for leaked in [
        "Alice", "bob", "Carol", "John Doe", "张三", "Dave", "Eve", "Frank", "Grace",
    ] {
        assert!(
            !content.contains(leaked),
            "username {leaked} leaked into log:\n{content}"
        );
    }
    assert!(
        content.contains(r"%USERPROFILE%\AppData\Roaming\DesktopWidgets\config.toml"),
        "expected standard %USERPROFILE% rewrite:\n{content}"
    );
    assert!(
        content.contains(r"%USERPROFILE%\AppData\Roaming\DesktopWidgets\config.toml.bak"),
        "expected suppressed warning %USERPROFILE% rewrite:\n{content}"
    );
    assert!(
        content.contains(r"%USERPROFILE%\Documents\note.txt"),
        "expected space-username %USERPROFILE% rewrite:\n{content}"
    );
    assert!(
        content.contains(r"%USERPROFILE%\AppData\f.toml"),
        "expected unicode-username %USERPROFILE% rewrite:\n{content}"
    );
}

#[test]
fn user_profile_redaction_handles_mixed_separators_and_windows_username_punctuation() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging for mixed-separator and punctuation redaction test");

    log::warn!(
        target: "redact::mixed",
        "m1=C:/Users\\Alice\\AppData\\config.toml m2=C:\\Users/Bob/AppData/config.toml m3=C:/Users/John Doe\\AppData\\config.toml"
    );
    log::warn!(
        target: "redact::punct",
        "p1=C:\\Users\\O'Brien\\AppData\\Roaming\\DesktopWidgets\\config.toml p2=C:\\Users\\Carol (Work)\\Desktop\\w.exe p3=C:\\Users\\Smith, Jane [Admin]\\AppData\\c.toml"
    );
    drop(handle);

    let content = fs::read_to_string(service.logs_dir().join("desktop-widgets.log"))
        .expect("read redacted log");

    for line in content.lines() {
        assert_valid_log_line_format(line);
    }

    for leaked in [
        "Alice",
        "Bob",
        "John Doe",
        "O'Brien",
        "Carol (Work)",
        "Carol",
        "Smith, Jane [Admin]",
        "Jane",
    ] {
        assert!(
            !content.contains(leaked),
            "username {leaked:?} leaked into log:\n{content}"
        );
    }

    assert!(
        content.contains(r"m1=%USERPROFILE%\AppData\config.toml"),
        "expected m1 rewrite:\n{content}"
    );
    assert!(
        content.contains("m2=%USERPROFILE%/AppData/config.toml"),
        "expected m2 rewrite:\n{content}"
    );
    assert!(
        content.contains(r"m3=%USERPROFILE%\AppData\config.toml"),
        "expected m3 rewrite:\n{content}"
    );
    assert!(
        content.contains(r"p1=%USERPROFILE%\AppData\Roaming\DesktopWidgets\config.toml"),
        "expected p1 rewrite:\n{content}"
    );
    assert!(
        content.contains(r"p2=%USERPROFILE%\Desktop\w.exe"),
        "expected p2 rewrite:\n{content}"
    );
    assert!(
        content.contains(r"p3=%USERPROFILE%\AppData\c.toml"),
        "expected p3 rewrite:\n{content}"
    );
}

#[test]
fn dropping_log_handle_detaches_sink_prevents_reopen_and_allows_immediate_delete() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging for drop-detach test");

    log::error!(target: "drop_test", "before-drop-line");
    drop(handle);

    let log_path = service.logs_dir().join("desktop-widgets.log");
    let content_after_drop = fs::read_to_string(&log_path).expect("read log after drop");
    assert!(content_after_drop.contains("before-drop-line"));

    // Logging after LogHandle is dropped must neither append to nor reopen the log file.
    log::error!(target: "drop_test", "after-drop-must-not-appear");
    assert_eq!(
        fs::read_to_string(&log_path).expect("read log after post-drop error"),
        content_after_drop,
        "logging after LogHandle drop must not append to log file"
    );

    // Deleting the log file must succeed immediately on Windows (no leaked handle).
    fs::remove_file(&log_path).expect("delete log file immediately after LogHandle drop");

    // Subsequent log calls must not recreate the deleted log file.
    log::error!(target: "drop_test", "after-delete-must-not-recreate");
    assert!(
        !log_path.exists(),
        "logging after LogHandle drop must not recreate deleted log file"
    );
}

const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_LOG_BYTES: u64 = 6 * 1024 * 1024;

#[test]
fn rolling_rotation_caps_at_three_files_of_two_mb_each_and_discards_oldest() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    let config = AppConfig::default();
    let handle = service
        .init_logging(Some(LogLevel::Warn), &config)
        .expect("init_logging for rotation test");

    // Emit ~7.6 MB across 1,900 lines (~4 KB each) so rotation occurs 3+ times.
    let payload = "X".repeat(4000);
    let total_lines = 1900usize;
    for seq in 0..total_lines {
        log::warn!(target: "slice3::roll", "seq={seq:04} {payload}");
    }
    drop(handle);

    let logs_dir = service.logs_dir();
    let mut entries: Vec<(String, u64)> = fs::read_dir(&logs_dir)
        .expect("read logs dir")
        .map(|entry| {
            let entry = entry.expect("dir entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            let size = entry.metadata().expect("file metadata").len();
            (name, size)
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    assert!(
        entries.len() <= 3,
        "at most 3 rolling log files allowed, found: {entries:?}"
    );
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "desktop-widgets.log",
            "desktop-widgets.log.1",
            "desktop-widgets.log.2"
        ]
    );

    let mut total_size = 0u64;
    for (name, size) in &entries {
        assert!(*size > 0, "{name} should be non-empty");
        assert!(
            *size <= MAX_LOG_FILE_BYTES,
            "{name} exceeded 2 MB cap: {size} > {MAX_LOG_FILE_BYTES}"
        );
        total_size += *size;
    }
    assert!(
        total_size <= MAX_TOTAL_LOG_BYTES,
        "total log size exceeded 6 MB cap: {total_size} > {MAX_TOTAL_LOG_BYTES}"
    );

    let active = fs::read_to_string(logs_dir.join("desktop-widgets.log")).expect("read active");
    let arch1 = fs::read_to_string(logs_dir.join("desktop-widgets.log.1")).expect("read .1");
    let arch2 = fs::read_to_string(logs_dir.join("desktop-widgets.log.2")).expect("read .2");

    let newest_marker = format!("seq={:04}", total_lines - 1);
    assert!(
        active.contains(&newest_marker),
        "newest record {newest_marker} should reside in active log"
    );
    assert!(
        !active.contains("seq=0000") && !arch1.contains("seq=0000") && !arch2.contains("seq=0000"),
        "oldest record seq=0000 should have been discarded after >6 MB of writes"
    );
}

#[test]
fn pre_write_size_check_rotates_existing_near_limit_log_before_writing_startup_header() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    let logs_dir = service.logs_dir();
    fs::create_dir_all(&logs_dir).expect("create logs dir");

    let seeded_size = (MAX_LOG_FILE_BYTES - 16) as usize;
    fs::write(
        logs_dir.join("desktop-widgets.log"),
        vec![b'Z'; seeded_size],
    )
    .expect("seed near-limit active log");

    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging over near-limit log");
    drop(handle);

    let arch1_meta = fs::metadata(logs_dir.join("desktop-widgets.log.1"))
        .expect("pre-seeded log should have rotated to .1");
    assert_eq!(arch1_meta.len(), seeded_size as u64);

    let active_content =
        fs::read_to_string(logs_dir.join("desktop-widgets.log")).expect("read fresh active log");
    assert!(active_content.len() as u64 <= MAX_LOG_FILE_BYTES);
    assert!(active_content.contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn single_oversized_log_line_is_capped_to_two_mb_file_limit() {
    let _guard = lock_logging();

    let (_exe_dir, _app_data, service) = new_standard_service();
    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging for oversized line test");

    let huge = "A".repeat((MAX_LOG_FILE_BYTES as usize) + 512 * 1024);
    log::warn!(target: "slice3::huge", "{huge}");
    drop(handle);

    let logs_dir = service.logs_dir();
    let entries: Vec<(String, u64)> = fs::read_dir(&logs_dir)
        .expect("read logs dir")
        .map(|e| {
            let e = e.expect("entry");
            (
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().expect("meta").len(),
            )
        })
        .collect();

    assert!(entries.len() <= 3, "unexpected files: {entries:?}");
    for (name, size) in entries {
        assert!(
            size <= MAX_LOG_FILE_BYTES,
            "{name} exceeded 2 MB on oversized line: {size}"
        );
    }
}

#[test]
fn portable_writable_mode_writes_logs_under_exe_dir_and_records_portable_mode() {
    let _guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));
    let loaded = service.load_or_init().expect("load portable config");
    assert_eq!(loaded.storage_mode, StorageMode::Portable);

    let handle = service
        .init_logging(None, &loaded.config)
        .expect("init_logging in writable portable mode");
    log::warn!(target: "slice4::portable", "portable-writable-marker");
    drop(handle);

    let log_path = exe_dir.path().join("logs").join("desktop-widgets.log");
    assert!(
        log_path.is_file(),
        "portable log should live under exe_dir/logs"
    );
    assert!(
        !app_data.path().join("DesktopWidgets").exists(),
        "portable logging must never touch %APPDATA%"
    );

    let content = fs::read_to_string(&log_path).expect("read portable log");
    let first_line = content.lines().next().expect("startup header line");
    assert!(first_line.contains("Portable"), "header: {first_line}");
    assert!(content.contains("portable-writable-marker"));
}

#[cfg(windows)]
struct IcaclsDenyWriteGuard {
    dir: PathBuf,
}

#[cfg(windows)]
impl IcaclsDenyWriteGuard {
    fn apply(dir: &Path) -> Self {
        let output = Command::new("icacls")
            .arg(dir)
            .arg("/deny")
            .arg("*S-1-1-0:(W)")
            .output()
            .expect("invoke icacls /deny");
        assert!(
            output.status.success(),
            "icacls /deny failed for {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        Self {
            dir: dir.to_path_buf(),
        }
    }
}

#[cfg(windows)]
impl Drop for IcaclsDenyWriteGuard {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.dir)
            .arg("/remove:d")
            .arg("*S-1-1-0")
            .output();
    }
}

#[cfg(windows)]
#[test]
fn portable_read_only_returns_ok_without_creating_log_files_or_touching_appdata() {
    let _guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let _deny_write = IcaclsDenyWriteGuard::apply(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));
    let loaded = service
        .load_or_init()
        .expect("load read-only portable config");
    assert_eq!(loaded.storage_mode, StorageMode::PortableReadOnly);

    let handle = service
        .init_logging(Some(LogLevel::Trace), &loaded.config)
        .expect("init_logging in PortableReadOnly must return Ok without blocking startup");

    log::error!(target: "slice4::ro", "must-not-write");
    log::warn!(target: "slice4::ro", "must-not-write");
    log::trace!(target: "slice4::ro", "must-not-write");
    drop(handle);

    assert!(
        !exe_dir.path().join("logs").exists(),
        "PortableReadOnly must not create logs/ directory"
    );
    assert!(
        !app_data.path().join("DesktopWidgets").exists(),
        "PortableReadOnly must never fall back to %APPDATA%"
    );
}

#[cfg(windows)]
#[test]
fn standard_mode_unwritable_dir_returns_config_error_io_and_preserves_suppressed_warnings() {
    let _guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let _deny_write = IcaclsDenyWriteGuard::apply(app_data.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));
    service.seed_suppressed_warnings(vec![ConfigWarning::SchemaTooNew { found_version: 5 }]);

    let err = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .err()
        .expect("unwritable Standard logs dir must return ConfigError::Io");
    assert!(
        matches!(err, ConfigError::Io(_)),
        "expected ConfigError::Io, got: {err:?}"
    );
    assert_eq!(
        service.suppressed_warnings(),
        vec![ConfigWarning::SchemaTooNew { found_version: 5 }],
        "failed init_logging must not discard buffered suppressed warnings"
    );
}

#[cfg(windows)]
#[test]
fn rotation_retries_transient_lock_and_handles_persistent_locks_without_data_loss() {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    let _guard = lock_logging();

    // Case A: transient lock on active log during rotation succeeds via bounded retry.
    {
        let (_exe_dir, _app_data, service) = new_standard_service();
        let logs_dir = service.logs_dir();
        fs::create_dir_all(&logs_dir).expect("create logs dir");

        let active_path = logs_dir.join("desktop-widgets.log");
        let seeded = format!(
            "TRANSIENT_LOCK_MARKER\n{}",
            "T".repeat((MAX_LOG_FILE_BYTES as usize) - 32)
        );
        fs::write(&active_path, &seeded).expect("seed near-limit active log");

        let (locked_tx, locked_rx) = mpsc::channel();
        let lock_path = active_path.clone();
        let holder = thread::spawn(move || {
            // FILE_SHARE_READ (1): blocks rename/write briefly, released before 3x50ms retries expire.
            let file = OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&lock_path)
                .expect("open active log with FILE_SHARE_READ");
            locked_tx.send(()).expect("signal lock acquired");
            thread::sleep(Duration::from_millis(70));
            drop(file);
        });
        locked_rx.recv().expect("wait for transient lock");

        let handle = service
            .init_logging(Some(LogLevel::Warn), &AppConfig::default())
            .expect("init_logging should wait out transient lock on rotate");
        log::warn!(target: "rotate::transient", "post-transient-rotate");
        drop(handle);
        holder.join().expect("lock holder finished");

        let arch1 = fs::read_to_string(logs_dir.join("desktop-widgets.log.1"))
            .expect("transiently locked active log should rotate to .1");
        assert!(arch1.starts_with("TRANSIENT_LOCK_MARKER"));
        let active = fs::read_to_string(&active_path).expect("read new active log");
        assert!(active.contains("post-transient-rotate"));
    }

    // Case B: persistent lock on active log without FILE_SHARE_DELETE (FILE_SHARE_READ | FILE_SHARE_WRITE = 3).
    // Rename fails, so rotation copies active -> .1 before truncating active.
    {
        let (_exe_dir, _app_data, service) = new_standard_service();
        let logs_dir = service.logs_dir();
        fs::create_dir_all(&logs_dir).expect("create logs dir");

        let active_path = logs_dir.join("desktop-widgets.log");
        let seeded = format!(
            "COPY_FALLBACK_MARKER\n{}",
            "C".repeat((MAX_LOG_FILE_BYTES as usize) - 32)
        );
        fs::write(&active_path, &seeded).expect("seed near-limit active log");

        let _reader_without_delete_share = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&active_path)
            .expect("open active log without FILE_SHARE_DELETE");

        let handle = service
            .init_logging(Some(LogLevel::Warn), &AppConfig::default())
            .expect("init_logging with active log held without FILE_SHARE_DELETE");
        log::warn!(target: "rotate::copy_fallback", "after-copy-fallback");
        drop(handle);
        drop(_reader_without_delete_share);

        let arch1 = fs::read_to_string(logs_dir.join("desktop-widgets.log.1"))
            .expect("copy fallback should preserve active log in .1");
        assert!(
            arch1.starts_with("COPY_FALLBACK_MARKER"),
            "copy fallback must preserve original log data in .1"
        );
        let active = fs::read_to_string(&active_path).expect("read active log");
        assert!(active.contains("after-copy-fallback"));
        assert!(active.len() as u64 <= MAX_LOG_FILE_BYTES);
    }

    // Case C: persistent exclusive lock on .1 archive (share_mode = 0).
    // Neither rename nor copy to .1 can succeed: active log MUST NOT be truncated,
    // and subsequent writes must not spin-rotate on every single line.
    {
        let (_exe_dir, _app_data, service) = new_standard_service();
        let logs_dir = service.logs_dir();
        fs::create_dir_all(&logs_dir).expect("create logs dir");

        let active_path = logs_dir.join("desktop-widgets.log");
        let arch1_path = logs_dir.join("desktop-widgets.log.1");
        let seeded = format!(
            "PRESERVED_WHEN_ARCH1_LOCKED\n{}",
            "P".repeat((MAX_LOG_FILE_BYTES as usize) - 40)
        );
        fs::write(&active_path, &seeded).expect("seed near-limit active log");
        fs::write(&arch1_path, "LOCKED_ARCHIVE_1\n").expect("seed .1 archive");

        let _arch1_lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&arch1_path)
            .expect("exclusively lock .1 archive");

        let handle = service
            .init_logging(Some(LogLevel::Warn), &AppConfig::default())
            .expect("init_logging with locked .1");

        // Emit 10 more lines; if rotation spin-retried on every line (3x50ms x 3 ops = 450ms/line),
        // 10 lines would take >4 seconds. With backoff it finishes in milliseconds.
        let started = Instant::now();
        for i in 0..10 {
            log::warn!(target: "rotate::locked_arch1", "post-lock-line-{i}");
        }
        let elapsed = started.elapsed();
        drop(handle);
        drop(_arch1_lock);

        assert!(
            elapsed < Duration::from_secs(2),
            "subsequent writes should not spin-rotate on every line (took {elapsed:?})"
        );
        let active = fs::read_to_string(&active_path).expect("read active log");
        assert!(
            active.starts_with("PRESERVED_WHEN_ARCH1_LOCKED"),
            "active log must NOT be truncated when archiving to .1 fails"
        );
        assert!(
            active.contains("post-lock-line-9"),
            "subsequent writes should still append cleanly after failed rotation"
        );
        assert_eq!(
            fs::read_to_string(&arch1_path).expect("read .1 archive"),
            "LOCKED_ARCHIVE_1\n"
        );
    }
}
