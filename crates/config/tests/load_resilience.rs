#![cfg(feature = "test-support")]

use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

use config::ConfigError;
use config::test_support::{ConfigService, TestEnv};
use contracts::{AppConfig, ConfigWarning, SCHEMA_VERSION, StorageMode, ThemeMode};
use tempfile::TempDir;

/// RAII guard applying a real Windows ACL deny ACE (`icacls <path> /deny *S-1-1-0:<perm>`)
/// and unconditionally removing it on drop so `TempDir` cleanup always succeeds even on panic.
#[cfg(windows)]
struct IcaclsDenyGuard {
    path: PathBuf,
}

#[cfg(windows)]
impl IcaclsDenyGuard {
    fn deny_write(dir: &Path) -> Self {
        Self::apply(dir, "*S-1-1-0:(W)")
    }

    fn deny_read(path: &Path) -> Self {
        Self::apply(path, "*S-1-1-0:(R)")
    }

    fn apply(path: &Path, grant: &str) -> Self {
        let output = Command::new("icacls")
            .arg(path)
            .arg("/deny")
            .arg(grant)
            .output()
            .expect("invoke icacls /deny");
        assert!(
            output.status.success(),
            "icacls /deny {} failed for {}: {}",
            grant,
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        Self {
            path: path.to_path_buf(),
        }
    }
}

#[cfg(windows)]
impl Drop for IcaclsDenyGuard {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.path)
            .arg("/remove:d")
            .arg("*S-1-1-0")
            .output();
    }
}

#[cfg(windows)]
#[test]
fn portable_read_only_dir_reads_existing_config_warns_never_falls_back_and_rejects_save() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(
        exe_dir.path().join("config.toml"),
        "theme = \"dark\"\nlocked = true\n",
    )
    .expect("seed portable config.toml");

    // Declared after `exe_dir` so Drop restores ACL before TempDir removes the directory.
    let _deny_write = IcaclsDenyGuard::deny_write(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("read-only portable dir with valid config.toml should still load");
    assert_eq!(outcome.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(outcome.warning, Some(ConfigWarning::PortableReadOnly));
    assert!(service.suppressed_warnings().is_empty());
    assert_eq!(outcome.config.theme, ThemeMode::Dark);
    assert!(outcome.config.locked);
    assert_eq!(service.logs_dir(), exe_dir.path().join("logs"));
    assert!(
        !app_data.path().join("DesktopWidgets").exists(),
        "read-only portable mode must never fall back to %APPDATA%"
    );

    let err = service
        .save(&AppConfig::default())
        .expect_err("save in read-only portable dir must fail with ReadOnlyPortable");
    assert!(
        matches!(err, ConfigError::ReadOnlyPortable(_)),
        "expected ConfigError::ReadOnlyPortable, got: {err:?}"
    );
    assert!(
        !app_data.path().join("DesktopWidgets").exists(),
        "failed save in read-only portable mode must never touch %APPDATA%"
    );
}

#[cfg(windows)]
#[test]
fn portable_read_only_dir_with_marker_and_no_config_returns_defaults_without_writing() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let _deny_write = IcaclsDenyGuard::deny_write(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("read-only portable dir with marker should return defaults");
    assert_eq!(outcome.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(outcome.warning, Some(ConfigWarning::PortableReadOnly));
    assert!(service.suppressed_warnings().is_empty());
    assert_eq!(outcome.config, AppConfig::default());
    assert!(!exe_dir.path().join("config.toml").exists());
    assert!(!app_data.path().join("DesktopWidgets").exists());

    let err = service
        .save(&AppConfig::default())
        .expect_err("save in read-only portable dir must fail");
    assert!(matches!(err, ConfigError::ReadOnlyPortable(_)));
}

#[test]
fn corrupt_toml_syntax_backs_up_to_bak_writes_defaults_and_warns() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let storage_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&storage_dir).expect("create storage dir");

    let broken_toml = b"theme = [unclosed\nlocked = true\n";
    fs::write(storage_dir.join("config.toml"), broken_toml).expect("write broken config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("corrupt TOML syntax should recover with backup and defaults");
    let expected_bak = storage_dir.join("config.toml.bak");
    assert_eq!(outcome.storage_mode, StorageMode::Standard);
    assert_eq!(outcome.config, AppConfig::default());
    assert_eq!(
        outcome.warning,
        Some(ConfigWarning::CorruptBackedUp {
            backup_path: expected_bak.display().to_string(),
        })
    );
    assert_eq!(
        fs::read(&expected_bak).expect("read config.toml.bak"),
        broken_toml
    );
    assert!(!storage_dir.join("config.toml.tmp").exists());

    // Newly written config.toml must now load cleanly with defaults and no warning.
    let reloaded = service
        .load_or_init()
        .expect("reloading rewritten default config should succeed");
    assert_eq!(reloaded.config, AppConfig::default());
    assert_eq!(reloaded.warning, None);
}

#[test]
fn corrupt_field_type_backs_up_overwriting_previous_bak_and_writes_defaults() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let storage_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&storage_dir).expect("create storage dir");

    // Seed a previous backup to verify single-file overwrite semantics.
    fs::write(storage_dir.join("config.toml.bak"), "stale previous backup")
        .expect("seed previous config.toml.bak");
    // Valid TOML syntax, valid `theme`, but invalid field type on `locked`.
    let bad_field_toml = b"theme = \"dark\"\nlocked = \"not_a_boolean\"\n";
    fs::write(storage_dir.join("config.toml"), bad_field_toml)
        .expect("write bad-field config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("field deserialization failure should mark whole file corrupt and recover");
    let expected_bak = storage_dir.join("config.toml.bak");
    assert_eq!(outcome.storage_mode, StorageMode::Standard);
    // Whole-file corruption: unaffected fields (`theme = "dark"`) are NOT kept.
    assert_eq!(outcome.config, AppConfig::default());
    assert_eq!(
        outcome.warning,
        Some(ConfigWarning::CorruptBackedUp {
            backup_path: expected_bak.display().to_string(),
        })
    );
    assert_eq!(
        fs::read(&expected_bak).expect("read overwritten config.toml.bak"),
        bad_field_toml
    );

    let reloaded = service
        .load_or_init()
        .expect("reloading rewritten default config should succeed");
    assert_eq!(reloaded.config, AppConfig::default());
    assert_eq!(reloaded.warning, None);
}

