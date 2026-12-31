#![cfg(feature = "test-support")]

//! Black-box module acceptance tests for Module Spec #15 (`config`, `C-03@v1`),
//! derived from the Stage A Blind Verification Matrix across all four dimensions:
//! 1. Functional stories & edge boundaries
//! 2. Provided contract invariants (`C-03@v1`)
//! 3. Declared error modes (`ConfigError`)
//! 4. Consumed contract fault handling (`C-05@v1`)

use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::sync::{Arc, Mutex};

use config::ConfigError;
use config::test_support::{ConfigService, MemoryRegistry, RegistryStore, TestEnv};
use contracts::{
    AppConfig, AutostartStatus, ConfigWarning, DisplayAnchor, EdgeAnchor, LogLevel,
    MetricVisibility, MetricsSelection, OpacityPreset, RefreshInterval, SCHEMA_VERSION,
    StorageMode, ThemeMode, WindowLayer,
};
use tempfile::TempDir;

const RUN_SUBKEY: &str = "Run";
const STARTUP_APPROVED_SUBKEY: &str = r"Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "DesktopWidgets";

const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_LOG_BYTES: u64 = 6 * 1024 * 1024;

static ACCEPTANCE_LOG_LOCK: Mutex<()> = Mutex::new(());

fn lock_logging() -> std::sync::MutexGuard<'static, ()> {
    ACCEPTANCE_LOG_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(windows)]
struct DenyWriteGuard {
    dir: PathBuf,
}

#[cfg(windows)]
impl DenyWriteGuard {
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
impl Drop for DenyWriteGuard {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.dir)
            .arg("/remove:d")
            .arg("*S-1-1-0")
            .output();
    }
}

fn dir_entry_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir entries")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

// ============================================================================
// Dimension 1 & 2: Portable Isolation, Atomic Save Cleanliness & Pinning
// ============================================================================

#[test]
fn portable_config_toml_ignores_and_never_modifies_existing_appdata_config() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");

    let appdata_cfg_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&appdata_cfg_dir).expect("create appdata DesktopWidgets");
    let appdata_cfg_path = appdata_cfg_dir.join("config.toml");
    let appdata_original = "theme = \"light\"\nlocked = false\nopacity = \"alpha30\"\n";
    fs::write(&appdata_cfg_path, appdata_original).expect("seed appdata config.toml");

    fs::write(
        exe_dir.path().join("config.toml"),
        "theme = \"dark\"\nlocked = true\n",
    )
    .expect("seed portable config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let loaded = service
        .load_or_init()
        .expect("portable load_or_init should succeed");
    assert_eq!(loaded.storage_mode, StorageMode::Portable);
    assert_eq!(loaded.warning, None);
    assert_eq!(loaded.config.theme, ThemeMode::Dark);
    assert!(loaded.config.locked);
    assert_eq!(loaded.config.opacity, OpacityPreset::Alpha85);

    let updated = AppConfig {
        theme: ThemeMode::System,
        opacity: OpacityPreset::Opaque100,
        ..loaded.config
    };
    service.save(&updated).expect("save in portable mode");

    assert_eq!(
        fs::read_to_string(&appdata_cfg_path).expect("read appdata config.toml"),
        appdata_original,
        "portable mode must never read from or modify %APPDATA%\\DesktopWidgets\\config.toml"
    );

    let reloaded = service.load_or_init().expect("reload portable config");
    assert_eq!(reloaded.config, updated);
}

#[test]
fn portable_marker_ignores_and_never_modifies_existing_appdata_config() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");

    let appdata_cfg_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&appdata_cfg_dir).expect("create appdata DesktopWidgets");
    let appdata_cfg_path = appdata_cfg_dir.join("config.toml");
    let appdata_original = "theme = \"dark\"\nlocked = true\n";
    fs::write(&appdata_cfg_path, appdata_original).expect("seed appdata config.toml");

    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let loaded = service
        .load_or_init()
        .expect("portable marker load_or_init should succeed");
    assert_eq!(loaded.storage_mode, StorageMode::Portable);
    assert_eq!(loaded.warning, None);
    assert_eq!(loaded.config, AppConfig::default());

    let updated = AppConfig {
        theme: ThemeMode::Light,
        click_through: true,
        ..AppConfig::default()
    };
    service
        .save(&updated)
        .expect("save in portable marker mode");

    assert_eq!(
        fs::read_to_string(&appdata_cfg_path).expect("read appdata config.toml"),
        appdata_original,
        "portable marker mode must never mutate existing %APPDATA% config"
    );
    assert!(exe_dir.path().join("config.toml").is_file());
    assert_eq!(
        service
            .load_or_init()
            .expect("reload portable marker config")
            .config,
        updated
    );
}

