#![cfg(feature = "test-support")]

use std::fs;
use std::path::PathBuf;

use config::test_support::{ConfigEnv, ConfigService, SystemEnv, TestEnv};
use contracts::{
    AppConfig, DisplayAnchor, EdgeAnchor, LogLevel, MetricVisibility, MetricsSelection,
    OpacityPreset, RefreshInterval, SCHEMA_VERSION, StorageMode, ThemeMode, WindowLayer,
};
use tempfile::TempDir;

#[test]
fn standard_mode_uses_roaming_app_data_desktop_widgets_and_matching_logs_dir() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let expected_dir = app_data.path().join("DesktopWidgets");
    assert_eq!(service.logs_dir(), expected_dir.join("logs"));

    let outcome = service
        .load_or_init()
        .expect("standard mode load_or_init should succeed");
    assert_eq!(outcome.storage_mode, StorageMode::Standard);
    assert_eq!(outcome.warning, None);
    assert_eq!(outcome.config, AppConfig::default());
    assert!(expected_dir.join("config.toml").is_file());
    assert!(!exe_dir.path().join("config.toml").exists());
}

#[test]
fn portable_mode_triggered_by_existing_config_toml_in_exe_dir() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("config.toml"), "locked = true\n")
        .expect("seed portable config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    assert_eq!(service.logs_dir(), exe_dir.path().join("logs"));

    let outcome = service
        .load_or_init()
        .expect("portable mode load_or_init should succeed");
    assert_eq!(outcome.storage_mode, StorageMode::Portable);
    assert_eq!(outcome.warning, None);
    assert!(outcome.config.locked);
    assert!(!app_data.path().join("DesktopWidgets").exists());
}

#[test]
fn portable_mode_triggered_by_portable_marker_file_in_exe_dir() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    assert_eq!(service.logs_dir(), exe_dir.path().join("logs"));

    let outcome = service
        .load_or_init()
        .expect("portable marker load_or_init should succeed");
    assert_eq!(outcome.storage_mode, StorageMode::Portable);
    assert_eq!(outcome.warning, None);
    assert_eq!(outcome.config, AppConfig::default());
    assert!(exe_dir.path().join("config.toml").is_file());
    assert!(!app_data.path().join("DesktopWidgets").exists());
}

#[test]
fn storage_location_is_resolved_once_and_pinned_for_service_lifetime() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    // First call resolves Standard mode and pins it.
    let expected_standard_dir = app_data.path().join("DesktopWidgets");
    assert_eq!(service.logs_dir(), expected_standard_dir.join("logs"));

    // Creating a portable marker later must NOT switch Storage Location mid-process.
    fs::write(exe_dir.path().join("portable"), "").expect("create portable marker late");

    let outcome = service
        .load_or_init()
        .expect("load_or_init should keep pinned standard location");
    assert_eq!(outcome.storage_mode, StorageMode::Standard);
    assert!(expected_standard_dir.join("config.toml").is_file());
    assert!(!exe_dir.path().join("config.toml").exists());
    assert_eq!(service.logs_dir(), expected_standard_dir.join("logs"));
}

#[test]
fn save_and_load_or_init_round_trip_all_fields_and_stamp_schema_version() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let custom = AppConfig {
        schema_version: 99,
        refresh_interval: RefreshInterval::FiveSec,
        visible_metrics: MetricVisibility {
            cpu: true,
            memory: false,
            gpu: true,
            disk: false,
            network: true,
        },
        selection: MetricsSelection {
            gpu_id: Some("luid:0x00001234".into()),
            nic_id: Some("nic-eth0".into()),
        },
        window_layer: WindowLayer::AlwaysOnTop,
        locked: true,
        click_through: true,
        theme: ThemeMode::Dark,
        opacity: OpacityPreset::Alpha50,
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#DELA001#5&12345678&0&UID256".into(),
            is_primary: false,
            offset_x_dip: 128.5,
            offset_y_dip: -16.0,
            anchor: EdgeAnchor::TopRight,
        }),
        log_level: Some(LogLevel::Debug),
    };

    service.save(&custom).expect("save custom config");

    let storage_dir = app_data.path().join("DesktopWidgets");
    assert_eq!(service.logs_dir(), storage_dir.join("logs"));
    assert!(storage_dir.join("config.toml").is_file());
    assert!(!storage_dir.join("config.toml.tmp").exists());

    let loaded = service.load_or_init().expect("reload saved config");
    assert_eq!(loaded.storage_mode, StorageMode::Standard);
    assert_eq!(loaded.warning, None);

    let mut expected = custom;
    expected.schema_version = SCHEMA_VERSION;
    assert_eq!(loaded.config, expected);
}

#[test]
fn load_fills_missing_fields_with_defaults_and_ignores_unknown_fields() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let config_dir = app_data.path().join("DesktopWidgets");
    fs::create_dir_all(&config_dir).expect("create config dir");

    let partial_toml = r#"
theme = "light"
future_top_level_flag = true
future_number = 42

[visible_metrics]
gpu = false
future_metric = true

[selection]
gpu_id = "gpu-0"
future_selector = "ignored"