#[test]
fn corrupt_invalid_utf8_bytes_backs_up_and_recovers_with_defaults() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let storage_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&storage_dir).expect("create storage dir");

    let invalid_utf8: &[u8] = &[0xFF, 0xFE, 0x00, 0x80];
    fs::write(storage_dir.join("config.toml"), invalid_utf8)
        .expect("write invalid UTF-8 config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("invalid UTF-8 config.toml should be treated as corrupt and backed up");
    let expected_bak = storage_dir.join("config.toml.bak");
    assert_eq!(outcome.config, AppConfig::default());
    assert_eq!(
        outcome.warning,
        Some(ConfigWarning::CorruptBackedUp {
            backup_path: expected_bak.display().to_string(),
        })
    );
    assert_eq!(
        fs::read(&expected_bak).expect("read invalid UTF-8 backup"),
        invalid_utf8
    );
}

#[test]
fn newer_schema_version_returns_defaults_without_overwriting_and_first_save_backs_up() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let storage_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&storage_dir).expect("create storage dir");

    // Include a future-version enum variant to verify schema_version is checked
    // before v1 AppConfig deserialization (must NOT be misclassified as corrupt).
    let future_version = SCHEMA_VERSION + 1;
    let newer_schema_toml = format!(
        "schema_version = {future_version}\ntheme = \"v2_hologram\"\nlocked = true\n"
    );
    let config_path = storage_dir.join("config.toml");
    let bak_path = storage_dir.join("config.toml.bak");
    fs::write(&config_path, &newer_schema_toml).expect("write newer-schema config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("newer schema_version should return defaults with SchemaTooNew warning");
    assert_eq!(outcome.storage_mode, StorageMode::Standard);
    assert_eq!(outcome.config, AppConfig::default());
    assert_eq!(
        outcome.warning,
        Some(ConfigWarning::SchemaTooNew {
            found_version: future_version,
        })
    );
    // Original newer-schema file must remain untouched and no backup created yet.
    assert_eq!(
        fs::read_to_string(&config_path).expect("read untouched newer-schema config"),
        newer_schema_toml
    );
    assert!(!bak_path.exists());

    // First save must preserve the newer-schema file as config.toml.bak, then overwrite with v1.
    let first_saved = AppConfig {
        theme: ThemeMode::Dark,
        locked: true,
        ..AppConfig::default()
    };
    service
        .save(&first_saved)
        .expect("v1 save over newer schema must succeed after backing up");
    assert_eq!(
        fs::read_to_string(&bak_path).expect("read backed-up newer-schema config"),
        newer_schema_toml
    );

    let reloaded_first = service.load_or_init().expect("reload after first save");
    assert_eq!(reloaded_first.warning, None);
    assert_eq!(reloaded_first.config.schema_version, SCHEMA_VERSION);
    assert_eq!(reloaded_first.config.theme, ThemeMode::Dark);
    assert!(reloaded_first.config.locked);

    // Subsequent save operates on a v1 config and must NOT clobber the v2 backup.
    let second_saved = AppConfig {
        theme: ThemeMode::Light,
        locked: false,
        ..AppConfig::default()
    };
    service
        .save(&second_saved)
        .expect("second save should succeed");
    assert_eq!(
        fs::read_to_string(&bak_path).expect("v2 backup must remain intact after second save"),
        newer_schema_toml
    );

    let reloaded_second = service.load_or_init().expect("reload after second save");
    assert_eq!(reloaded_second.warning, None);
    assert_eq!(reloaded_second.config.theme, ThemeMode::Light);
    assert!(!reloaded_second.config.locked);
}