#[cfg(windows)]
#[test]
fn portable_read_only_never_reads_or_writes_existing_appdata_config_or_logs() {
    let _log_guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");

    let appdata_cfg_dir = app_data.path().join("DesktopWidgets");
    let appdata_logs_dir = appdata_cfg_dir.join("logs");
    fs::create_dir_all(&appdata_logs_dir).expect("create appdata logs dir");
    let appdata_cfg_path = appdata_cfg_dir.join("config.toml");
    let appdata_original = "theme = \"dark\"\nlocked = true\n";
    fs::write(&appdata_cfg_path, appdata_original).expect("seed appdata config.toml");

    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");
    let _deny_write = DenyWriteGuard::apply(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let loaded = service
        .load_or_init()
        .expect("read-only portable load_or_init should succeed with defaults");
    assert_eq!(loaded.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(loaded.warning, Some(ConfigWarning::PortableReadOnly));
    assert_eq!(
        loaded.config,
        AppConfig::default(),
        "PortableReadOnly must NOT read %APPDATA% config"
    );

    let save_err = service
        .save(&AppConfig {
            theme: ThemeMode::Light,
            ..AppConfig::default()
        })
        .expect_err("save must fail with ReadOnlyPortable");
    assert!(matches!(save_err, ConfigError::ReadOnlyPortable(ref p) if !p.is_empty()));
    assert!(!save_err.to_string().is_empty());

    let handle = service
        .init_logging(Some(LogLevel::Trace), &loaded.config)
        .expect("init_logging in PortableReadOnly must not fail");
    log::error!(target: "acceptance::ro", "should-be-dropped-not-written-to-appdata");
    drop(handle);

    assert_eq!(
        fs::read_to_string(&appdata_cfg_path).expect("read appdata config.toml"),
        appdata_original
    );
    assert!(
        dir_entry_names(&appdata_logs_dir).is_empty(),
        "PortableReadOnly logging must never write into %APPDATA%\\DesktopWidgets\\logs"
    );
}

#[cfg(windows)]
#[test]
fn portable_read_only_with_existing_config_reads_portable_not_appdata_and_rejects_save() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");

    let appdata_cfg_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&appdata_cfg_dir).expect("create appdata DesktopWidgets");
    let appdata_cfg_path = appdata_cfg_dir.join("config.toml");
    let appdata_original = "theme = \"light\"\nlocked = false\n";
    fs::write(&appdata_cfg_path, appdata_original).expect("seed appdata config.toml");

    let portable_cfg_path = exe_dir.path().join("config.toml");
    let portable_original = "theme = \"dark\"\nlocked = true\nopacity = \"alpha50\"\n";
    fs::write(&portable_cfg_path, portable_original).expect("seed portable config.toml");

    let _deny_write = DenyWriteGuard::apply(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let loaded = service
        .load_or_init()
        .expect("PortableReadOnly with existing config should load portable settings");
    assert_eq!(loaded.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(loaded.warning, Some(ConfigWarning::PortableReadOnly));
    assert_eq!(loaded.config.theme, ThemeMode::Dark);
    assert!(loaded.config.locked);
    assert_eq!(loaded.config.opacity, OpacityPreset::Alpha50);

    let err = service
        .save(&AppConfig::default())
        .expect_err("save in PortableReadOnly must return ReadOnlyPortable");
    assert!(matches!(err, ConfigError::ReadOnlyPortable(_)));

    assert_eq!(
        fs::read_to_string(&portable_cfg_path).expect("portable config unchanged"),
        portable_original
    );
    assert_eq!(
        fs::read_to_string(&appdata_cfg_path).expect("appdata config unchanged"),
        appdata_original
    );
}

#[cfg(windows)]
#[test]
fn portable_read_only_init_logging_before_load_or_init_agrees_on_storage_mode() {
    let _log_guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");
    let _deny_write = DenyWriteGuard::apply(exe_dir.path());

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    // Call init_logging BEFORE load_or_init.
    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging first in PortableReadOnly must succeed");
    log::warn!(target: "acceptance::ro_first", "no-disk-write");
    drop(handle);

    assert_eq!(service.logs_dir(), exe_dir.path().join("logs"));
    assert!(!exe_dir.path().join("logs").exists());
    assert!(!app_data.path().join("DesktopWidgets").exists());

    let loaded = service
        .load_or_init()
        .expect("load_or_init after init_logging should agree on PortableReadOnly");
    assert_eq!(loaded.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(loaded.warning, Some(ConfigWarning::PortableReadOnly));
}

#[test]
fn repeated_saves_in_standard_and_portable_leave_no_stray_temp_files() {
    // Standard mode
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let storage_dir = app_data.path().join("DesktopWidgets");

        let themes = [
            ThemeMode::Dark,
            ThemeMode::Light,
            ThemeMode::System,
            ThemeMode::Dark,
            ThemeMode::Light,
        ];
        for (i, &theme) in themes.iter().enumerate() {
            let cfg = AppConfig {
                theme,
                locked: i % 2 == 0,
                ..AppConfig::default()
            };
            service.save(&cfg).expect("repeated standard save");
            assert_eq!(
                dir_entry_names(&storage_dir),
                vec!["config.toml"],
                "no stray temp files should remain after standard save #{i}"
            );
            assert_eq!(service.load_or_init().expect("reload standard").config, cfg);
        }
    }

    // Portable mode
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");
        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));

        for i in 0..5 {
            let cfg = AppConfig {
                click_through: i % 2 == 1,
                opacity: if i % 2 == 0 {
                    OpacityPreset::Alpha70
                } else {
                    OpacityPreset::Alpha30
                },
                ..AppConfig::default()
            };
            service.save(&cfg).expect("repeated portable save");
            assert_eq!(
                dir_entry_names(exe_dir.path()),
                vec!["config.toml", "portable"],
                "no stray temp files should remain after portable save #{i}"
            );
            assert_eq!(service.load_or_init().expect("reload portable").config, cfg);
        }
    }
}

