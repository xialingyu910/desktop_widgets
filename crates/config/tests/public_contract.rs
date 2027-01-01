//! Black-box contract test compiled WITHOUT `test-support` to verify that the
//! default build exposes the exact `C-03@v1` public surface and resolves
//! `logs_dir()` against the real OS environment.

use std::path::PathBuf;

use config::{
    ConfigError, LogHandle, init_logging, load_or_init, logs_dir, query_autostart,
    reconcile_autostart_on_startup, save, sync_autostart,
};
use contracts::{AppConfig, AutostartStatus, ConfigLoadOutcome, LogLevel};

#[test]
fn c03_v1_public_surface_signatures_and_logs_dir_smoke() {
    // Compile-time verification of exact C-03@v1 free-function signatures.
    let _load_fn: fn() -> Result<ConfigLoadOutcome, ConfigError> = load_or_init;
    let _save_fn: fn(&AppConfig) -> Result<(), ConfigError> = save;
    let _query_fn: fn() -> Result<AutostartStatus, ConfigError> = query_autostart;
    let _sync_fn: fn(bool) -> Result<AutostartStatus, ConfigError> = sync_autostart;
    let _reconcile_fn: fn() -> Result<AutostartStatus, ConfigError> =
        reconcile_autostart_on_startup;
    let _logging_fn: fn(Option<LogLevel>, &AppConfig) -> Result<LogHandle, ConfigError> =
        init_logging;
    let _logs_dir_fn: fn() -> PathBuf = logs_dir;

    // Verify all declared ConfigError variants exist and implement Display + Error.
    let errors = [
        ConfigError::ReadOnlyPortable("portable".into()),
        ConfigError::SchemaTooNew { found_version: 2 },
        ConfigError::Io("io".into()),
        ConfigError::Registry("reg".into()),
    ];
    for err in errors {
        let std_err: &dyn std::error::Error = &err;
        assert!(!std_err.to_string().is_empty());
    }

    // Smoke-test real OS Storage Location resolution via read-only logs_dir().
    let resolved_logs = logs_dir();
    assert!(resolved_logs.is_absolute());
    assert_eq!(
        resolved_logs.file_name().and_then(|n| n.to_str()),
        Some("logs")
    );
    assert_eq!(logs_dir(), resolved_logs);
}