#[cfg(windows)]
#[test]
fn portable_read_only_with_newer_schema_prioritizes_portable_read_only_and_buffers_schema_warning() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let future_version = SCHEMA_VERSION + 3;
    let newer_schema_toml = format!("schema_version = {future_version}\ntheme = \"v4_neon\"\n");
    fs::write(exe_dir.path().join("config.toml"), &newer_schema_toml)
        .expect("seed newer-schema portable config.toml");

    let _deny_write = IcaclsDenyGuard::deny_write(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("read-only portable dir with newer schema should succeed with defaults");
    assert_eq!(outcome.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(outcome.config, AppConfig::default());
    assert_eq!(outcome.warning, Some(ConfigWarning::PortableReadOnly));
    assert_eq!(
        service.suppressed_warnings(),
        vec![ConfigWarning::SchemaTooNew {
            found_version: future_version,
        }]
    );
    assert_eq!(
        fs::read_to_string(exe_dir.path().join("config.toml"))
            .expect("read untouched newer-schema config"),
        newer_schema_toml
    );
    assert!(!exe_dir.path().join("config.toml.bak").exists());
    assert!(!app_data.path().join("DesktopWidgets").exists());
}

#[cfg(windows)]
#[test]
fn portable_read_only_with_corrupt_config_prioritizes_portable_read_only_and_buffers_corrupt_warning()
{
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let corrupt_toml = "theme = [broken\nlocked = \"wrong\"\n";
    fs::write(exe_dir.path().join("config.toml"), corrupt_toml)
        .expect("seed corrupt portable config.toml");

    let _deny_write = IcaclsDenyGuard::deny_write(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("read-only portable dir with corrupt config should succeed with defaults");
    assert_eq!(outcome.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(outcome.config, AppConfig::default());
    assert_eq!(outcome.warning, Some(ConfigWarning::PortableReadOnly));

    let suppressed = service.suppressed_warnings();
    assert_eq!(suppressed.len(), 1);
    assert!(
        matches!(suppressed[0], ConfigWarning::CorruptBackedUp { .. }),
        "expected suppressed CorruptBackedUp warning, got: {suppressed:?}"
    );
    assert_eq!(
        fs::read_to_string(exe_dir.path().join("config.toml"))
            .expect("read untouched corrupt config"),
        corrupt_toml
    );
    assert!(!exe_dir.path().join("config.toml.bak").exists());
    assert!(!app_data.path().join("DesktopWidgets").exists());
}

#[cfg(windows)]
#[test]
fn standard_mode_returns_io_error_when_storage_dir_cannot_be_created() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let _deny_write = IcaclsDenyGuard::deny_write(app_data.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let err = service
        .load_or_init()
        .expect_err("uncreatable Standard storage dir must return ConfigError::Io");
    assert!(
        matches!(err, ConfigError::Io(_)),
        "expected ConfigError::Io, got: {err:?}"
    );
}

#[cfg(windows)]
#[test]
fn standard_mode_returns_io_error_when_existing_config_is_unreadable() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let storage_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&storage_dir).expect("create storage dir");
    let config_path = storage_dir.join("config.toml");
    fs::write(&config_path, "locked = true\n").expect("seed config.toml");

    let _deny_read = IcaclsDenyGuard::deny_read(&config_path);

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let err = service
        .load_or_init()
        .expect_err("unreadable existing config.toml must return ConfigError::Io");
    assert!(
        matches!(err, ConfigError::Io(_)),
        "expected ConfigError::Io, got: {err:?}"
    );
}




