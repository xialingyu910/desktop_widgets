#![cfg(feature = "test-support")]

use std::fs;
use std::sync::Arc;

use config::ConfigError;
use config::test_support::{ConfigService, MemoryRegistry, RegistryStore, TestEnv};
use contracts::{AppConfig, AutostartStatus};
use tempfile::TempDir;

const RUN_SUBKEY: &str = "Run";
const STARTUP_APPROVED_SUBKEY: &str = r"Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "DesktopWidgets";

fn approved_enabled_bytes() -> Vec<u8> {
    vec![
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]
}

fn approved_disabled_bytes() -> Vec<u8> {
    vec![
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]
}

#[test]
fn query_autostart_maps_run_and_startup_approved_states_by_value_name_only() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let reg = Arc::new(MemoryRegistry::new());
    let service = ConfigService::with_env(TestEnv::with_registry(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    // 1. Run value absent -> Disabled.
    assert_eq!(
        service.query_autostart().expect("query empty registry"),
        AutostartStatus::Disabled
    );

    // Even if StartupApproved has a disabled marker, missing Run value still maps to Disabled.
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_disabled_bytes(),
    );
    assert_eq!(
        service
            .query_autostart()
            .expect("query without Run but with StartupApproved"),
        AutostartStatus::Disabled
    );

    // 2. Run value present (arbitrary non-matching path) + StartupApproved disabled (LSB=1) -> DisabledBySystem.
    reg.set_string(RUN_SUBKEY, VALUE_NAME, r#""C:\Elsewhere\other-copy.exe""#)
        .expect("seed Run value");
    assert_eq!(
        service
            .query_autostart()
            .expect("query with disabled StartupApproved"),
        AutostartStatus::DisabledBySystem
    );

    // Odd first byte other than 0x03 (e.g., 0x07) also has LSB=1 -> DisabledBySystem.
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        vec![0x07, 0x00, 0x00, 0x00],
    );
    assert_eq!(
        service
            .query_autostart()
            .expect("query with odd first byte StartupApproved"),
        AutostartStatus::DisabledBySystem
    );

    // 3. StartupApproved with LSB=0 (e.g., 0x02 or 0x06) -> Enabled.
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_enabled_bytes(),
    );
    assert_eq!(
        service
            .query_autostart()
            .expect("query with enabled StartupApproved"),
        AutostartStatus::Enabled
    );

    reg.set_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME, vec![0x06, 0x00]);
    assert_eq!(
        service
            .query_autostart()
            .expect("query with 0x06 StartupApproved"),
        AutostartStatus::Enabled
    );

    // 4. StartupApproved absent while Run value present -> Enabled.
    reg.delete_value(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
        .expect("clear StartupApproved");
    assert_eq!(
        service.query_autostart().expect("query with Run only"),
        AutostartStatus::Enabled
    );
}

#[test]
fn sync_autostart_enables_with_quoted_exe_path_clears_disabled_flag_and_disables_both_values() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let exe_path = exe_dir
        .path()
        .join("Desktop Widgets")
        .join("desktop-widgets.exe");
    let reg = Arc::new(MemoryRegistry::new());
    let service = ConfigService::with_env(TestEnv::with_registry(
        exe_path.clone(),
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    // Seed a system-disabled state pointing to an old binary.
    reg.set_string(
        RUN_SUBKEY,
        VALUE_NAME,
        r#""C:\Old\desktop-widgets.exe" --flag"#,
    )
    .expect("seed stale Run value");
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_disabled_bytes(),
    );
    assert_eq!(
        service
            .query_autostart()
            .expect("query seeded disabled state"),
        AutostartStatus::DisabledBySystem
    );

    // sync_autostart(true) writes quoted current exe path (no args) and removes StartupApproved.
    let status = service
        .sync_autostart(true)
        .expect("sync_autostart(true) should succeed");
    assert_eq!(status, AutostartStatus::Enabled);
    assert_eq!(
        service.query_autostart().expect("query after enable"),
        AutostartStatus::Enabled
    );
    assert_eq!(
        reg.get_string(RUN_SUBKEY, VALUE_NAME).expect("read Run"),
        Some(format!("\"{}\"", exe_path.display()))
    );
    assert_eq!(
        reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
            .expect("read StartupApproved"),
        None
    );

    // Seed StartupApproved again to confirm sync_autostart(false) removes both values.
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_disabled_bytes(),
    );
    let status = service
        .sync_autostart(false)
        .expect("sync_autostart(false) should succeed");
    assert_eq!(status, AutostartStatus::Disabled);
    assert_eq!(
        service.query_autostart().expect("query after disable"),
        AutostartStatus::Disabled
    );
    assert_eq!(
        reg.get_string(RUN_SUBKEY, VALUE_NAME)
            .expect("read Run after disable"),
        None
    );
    assert_eq!(
        reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
            .expect("read StartupApproved after disable"),
        None
    );
}