// ============================================================================
// Dimension 3 & 4: SCHEMA_VERSION Boundaries, Corrupt Enums & I/O Error Modes
// ============================================================================

#[test]
fn schema_version_boundaries_zero_current_max_and_invalid_types() {
    // 1. schema_version = 0 (older/zero): must load deterministically without panicking.
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets");
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(
            dir.join("config.toml"),
            "schema_version = 0\nlocked = true\n",
        )
        .expect("write schema_version = 0");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let loaded = service
            .load_or_init()
            .expect("schema_version = 0 should not fail");
        assert_eq!(loaded.warning, None);
        assert!(loaded.config.locked);
    }

    // 2. schema_version = u32::MAX: SchemaTooNew, original file untouched, no .bak.
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets");
        fs::create_dir_all(&dir).expect("create dir");
        let raw = format!("schema_version = {}\ntheme = \"future\"\n", u32::MAX);
        let cfg_path = dir.join("config.toml");
        fs::write(&cfg_path, &raw).expect("write u32::MAX schema_version");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let loaded = service
            .load_or_init()
            .expect("u32::MAX schema_version should return defaults + SchemaTooNew");
        assert_eq!(loaded.config, AppConfig::default());
        assert_eq!(
            loaded.warning,
            Some(ConfigWarning::SchemaTooNew {
                found_version: u32::MAX,
            })
        );
        assert_eq!(fs::read_to_string(&cfg_path).expect("read untouched"), raw);
        assert!(!dir.join("config.toml.bak").exists());
    }

    // 3. Negative and wrong-type schema_version -> treated as corrupt & backed up.
    for bad_raw in ["schema_version = -1\n", "schema_version = \"2\"\n"] {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets");
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(dir.join("config.toml"), bad_raw).expect("write invalid schema_version");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let loaded = service
            .load_or_init()
            .expect("invalid schema_version type should recover as corrupt");
        assert_eq!(loaded.config, AppConfig::default());
        assert!(
            matches!(loaded.warning, Some(ConfigWarning::CorruptBackedUp { .. })),
            "expected CorruptBackedUp for {bad_raw:?}, got {:?}",
            loaded.warning
        );
        assert_eq!(
            fs::read_to_string(dir.join("config.toml.bak")).expect("read bak"),
            bad_raw
        );
    }

    // 4. ConfigError::SchemaTooNew Display contains the found version.
    let err = ConfigError::SchemaTooNew { found_version: 42 };
    assert!(
        err.to_string().contains("42"),
        "SchemaTooNew display should include found_version: {err}"
    );
}