[unknown_section]
key = "value"
"#;
    fs::write(config_dir.join("config.toml"), partial_toml).expect("write partial config.toml");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("partial config with unknown fields should load cleanly");
    assert_eq!(outcome.storage_mode, StorageMode::Standard);
    assert_eq!(outcome.warning, None);

    let defaults = AppConfig::default();
    assert_eq!(outcome.config.schema_version, SCHEMA_VERSION);
    assert_eq!(outcome.config.theme, ThemeMode::Light);
    assert_eq!(outcome.config.refresh_interval, defaults.refresh_interval);
    assert_eq!(outcome.config.window_layer, defaults.window_layer);
    assert_eq!(outcome.config.opacity, defaults.opacity);
    assert!(!outcome.config.locked);
    assert!(!outcome.config.click_through);
    assert!(outcome.config.visible_metrics.cpu);
    assert!(outcome.config.visible_metrics.memory);
    assert!(!outcome.config.visible_metrics.gpu);
    assert!(outcome.config.visible_metrics.disk);
    assert!(outcome.config.visible_metrics.network);
    assert_eq!(outcome.config.selection.gpu_id.as_deref(), Some("gpu-0"));
    assert_eq!(outcome.config.selection.nic_id, None);
    assert_eq!(outcome.config.display_anchor, None);
    assert_eq!(outcome.config.log_level, None);
}

#[test]
fn load_or_init_cleans_up_stale_tmp_file_in_storage_location() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");
    fs::write(exe_dir.path().join("config.toml.tmp"), "half written...")
        .expect("seed stale tmp file");

    let service = ConfigService::with_env(TestEnv::new(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
    ));

    let outcome = service
        .load_or_init()
        .expect("load_or_init should clean stale tmp and initialize defaults");
    assert_eq!(outcome.storage_mode, StorageMode::Portable);
    assert_eq!(outcome.config, AppConfig::default());
    assert!(!exe_dir.path().join("config.toml.tmp").exists());
    assert!(exe_dir.path().join("config.toml").is_file());

    // Also verify stale .tmp is removed when a valid config.toml already exists.
    fs::write(exe_dir.path().join("config.toml.tmp"), "leftover").expect("seed second stale tmp");
    let reloaded = service
        .load_or_init()
        .expect("load_or_init should clean stale tmp alongside existing config");
    assert_eq!(reloaded.config, AppConfig::default());
    assert!(!exe_dir.path().join("config.toml.tmp").exists());
}

#[test]
fn system_env_resolves_real_exe_and_roaming_app_data() {
    let env = SystemEnv::new();
    let exe = env.current_exe().expect("current_exe should succeed");
    assert!(exe.is_absolute());
    assert!(exe.is_file());

    let app_data = env
        .roaming_app_data_dir()
        .expect("SHGetKnownFolderPath(FOLDERID_RoamingAppData) should succeed");
    assert!(app_data.is_absolute());
    assert!(app_data.is_dir());

    // Ensure PathBuf consistency on Windows (`Roaming` directory exists).
    assert_ne!(app_data, PathBuf::new());
}

#[cfg(windows)]
mod windows_atomicity {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use config::ConfigError;
    use config::test_support::{ConfigService, TestEnv};
    use contracts::{AppConfig, ThemeMode};
    use tempfile::TempDir;

    #[test]
    fn save_retries_transient_sharing_violation_and_succeeds() {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));

        service.load_or_init().expect("init default config");
        let config_path = app_data.path().join("DesktopWidgets").join("config.toml");

        // Hold an exclusive lock (share_mode = 0) briefly so the first rename hits
        // a Windows sharing conflict, then release before the 3 x 50ms retries expire.
        let (locked_tx, locked_rx) = mpsc::channel();
        let lock_path = config_path.clone();
        let holder = thread::spawn(move || {
            let file = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&lock_path)
                .expect("open config.toml exclusively");
            locked_tx.send(()).expect("signal lock acquired");
            thread::sleep(Duration::from_millis(70));
            drop(file);
        });

        locked_rx.recv().expect("wait for exclusive lock");

        let updated = AppConfig {
            theme: ThemeMode::Dark,
            ..AppConfig::default()
        };
        service
            .save(&updated)
            .expect("save should recover after transient sharing violation");
        holder.join().expect("lock holder thread finished");

        assert!(!app_data.path().join("DesktopWidgets").join("config.toml.tmp").exists());
        let reloaded = service.load_or_init().expect("reload after retry save");
        assert_eq!(reloaded.config.theme, ThemeMode::Dark);
    }

    #[test]
    fn save_leaves_existing_config_intact_and_cleans_tmp_when_lock_persists() {
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let service = ConfigService::with_env(TestEnv::new(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
        ));

        let initial = AppConfig {
            theme: ThemeMode::Light,
            locked: true,
            ..AppConfig::default()
        };
        service.save(&initial).expect("write initial config");

        let config_dir = app_data.path().join("DesktopWidgets");
        let config_path = config_dir.join("config.toml");
        let original_bytes = fs::read(&config_path).expect("read original bytes");

        // Hold an exclusive lock for the entire duration of save().
        let _exclusive = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&config_path)
            .expect("open config.toml exclusively");

        let updated = AppConfig {
            theme: ThemeMode::Dark,
            locked: false,
            ..AppConfig::default()
        };
        let err = service
            .save(&updated)
            .expect_err("save must fail when target remains exclusively locked");
        assert!(matches!(err, ConfigError::Io(_)));

        drop(_exclusive);

        // Original config.toml must remain intact (no partial write) and .tmp cleaned up.
        assert_eq!(
            fs::read(&config_path).expect("read config after failed save"),
            original_bytes
        );
        assert!(!config_dir.join("config.toml.tmp").exists());
    }
}