#[test]
fn reconcile_does_nothing_when_run_value_is_absent() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let reg = Arc::new(MemoryRegistry::new());
    reg.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_disabled_bytes(),
    );

    let service = ConfigService::with_env(TestEnv::with_registry(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    let status = service
        .reconcile_autostart_on_startup()
        .expect("reconcile with absent Run value");
    assert_eq!(status, AutostartStatus::Disabled);
    assert_eq!(
        reg.get_string(RUN_SUBKEY, VALUE_NAME).expect("read Run"),
        None
    );
    assert_eq!(
        reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
            .expect("read StartupApproved"),
        Some(approved_disabled_bytes())
    );
}

#[test]
fn reconcile_updates_run_value_when_recorded_target_file_no_longer_exists() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let current_exe = exe_dir
        .path()
        .join("New Folder")
        .join("desktop-widgets.exe");
    let expected_cmd = format!("\"{}\"", current_exe.display());

    let missing_simple = exe_dir.path().join("missing.exe");
    let missing_spaced = exe_dir.path().join("Old Folder").join("missing.exe");

    let stale_commands = [
        format!("\"{}\"", missing_spaced.display()),
        format!("\"{}\" --log-level debug", missing_spaced.display()),
        missing_simple.display().to_string(),
        format!("{} --minimized", missing_simple.display()),
        missing_spaced.display().to_string(),
        format!("{} --minimized", missing_spaced.display()),
        String::new(),
    ];

    for stale in stale_commands {
        let reg = Arc::new(MemoryRegistry::new());
        reg.set_string(RUN_SUBKEY, VALUE_NAME, &stale)
            .expect("seed stale Run value");

        let service = ConfigService::with_env(TestEnv::with_registry(
            current_exe.clone(),
            app_data.path().to_path_buf(),
            Arc::clone(&reg),
        ));

        let status = service
            .reconcile_autostart_on_startup()
            .expect("reconcile missing target");
        assert_eq!(
            status,
            AutostartStatus::Enabled,
            "for stale command: {stale}"
        );
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME).expect("read Run"),
            Some(expected_cmd.clone()),
            "expected Run update for stale command: {stale}"
        );
    }
}

#[test]
fn reconcile_does_not_preempt_when_recorded_target_file_still_exists() {
    let old_dir = TempDir::new().expect("create old install dir");
    let new_dir = TempDir::new().expect("create new install dir");
    let app_data = TempDir::new().expect("create temp appdata dir");

    let existing_simple = old_dir.path().join("desktop-widgets.exe");
    fs::write(&existing_simple, b"old-binary").expect("create existing simple exe");

    let spaced_subdir = old_dir.path().join("Portable Copy");
    fs::create_dir_all(&spaced_subdir).expect("create spaced subdir");
    let existing_spaced = spaced_subdir.join("desktop-widgets.exe");
    fs::write(&existing_spaced, b"old-binary-spaced").expect("create existing spaced exe");

    let current_exe = new_dir.path().join("desktop-widgets.exe");

    let existing_commands = [
        format!("\"{}\"", existing_spaced.display()),
        format!("\"{}\" --log-level info", existing_spaced.display()),
        existing_simple.display().to_string(),
        format!("{} --minimized", existing_simple.display()),
        existing_spaced.display().to_string(),
        format!("{} --minimized", existing_spaced.display()),
    ];

    for original in existing_commands {
        let reg = Arc::new(MemoryRegistry::new());
        reg.set_string(RUN_SUBKEY, VALUE_NAME, &original)
            .expect("seed existing Run value");

        let service = ConfigService::with_env(TestEnv::with_registry(
            current_exe.clone(),
            app_data.path().to_path_buf(),
            Arc::clone(&reg),
        ));

        let status = service
            .reconcile_autostart_on_startup()
            .expect("reconcile existing target");
        assert_eq!(status, AutostartStatus::Enabled, "for command: {original}");
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME).expect("read Run"),
            Some(original.clone()),
            "must not overwrite existing target for command: {original}"
        );
    }
}