#[test]
fn newer_schema_in_writable_portable_mode_preserves_file_until_explicit_save() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let future_toml = format!(
        "schema_version = {}\nunknown_v2_section = true\n",
        SCHEMA_VERSION + 1
    );
    let cfg_path = exe_dir.path().join("config.toml");
    let bak_path = exe_dir.path().join("config.toml.bak");
    fs::write(&cfg_path, &future_toml).expect("seed portable v2 config");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let loaded = service
        .load_or_init()
        .expect("portable v2 load_or_init should succeed with defaults");
    assert_eq!(loaded.storage_mode, StorageMode::Portable);
    assert_eq!(loaded.config, AppConfig::default());
    assert_eq!(
        loaded.warning,
        Some(ConfigWarning::SchemaTooNew {
            found_version: SCHEMA_VERSION + 1,
        })
    );
    assert_eq!(fs::read_to_string(&cfg_path).expect("read v2"), future_toml);
    assert!(!bak_path.exists());
    assert!(!app_data.path().join("DesktopWidgets").exists());

    let updated = AppConfig {
        refresh_interval: RefreshInterval::TwoSec,
        ..AppConfig::default()
    };
    service
        .save(&updated)
        .expect("explicit save in portable mode");
    assert_eq!(
        fs::read_to_string(&bak_path).expect("read bak"),
        future_toml
    );
    let reloaded = service.load_or_init().expect("reload after save");
    assert_eq!(reloaded.warning, None);
    assert_eq!(reloaded.config, updated);
}

#[test]
fn corrupt_invalid_enum_variants_backup_and_recover_defaults() {
    let cases = [
        "theme = \"neon\"\n",
        "opacity = \"alpha99\"\n",
        "refresh_interval = \"ten_sec\"\n",
        "window_layer = \"floating\"\n",
        "log_level = \"verbose\"\n",
    ];

    for bad_toml in cases {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets");
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(dir.join("config.toml"), bad_toml).expect("write invalid enum toml");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let loaded = service
            .load_or_init()
            .expect("invalid enum variant should back up and return defaults");
        assert_eq!(loaded.config, AppConfig::default());
        assert!(
            matches!(loaded.warning, Some(ConfigWarning::CorruptBackedUp { .. })),
            "expected CorruptBackedUp for {bad_toml:?}, got {:?}",
            loaded.warning
        );
        assert_eq!(
            fs::read_to_string(dir.join("config.toml.bak")).expect("read bak"),
            bad_toml
        );
    }
}

#[test]
fn io_error_when_config_toml_is_a_directory_or_storage_dir_is_a_file() {
    // Case A: %APPDATA%\DesktopWidgets\config.toml is a directory -> load_or_init and save fail with Io.
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets").join("config.toml");
        fs::create_dir_all(&dir).expect("create directory named config.toml");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));

        let load_err = service
            .load_or_init()
            .expect_err("config.toml directory must return ConfigError::Io");
        assert!(matches!(load_err, ConfigError::Io(ref m) if !m.is_empty()));

        let save_err = service
            .save(&AppConfig::default())
            .expect_err("saving over config.toml directory must return ConfigError::Io");
        assert!(matches!(save_err, ConfigError::Io(ref m) if !m.is_empty()));
    }

    // Case B: %APPDATA%\DesktopWidgets is a regular file -> load_or_init and save fail with Io.
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        fs::write(app_data.path().join("DesktopWidgets"), "blocking-file")
            .expect("create blocking file");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));

        let load_err = service
            .load_or_init()
            .expect_err("regular file blocking DesktopWidgets dir must fail with Io");
        assert!(matches!(load_err, ConfigError::Io(ref m) if !m.is_empty()));

        let save_err = service
            .save(&AppConfig::default())
            .expect_err("save with blocking file must fail with Io");
        assert!(matches!(save_err, ConfigError::Io(ref m) if !m.is_empty()));
    }
}

// ============================================================================
// Dimension 4: Full C-05@v1 Round-Trip & Deserialization Edge Values
// ============================================================================

#[test]
fn round_trip_every_c05_enum_variant_and_field_boundary() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let refresh_variants = [
        RefreshInterval::OneSec,
        RefreshInterval::TwoSec,
        RefreshInterval::FiveSec,
    ];
    let layer_variants = [WindowLayer::Desktop, WindowLayer::AlwaysOnTop];
    let theme_variants = [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light];
    let opacity_variants = [
        OpacityPreset::Opaque100,
        OpacityPreset::Alpha85,
        OpacityPreset::Alpha70,
        OpacityPreset::Alpha50,
        OpacityPreset::Alpha30,
    ];
    let log_level_variants = [
        None,
        Some(LogLevel::Error),
        Some(LogLevel::Warn),
        Some(LogLevel::Info),
        Some(LogLevel::Debug),
        Some(LogLevel::Trace),
    ];
    let anchor_variants = [
        EdgeAnchor::None,
        EdgeAnchor::Left,
        EdgeAnchor::Right,
        EdgeAnchor::Top,
        EdgeAnchor::Bottom,
        EdgeAnchor::TopLeft,
        EdgeAnchor::TopRight,
        EdgeAnchor::BottomLeft,
        EdgeAnchor::BottomRight,
    ];
    let visibility_cases = [
        MetricVisibility::default(),
        MetricVisibility {
            cpu: false,
            memory: false,
            gpu: false,
            disk: false,
            network: false,
        },
        MetricVisibility {
            cpu: false,
            memory: true,
            gpu: false,
            disk: true,
            network: false,
        },
    ];
    let lock_click_cases = [(false, false), (true, false), (false, true), (true, true)];
    let selection_cases = [
        MetricsSelection {
            gpu_id: None,
            nic_id: None,
        },
        MetricsSelection {
            gpu_id: Some(String::new()),
            nic_id: Some(String::new()),
        },
        MetricsSelection {
            gpu_id: Some(r"PCI\VEN_10DE&DEV_2684\显卡_0".into()),
            nic_id: Some("{A1B2C3D4-E5F6-7890-ABCD-EF0123456789}".into()),
        },
    ];

    // Cover every variant across 9 iterations (max variant count is EdgeAnchor = 9).
    for i in 0..anchor_variants.len() {
        let (locked, click_through) = lock_click_cases[i % lock_click_cases.len()];
        let display_anchor = if i == 0 {
            None
        } else {
            Some(DisplayAnchor {
                monitor_device_path: if i == 1 {
                    String::new()
                } else {
                    format!(r"\\?\DISPLAY#MON{i}#5&1234&0&UID{i}")
                },
                is_primary: i % 2 == 0,
                offset_x_dip: if i % 2 == 0 { -1920.5 } else { 0.0 },
                offset_y_dip: if i % 3 == 0 { 1080.25 } else { -24.0 },
                anchor: anchor_variants[i],
            })
        };

        let cfg = AppConfig {
            schema_version: SCHEMA_VERSION,
            refresh_interval: refresh_variants[i % refresh_variants.len()],
            visible_metrics: visibility_cases[i % visibility_cases.len()].clone(),
            selection: selection_cases[i % selection_cases.len()].clone(),
            window_layer: layer_variants[i % layer_variants.len()],
            locked,
            click_through,
            theme: theme_variants[i % theme_variants.len()],
            opacity: opacity_variants[i % opacity_variants.len()],
            display_anchor,
            log_level: log_level_variants[i % log_level_variants.len()],
        };

        service
            .save(&cfg)
            .unwrap_or_else(|e| panic!("save iteration {i} failed: {e}"));
        let reloaded = service
            .load_or_init()
            .unwrap_or_else(|e| panic!("load iteration {i} failed: {e}"));
        assert_eq!(reloaded.warning, None, "iteration {i}");
        assert_eq!(reloaded.config, cfg, "round-trip mismatch at iteration {i}");
    }

    // Explicitly verify EdgeAnchor::None inside Some(DisplayAnchor) as well.
    let anchor_none_cfg = AppConfig {
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#PRIMARY#0".into(),
            is_primary: true,
            offset_x_dip: 16.0,
            offset_y_dip: 16.0,
            anchor: EdgeAnchor::None,
        }),
        ..AppConfig::default()
    };
    service
        .save(&anchor_none_cfg)
        .expect("save EdgeAnchor::None");
    assert_eq!(
        service
            .load_or_init()
            .expect("reload EdgeAnchor::None")
            .config,
        anchor_none_cfg
    );
}