#[test]
fn reconcile_expands_env_vars_in_run_path_preserving_existing_and_updating_missing() {
    let (env_var_name, base_dir) = ["TEMP", "TMP", "TMPDIR", "HOME"]
        .into_iter()
        .find_map(|name| {
            let val = std::env::var(name).ok()?;
            let path = std::path::PathBuf::from(&val);
            path.is_dir().then_some((name, path))
        })
        .expect("at least one standard temp/home env var must exist");

    let env_subdir = TempDir::new_in(&base_dir).expect("create temp subdir under env var");
    let sub_name = env_subdir
        .path()
        .file_name()
        .expect("subdir name")
        .to_str()
        .expect("valid UTF-8 subdir name");

    let existing_exe = env_subdir.path().join("desktop-widgets.exe");
    fs::write(&existing_exe, b"real-binary").expect("create existing exe under env var dir");

    let new_dir = TempDir::new().expect("create new install dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let current_exe = new_dir.path().join("desktop-widgets.exe");
    let expected_current_cmd = format!("\"{}\"", current_exe.display());

    // 1. Existing target referenced via %ENV_VAR% (quoted and unquoted with args) must NOT be overwritten.
    let existing_env_commands = [
        format!("\"%{env_var_name}%\\{sub_name}\\desktop-widgets.exe\""),
        format!("\"%{env_var_name}%\\{sub_name}\\desktop-widgets.exe\" --minimized"),
        format!("%{env_var_name}%\\{sub_name}\\desktop-widgets.exe --minimized"),
    ];
    for cmd in existing_env_commands {
        let reg = Arc::new(MemoryRegistry::new());
        reg.set_string(RUN_SUBKEY, VALUE_NAME, &cmd)
            .expect("seed %ENV_VAR% Run value");
        let service = ConfigService::with_env(TestEnv::with_registry(
            current_exe.clone(),
            app_data.path().to_path_buf(),
            Arc::clone(&reg),
        ));

        let status = service
            .reconcile_autostart_on_startup()
            .expect("reconcile existing %ENV_VAR% target");
        assert_eq!(status, AutostartStatus::Enabled, "for command: {cmd}");
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME).expect("read Run"),
            Some(cmd.clone()),
            "reconcile must preserve valid %ENV_VAR% Run path when expanded target exists: {cmd}"
        );
    }

    // 2. Missing target referenced via %ENV_VAR% MUST reconcile to current exe.
    let missing_env_cmd = format!("\"%{env_var_name}%\\{sub_name}\\does-not-exist.exe\"");
    let reg = Arc::new(MemoryRegistry::new());
    reg.set_string(RUN_SUBKEY, VALUE_NAME, &missing_env_cmd)
        .expect("seed missing %ENV_VAR% Run value");
    let service = ConfigService::with_env(TestEnv::with_registry(
        current_exe,
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    let status = service
        .reconcile_autostart_on_startup()
        .expect("reconcile missing %ENV_VAR% target");
    assert_eq!(status, AutostartStatus::Enabled);
    assert_eq!(
        reg.get_string(RUN_SUBKEY, VALUE_NAME)
            .expect("read updated Run"),
        Some(expected_current_cmd)
    );
}

#[test]
fn reconcile_preserves_disabled_by_system_flag_whether_target_missing_or_present() {
    let old_dir = TempDir::new().expect("create old install dir");
    let new_dir = TempDir::new().expect("create new install dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let current_exe = new_dir.path().join("desktop-widgets.exe");
    let expected_new_cmd = format!("\"{}\"", current_exe.display());

    // Case A: old path missing, DisabledBySystem -> Run path updated, StartupApproved untouched.
    let reg_missing = Arc::new(MemoryRegistry::new());
    let missing_exe = old_dir.path().join("moved-away.exe");
    reg_missing
        .set_string(
            RUN_SUBKEY,
            VALUE_NAME,
            &format!("\"{}\"", missing_exe.display()),
        )
        .expect("seed stale Run");
    reg_missing.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_disabled_bytes(),
    );

    let svc_missing = ConfigService::with_env(TestEnv::with_registry(
        current_exe.clone(),
        app_data.path().to_path_buf(),
        Arc::clone(&reg_missing),
    ));
    assert_eq!(
        svc_missing
            .reconcile_autostart_on_startup()
            .expect("reconcile missing target while disabled by system"),
        AutostartStatus::DisabledBySystem
    );
    assert_eq!(
        reg_missing
            .get_string(RUN_SUBKEY, VALUE_NAME)
            .expect("read updated Run"),
        Some(expected_new_cmd)
    );
    assert_eq!(
        reg_missing
            .get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
            .expect("read StartupApproved"),
        Some(approved_disabled_bytes())
    );

    // Case B: old path exists, DisabledBySystem -> neither Run nor StartupApproved touched.
    let existing_exe = old_dir.path().join("still-here.exe");
    fs::write(&existing_exe, b"binary").expect("create existing exe");
    let original_cmd = format!("\"{}\"", existing_exe.display());

    let reg_existing = Arc::new(MemoryRegistry::new());
    reg_existing
        .set_string(RUN_SUBKEY, VALUE_NAME, &original_cmd)
        .expect("seed existing Run");
    reg_existing.set_binary(
        STARTUP_APPROVED_SUBKEY,
        VALUE_NAME,
        approved_disabled_bytes(),
    );

    let svc_existing = ConfigService::with_env(TestEnv::with_registry(
        current_exe,
        app_data.path().to_path_buf(),
        Arc::clone(&reg_existing),
    ));
    assert_eq!(
        svc_existing
            .reconcile_autostart_on_startup()
            .expect("reconcile existing target while disabled by system"),
        AutostartStatus::DisabledBySystem
    );
    assert_eq!(
        reg_existing
            .get_string(RUN_SUBKEY, VALUE_NAME)
            .expect("read Run"),
        Some(original_cmd)
    );
    assert_eq!(
        reg_existing
            .get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
            .expect("read StartupApproved"),
        Some(approved_disabled_bytes())
    );
}

#[test]
fn memory_registry_fault_injection_surfaces_config_error_registry() {
    let exe_dir = TempDir::new().expect("create temp exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let reg = Arc::new(MemoryRegistry::new());
    let service = ConfigService::with_env(TestEnv::with_registry(
        exe_dir.path().join("desktop-widgets.exe"),
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    // Read failure -> query_autostart and reconcile_autostart_on_startup return ConfigError::Registry.
    reg.set_read_error(Some("simulated read denied".into()));
    let query_err = service
        .query_autostart()
        .expect_err("query should fail on read error");
    assert!(
        matches!(query_err, ConfigError::Registry(ref msg) if msg.contains("simulated read denied"))
    );

    let reconcile_read_err = service
        .reconcile_autostart_on_startup()
        .expect_err("reconcile should fail on read error");
    assert!(matches!(
        reconcile_read_err,
        ConfigError::Registry(ref msg) if msg.contains("simulated read denied")
    ));
    reg.set_read_error(None);

    // Seed a Run value whose target file is missing so reconcile attempts a write.
    reg.set_string(
        RUN_SUBKEY,
        VALUE_NAME,
        r#""C:\Missing\desktop-widgets.exe""#,
    )
    .expect("seed missing Run path");

    // Write failure -> sync_autostart(true/false) and reconcile update return ConfigError::Registry.
    reg.set_write_error(Some("simulated write denied".into()));
    let enable_err = service
        .sync_autostart(true)
        .expect_err("sync_autostart(true) should fail on write error");
    assert!(
        matches!(enable_err, ConfigError::Registry(ref msg) if msg.contains("simulated write denied"))
    );

    let disable_err = service
        .sync_autostart(false)
        .expect_err("sync_autostart(false) should fail on write error");
    assert!(
        matches!(disable_err, ConfigError::Registry(ref msg) if msg.contains("simulated write denied"))
    );

    let reconcile_write_err = service
        .reconcile_autostart_on_startup()
        .expect_err("reconcile should fail on write error when updating missing target");
    assert!(matches!(
        reconcile_write_err,
        ConfigError::Registry(ref msg) if msg.contains("simulated write denied")
    ));
    reg.set_write_error(None);

    // Type mismatch in StartupApproved (REG_SZ instead of REG_BINARY) -> ConfigError::Registry.
    reg.set_string(STARTUP_APPROVED_SUBKEY, VALUE_NAME, "wrong-type")
        .expect("seed mismatched StartupApproved value");
    let type_err = service
        .query_autostart()
        .expect_err("query should fail when StartupApproved has wrong value type");
    assert!(matches!(type_err, ConfigError::Registry(_)));
}

#[cfg(windows)]
#[test]
fn read_only_portable_directory_does_not_block_autostart_registry_operations() {
    use std::path::PathBuf;
    use std::process::Command;

    struct DenyWriteGuard {
        dir: PathBuf,
        user: String,
    }

    impl DenyWriteGuard {
        fn apply(dir: PathBuf) -> Self {
            let user = std::env::var("USERNAME").expect("USERNAME env var on Windows");
            let output = Command::new("icacls")
                .arg(&dir)
                .args(["/deny", &format!("{user}:(W,WD,AD)")])
                .output()
                .expect("run icacls /deny");
            assert!(
                output.status.success(),
                "icacls /deny must succeed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Self { dir, user }
        }
    }

    impl Drop for DenyWriteGuard {
        fn drop(&mut self) {
            let _ = Command::new("icacls")
                .arg(&self.dir)
                .args(["/remove:d", &self.user])
                .output();
        }
    }

    let exe_dir = TempDir::new().expect("create portable exe dir");
    let app_data = TempDir::new().expect("create temp appdata dir");
    let exe_path = exe_dir.path().join("desktop-widgets.exe");
    fs::write(&exe_path, b"portable-binary").expect("seed portable exe file");
    fs::write(exe_dir.path().join("portable"), "").expect("seed portable marker");

    let _deny_guard = DenyWriteGuard::apply(exe_dir.path().to_path_buf());

    let reg = Arc::new(MemoryRegistry::new());
    let service = ConfigService::with_env(TestEnv::with_registry(
        exe_path.clone(),
        app_data.path().to_path_buf(),
        Arc::clone(&reg),
    ));

    // Confirm portable directory is actually non-writable for config saves.
    assert!(
        service.save(&AppConfig::default()).is_err(),
        "saving config into read-only portable directory must fail"
    );

    // Autostart registry operations must remain unaffected.
    assert_eq!(
        service
            .query_autostart()
            .expect("query in read-only portable"),
        AutostartStatus::Disabled
    );
    assert_eq!(
        service
            .sync_autostart(true)
            .expect("enable in read-only portable"),
        AutostartStatus::Enabled
    );
    assert_eq!(
        service
            .reconcile_autostart_on_startup()
            .expect("reconcile in read-only portable"),
        AutostartStatus::Enabled
    );
    assert_eq!(
        service
            .sync_autostart(false)
            .expect("disable in read-only portable"),
        AutostartStatus::Disabled
    );
}

#[cfg(windows)]
mod windows_real_registry {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use config::ConfigError;
    use config::test_support::{ConfigService, RegistryStore, SystemRegistry, TestEnv};
    use contracts::AutostartStatus;
    use tempfile::TempDir;

    use super::{
        RUN_SUBKEY, STARTUP_APPROVED_SUBKEY, VALUE_NAME, approved_disabled_bytes,
        approved_enabled_bytes,
    };

    static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// RAII guard for a unique `HKCU\Software\DesktopWidgetsTest\<random>` root
    /// that unconditionally deletes the scratch subkey tree on Drop (even on panic).
    struct ScratchRegistryGuard {
        registry: Arc<SystemRegistry>,
    }

    impl ScratchRegistryGuard {
        fn new(label: &str) -> Self {
            let pid = std::process::id();
            let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos();
            let root = format!(r"Software\DesktopWidgetsTest\{label}-{pid}-{seq}-{nanos}");
            Self {
                registry: Arc::new(SystemRegistry::with_root(root)),
            }
        }

        fn registry(&self) -> Arc<SystemRegistry> {
            Arc::clone(&self.registry)
        }
    }

    impl Drop for ScratchRegistryGuard {
        fn drop(&mut self) {
            let _ = self.registry.delete_root_tree();
        }
    }

    #[test]
    fn real_hkcu_registry_verifies_three_states_enable_disable_and_disabled_flag_clearing() {
        let scratch = ScratchRegistryGuard::new("states");
        let reg = scratch.registry();
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");
        let exe_path = exe_dir
            .path()
            .join("Desktop Widgets")
            .join("desktop-widgets.exe");
        let expected_quoted = format!("\"{}\"", exe_path.display());

        let service = ConfigService::with_env(TestEnv::with_registry(
            exe_path,
            app_data.path().to_path_buf(),
            Arc::clone(&reg),
        ));

        // 1. Absent Run key -> Disabled (even before keys exist in HKCU).
        assert_eq!(
            service.query_autostart().expect("query empty HKCU scratch"),
            AutostartStatus::Disabled
        );

        // Idempotent disable on non-existent keys must succeed.
        assert_eq!(
            service
                .sync_autostart(false)
                .expect("idempotent disable on absent HKCU scratch"),
            AutostartStatus::Disabled
        );

        // 2. sync_autostart(true) writes quoted current exe path and transitions to Enabled.
        assert_eq!(
            service.sync_autostart(true).expect("enable in real HKCU"),
            AutostartStatus::Enabled
        );
        assert_eq!(
            service
                .query_autostart()
                .expect("query enabled in real HKCU"),
            AutostartStatus::Enabled
        );
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME)
                .expect("read Run REG_SZ"),
            Some(expected_quoted.clone())
        );
        assert_eq!(
            reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
                .expect("read absent StartupApproved"),
            None
        );

        // 3. StartupApproved with LSB=0 (0x02) -> still Enabled.
        reg.set_binary(
            STARTUP_APPROVED_SUBKEY,
            VALUE_NAME,
            &approved_enabled_bytes(),
        )
        .expect("seed enabled StartupApproved REG_BINARY");
        assert_eq!(
            service
                .query_autostart()
                .expect("query with enabled StartupApproved"),
            AutostartStatus::Enabled
        );

        // 4. StartupApproved with LSB=1 (0x03) -> DisabledBySystem.
        reg.set_binary(
            STARTUP_APPROVED_SUBKEY,
            VALUE_NAME,
            &approved_disabled_bytes(),
        )
        .expect("seed disabled StartupApproved REG_BINARY");
        assert_eq!(
            service
                .query_autostart()
                .expect("query with disabled StartupApproved"),
            AutostartStatus::DisabledBySystem
        );

        // 5. Re-enabling via sync_autostart(true) deletes StartupApproved disabled marker -> Enabled.
        assert_eq!(
            service
                .sync_autostart(true)
                .expect("re-enable clears disabled marker"),
            AutostartStatus::Enabled
        );
        assert_eq!(
            service
                .query_autostart()
                .expect("query after clearing disabled marker"),
            AutostartStatus::Enabled
        );
        assert_eq!(
            reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
                .expect("StartupApproved should be deleted"),
            None
        );
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME)
                .expect("read Run after re-enable"),
            Some(expected_quoted)
        );

        // 6. Disabling deletes both Run and StartupApproved -> Disabled.
        reg.set_binary(
            STARTUP_APPROVED_SUBKEY,
            VALUE_NAME,
            &approved_disabled_bytes(),
        )
        .expect("re-seed StartupApproved before disable");
        assert_eq!(
            service
                .sync_autostart(false)
                .expect("disable removes both Run and StartupApproved"),
            AutostartStatus::Disabled
        );
        assert_eq!(
            service.query_autostart().expect("query after disable"),
            AutostartStatus::Disabled
        );
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME)
                .expect("Run should be deleted"),
            None
        );
        assert_eq!(
            reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
                .expect("StartupApproved should be deleted"),
            None
        );
    }

    #[test]
    fn real_hkcu_registry_reconciles_moved_binary_without_preemption_and_preserves_disabled_by_system()
     {
        let scratch = ScratchRegistryGuard::new("reconcile");
        let reg = scratch.registry();
        let old_dir = TempDir::new().expect("create old portable dir");
        let new_dir = TempDir::new().expect("create new portable dir");
        let app_data = TempDir::new().expect("create temp appdata dir");

        let old_exe = old_dir.path().join("desktop-widgets.exe");
        let new_exe = new_dir
            .path()
            .join("Moved Folder")
            .join("desktop-widgets.exe");
        fs::write(&old_exe, b"old-binary").expect("create old exe on disk");

        let old_quoted = format!("\"{}\"", old_exe.display());
        let new_quoted = format!("\"{}\"", new_exe.display());

        // Seed Run pointing to existing old_exe and mark DisabledBySystem.
        reg.set_string(RUN_SUBKEY, VALUE_NAME, &old_quoted)
            .expect("seed Run with existing old exe");
        reg.set_binary(
            STARTUP_APPROVED_SUBKEY,
            VALUE_NAME,
            &approved_disabled_bytes(),
        )
        .expect("seed DisabledBySystem");

        let service = ConfigService::with_env(TestEnv::with_registry(
            new_exe,
            app_data.path().to_path_buf(),
            Arc::clone(&reg),
        ));

        // While old_exe still exists on disk, reconcile must NOT preempt it and must keep DisabledBySystem.
        assert_eq!(
            service
                .reconcile_autostart_on_startup()
                .expect("reconcile with existing old exe"),
            AutostartStatus::DisabledBySystem
        );
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME)
                .expect("read Run after no-op reconcile"),
            Some(old_quoted)
        );
        assert_eq!(
            reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
                .expect("StartupApproved untouched"),
            Some(approved_disabled_bytes())
        );

        // Simulate user moving/deleting the old binary; reconcile now updates Run while keeping DisabledBySystem.
        fs::remove_file(&old_exe).expect("remove old exe");
        assert_eq!(
            service
                .reconcile_autostart_on_startup()
                .expect("reconcile after old exe removed"),
            AutostartStatus::DisabledBySystem
        );
        assert_eq!(
            reg.get_string(RUN_SUBKEY, VALUE_NAME)
                .expect("read Run after move reconcile"),
            Some(new_quoted)
        );
        assert_eq!(
            reg.get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
                .expect("StartupApproved still preserved"),
            Some(approved_disabled_bytes())
        );
    }

    #[test]
    fn real_hkcu_registry_reports_type_mismatch_as_config_error_registry() {
        let scratch = ScratchRegistryGuard::new("type-mismatch");
        let reg = scratch.registry();
        let exe_dir = TempDir::new().expect("create temp exe dir");
        let app_data = TempDir::new().expect("create temp appdata dir");

        reg.set_string(RUN_SUBKEY, VALUE_NAME, r#""C:\App\desktop-widgets.exe""#)
            .expect("seed Run REG_SZ");
        // Write REG_SZ where REG_BINARY is expected for StartupApproved.
        reg.set_string(STARTUP_APPROVED_SUBKEY, VALUE_NAME, "not-binary")
            .expect("seed mismatched StartupApproved REG_SZ");

        let service = ConfigService::with_env(TestEnv::with_registry(
            exe_dir.path().join("desktop-widgets.exe"),
            app_data.path().to_path_buf(),
            Arc::clone(&reg),
        ));

        let err = service
            .query_autostart()
            .expect_err("wrong registry value type must return ConfigError::Registry");
        assert!(matches!(err, ConfigError::Registry(_)));
    }

    #[test]
    fn scratch_guard_deletes_subkey_tree_on_panic_and_refuses_non_scratch_roots() {
        let probe_reg = {
            let scratch = ScratchRegistryGuard::new("panic-cleanup");
            let reg = scratch.registry();
            reg.set_string(RUN_SUBKEY, VALUE_NAME, r#""C:\App\desktop-widgets.exe""#)
                .expect("seed Run value before panic");
            reg.set_binary(
                STARTUP_APPROVED_SUBKEY,
                VALUE_NAME,
                &approved_disabled_bytes(),
            )
            .expect("seed StartupApproved before panic");

            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _guard = scratch;
                panic!("simulated assertion failure");
            }));
            assert!(panicked.is_err());
            reg
        };

        // After the guard unwound on panic, both Run and StartupApproved must be gone.
        assert_eq!(
            probe_reg
                .get_string(RUN_SUBKEY, VALUE_NAME)
                .expect("query deleted scratch Run"),
            None
        );
        assert_eq!(
            probe_reg
                .get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)
                .expect("query deleted scratch StartupApproved"),
            None
        );

        // Safety invariant: delete_root_tree must refuse non-scratch roots.
        let prod = SystemRegistry::new();
        assert!(matches!(
            prod.delete_root_tree(),
            Err(ConfigError::Registry(_))
        ));
    }
}