#[test]
fn empty_config_toml_and_partial_display_anchor_default_cleanly() {
    // Empty file -> all defaults, no warning.
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets");
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(dir.join("config.toml"), "").expect("write empty config.toml");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let loaded = service
            .load_or_init()
            .expect("empty config.toml should load defaults");
        assert_eq!(loaded.warning, None);
        assert_eq!(loaded.config, AppConfig::default());
    }

    // Partial [display_anchor] with unknown nested key -> defaults remaining anchor fields.
    {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let dir = app_data.path().join("DesktopWidgets");
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(
            dir.join("config.toml"),
            "[display_anchor]\nmonitor_device_path = '\\\\?\\DISPLAY#TEST#1'\nfuture_anchor_key = 99\n",
        )
        .expect("write partial display_anchor");

        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let loaded = service
            .load_or_init()
            .expect("partial display_anchor should load cleanly");
        assert_eq!(loaded.warning, None);
        assert_eq!(
            loaded.config.display_anchor,
            Some(DisplayAnchor {
                monitor_device_path: r"\\?\DISPLAY#TEST#1".into(),
                is_primary: false,
                offset_x_dip: 0.0,
                offset_y_dip: 0.0,
                anchor: EdgeAnchor::None,
            })
        );
    }
}

#[test]
fn special_toml_floats_in_display_anchor_do_not_panic() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&dir).expect("create dir");
    fs::write(
        dir.join("config.toml"),
        "[display_anchor]\nmonitor_device_path = 'mon1'\noffset_x_dip = nan\noffset_y_dip = inf\n",
    )
    .expect("write nan/inf floats");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    // Must not panic; either loads cleanly or recovers gracefully.
    let loaded = service
        .load_or_init()
        .expect("special TOML floats must not fail with hard error");
    assert_eq!(loaded.storage_mode, StorageMode::Standard);
}

// ============================================================================
// Dimension 1, 2 & 3: Autostart Edge Boundaries & Single Source of Truth
// ============================================================================

#[test]
fn autostart_edge_bytes_run_type_mismatch_and_external_single_source_of_truth() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let reg = Arc::new(MemoryRegistry::new());
    let service = ConfigService::with_env(TestEnv::with_registry(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    // Initialize config.toml and snapshot its bytes to verify autostart never touches it.
    service.load_or_init().expect("init config");
    let cfg_path = app_data.path().join("DesktopWidgets").join("config.toml");
    let cfg_before = fs::read(&cfg_path).expect("read config.toml");

    // Idempotent disable when already disabled.
    assert_eq!(
        service.sync_autostart(false).expect("idempotent disable"),
        AutostartStatus::Disabled
    );

    // Enable twice idempotently.
    assert_eq!(
        service.sync_autostart(true).expect("enable 1"),
        AutostartStatus::Enabled
    );
    assert_eq!(
        service.sync_autostart(true).expect("enable 2"),
        AutostartStatus::Enabled
    );

    // StartupApproved with 0x01 (odd) -> DisabledBySystem.
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        vec![0x01, 0x00, 0x00, 0x00],
    );
    assert_eq!(
        service.query_autostart().expect("0x01 disabled"),
        AutostartStatus::DisabledBySystem
    );

    // StartupApproved with empty binary slice -> must not panic (no odd disabled byte -> Enabled).
    reg.set_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME, vec![]);
    assert_eq!(
        service
            .query_autostart()
            .expect("empty binary StartupApproved"),
        AutostartStatus::Enabled
    );

    // Wrong type (REG_BINARY instead of REG_SZ) on Run\DesktopWidgets -> ConfigError::Registry.
    reg.set_binary(RUN_SUBKEY, VALUE_NAME, vec![0xDE, 0xAD, 0xBE, 0xEF]);
    let query_err = service
        .query_autostart()
        .expect_err("binary Run value must return ConfigError::Registry");
    assert!(matches!(query_err, ConfigError::Registry(ref m) if !m.is_empty()));

    let reconcile_err = service
        .reconcile_autostart_on_startup()
        .expect_err("reconcile with binary Run value must return ConfigError::Registry");
    assert!(matches!(reconcile_err, ConfigError::Registry(ref m) if !m.is_empty()));

    // config.toml remained untouched across all autostart operations.
    assert_eq!(
        fs::read(&cfg_path).expect("read config.toml after"),
        cfg_before
    );
}

#[test]
fn reconcile_when_run_already_matches_current_exe_case_insensitively_is_noop() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let current_exe = exe_dir.path().join("DesktopWidgets.exe");
    fs::write(&current_exe, b"current-binary").expect("create current exe");

    let upper_cmd = format!("\"{}\"", current_exe.display().to_string().to_uppercase());
    let reg = Arc::new(MemoryRegistry::new());
    reg.set_string(RUN_SUBKEY, VALUE_NAME, &upper_cmd)
        .expect("seed case-variant Run value");

    let service = ConfigService::with_env(TestEnv::with_registry(
        current_exe,
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    let status = service
        .reconcile_autostart_on_startup()
        .expect("reconcile matching current exe");
    assert_eq!(status, AutostartStatus::Enabled);
    assert_eq!(
        reg.get_string(RUN_SUBKEY, VALUE_NAME).expect("read Run"),
        Some(upper_cmd),
        "reconcile must not unnecessarily rewrite matching existing exe path"
    );
}

// ============================================================================
// Dimension 1 & 3: Logging All Levels, Portable Rotation & Redaction
// ============================================================================

#[test]
fn log_level_all_five_variants_via_config_and_cli_override() {
    let _guard = lock_logging();

    let cases = [
        (None, Some(LogLevel::Error), 1usize, "ERROR"),
        (None, Some(LogLevel::Warn), 2usize, "WARN"),
        (None, Some(LogLevel::Info), 3usize, "INFO"),
        (None, Some(LogLevel::Debug), 4usize, "DEBUG"),
        (None, Some(LogLevel::Trace), 5usize, "TRACE"),
        (
            Some(LogLevel::Debug),
            Some(LogLevel::Trace),
            4usize,
            "DEBUG",
        ),
        (Some(LogLevel::Warn), Some(LogLevel::Debug), 2usize, "WARN"),
        (Some(LogLevel::Info), Some(LogLevel::Error), 3usize, "INFO"),
    ];

    for (cli, cfg_lvl, expected_emitted, expected_label) in cases {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));
        let cfg = AppConfig {
            log_level: cfg_lvl,
            ..AppConfig::default()
        };

        let handle = service
            .init_logging(cli, &cfg)
            .expect("init_logging for level matrix");
        log::error!(target: "lvl_matrix", "m-error");
        log::warn!(target: "lvl_matrix", "m-warn");
        log::info!(target: "lvl_matrix", "m-info");
        log::debug!(target: "lvl_matrix", "m-debug");
        log::trace!(target: "lvl_matrix", "m-trace");
        drop(handle);

        let content =
            fs::read_to_string(service.logs_dir().join("desktop-widgets.log")).expect("read log");
        let header = content.lines().next().expect("header line");
        assert!(
            header.contains(expected_label),
            "expected {expected_label} in header for cli={cli:?}, cfg={cfg_lvl:?}: {header}"
        );

        let markers = ["m-error", "m-warn", "m-info", "m-debug", "m-trace"];
        for (idx, marker) in markers.iter().enumerate() {
            let should_exist = idx < expected_emitted;
            assert_eq!(
                content.contains(marker),
                should_exist,
                "marker {marker} visibility mismatch for cli={cli:?}, cfg={cfg_lvl:?}:\n{content}"
            );
        }
    }
}

#[test]
fn portable_mode_rolling_rotation_respects_2mb_x_3_cap_and_never_touches_appdata() {
    let _guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging in portable mode");

    let payload = "P".repeat(4000);
    for seq in 0..1750usize {
        log::warn!(target: "portable_roll", "seq={seq:04} {payload}");
    }
    drop(handle);

    let logs_dir = exe_dir.path().join("logs");
    assert_eq!(service.logs_dir(), logs_dir);
    assert!(!app_data.path().join("DesktopWidgets").exists());

    let mut total_bytes = 0u64;
    let mut count = 0usize;
    for entry in fs::read_dir(&logs_dir).expect("read portable logs dir") {
        let entry = entry.expect("entry");
        let size = entry.metadata().expect("metadata").len();
        assert!(size <= MAX_LOG_FILE_BYTES, "file exceeded 2 MB: {size}");
        total_bytes += size;
        count += 1;
    }
    assert!(count <= 3, "expected <= 3 files, got {count}");
    assert!(
        total_bytes <= MAX_TOTAL_LOG_BYTES,
        "total portable log size exceeded 6 MB: {total_bytes}"
    );
}

#[test]
fn pre_existing_archives_roll_cleanly_on_windows_preserving_order_and_cap() {
    let _guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let logs_dir = service.logs_dir();
    fs::create_dir_all(&logs_dir).expect("create logs dir");

    // Seed active log near 2 MB plus existing .1 and .2 archives.
    let active_seed = format!(
        "OLD_ACTIVE_MARKER\n{}",
        "A".repeat((MAX_LOG_FILE_BYTES as usize) - 32)
    );
    fs::write(logs_dir.join("desktop-widgets.log"), &active_seed).expect("seed active log");
    fs::write(logs_dir.join("desktop-widgets.log.1"), "OLD_ARCHIVE_1\n").expect("seed .1");
    fs::write(logs_dir.join("desktop-widgets.log.2"), "OLD_ARCHIVE_2\n").expect("seed .2");

    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging must rotate over pre-existing .1 and .2 on Windows");
    log::warn!(target: "acceptance::roll_preexisting", "NEW_ACTIVE_MARKER");
    drop(handle);

    assert_eq!(
        dir_entry_names(&logs_dir),
        vec![
            "desktop-widgets.log",
            "desktop-widgets.log.1",
            "desktop-widgets.log.2"
        ]
    );

    let active = fs::read_to_string(logs_dir.join("desktop-widgets.log")).expect("read active");
    let arch1 = fs::read_to_string(logs_dir.join("desktop-widgets.log.1")).expect("read .1");
    let arch2 = fs::read_to_string(logs_dir.join("desktop-widgets.log.2")).expect("read .2");

    assert!(active.contains("NEW_ACTIVE_MARKER"));
    assert!(arch1.starts_with("OLD_ACTIVE_MARKER"));
    assert_eq!(arch2, "OLD_ARCHIVE_1\n");
    assert!(!arch2.contains("OLD_ARCHIVE_2"));

    let mut total = 0u64;
    for name in [
        "desktop-widgets.log",
        "desktop-widgets.log.1",
        "desktop-widgets.log.2",
    ] {
        let size = fs::metadata(logs_dir.join(name)).expect("meta").len();
        assert!(size <= MAX_LOG_FILE_BYTES, "{name} exceeded 2 MB: {size}");
        total += size;
    }
    assert!(total <= MAX_TOTAL_LOG_BYTES, "total exceeded 6 MB: {total}");
}

#[test]
fn log_redaction_strips_mac_guid_and_user_profile_while_preserving_diagnostics() {
    let _guard = lock_logging();

    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let handle = service
        .init_logging(Some(LogLevel::Warn), &AppConfig::default())
        .expect("init_logging for hardware identifier redaction");

    log::warn!(
        target: "acceptance::redact",
        "mac1=DE:AD:BE:EF:01:23 mac2=de-ad-be-ef-45-67 uuid1=12345678-1234-5678-9abc-def012345678 uuid2={{AABBCCDD-EEFF-0011-2233-445566778899}} path=C:\\Users\\SecretUser\\Desktop\\widget.exe diag=cpu:42.5% code=0x80070005"
    );
    drop(handle);

    let content = fs::read_to_string(service.logs_dir().join("desktop-widgets.log"))
        .expect("read redacted log");

    for secret in [
        "DE:AD:BE:EF:01:23",
        "de-ad-be-ef-45-67",
        "12345678-1234-5678-9abc-def012345678",
        "AABBCCDD-EEFF-0011-2233-445566778899",
        "SecretUser",
    ] {
        assert!(
            !content.contains(secret),
            "secret {secret} leaked:\n{content}"
        );
    }

    assert!(
        content.contains(r"%USERPROFILE%\Desktop\widget.exe"),
        "expected %USERPROFILE% rewrite:\n{content}"
    );
    assert!(
        content.contains("diag=cpu:42.5% code=0x80070005"),
        "non-sensitive diagnostic payload should remain intact:\n{content}"
    );
}
