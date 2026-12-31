//! Black-box integration test compiled WITHOUT `test-support` in its own test
//! binary so process-global public `config::init_logging` one-shot behavior is
//! verified in isolation without interfering with `ConfigService::init_logging`.

use std::fs;
use std::path::PathBuf;

use config::{ConfigError, init_logging, logs_dir};
use contracts::{AppConfig, LogLevel};

/// Removes only paths newly created by this test so the host profile stays clean.
struct CreatedPathsGuard {
    log_file: Option<PathBuf>,
    logs_dir: Option<PathBuf>,
    app_dir: Option<PathBuf>,
}

impl Drop for CreatedPathsGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.log_file {
            let _ = fs::remove_file(path);
        }
        if let Some(path) = &self.logs_dir {
            let _ = fs::remove_dir(path);
        }
        if let Some(path) = &self.app_dir {
            let _ = fs::remove_dir(path);
        }
    }
}

#[test]
fn public_init_logging_succeeds_once_and_rejects_duplicate_calls_with_io_error() {
    let dir = logs_dir();
    let log_file = dir.join("desktop-widgets.log");
    let app_dir = dir.parent().map(PathBuf::from);

    let _cleanup = CreatedPathsGuard {
        log_file: (!log_file.exists()).then(|| log_file.clone()),
        logs_dir: (!dir.exists()).then(|| dir.clone()),
        app_dir: app_dir.filter(|p| !p.exists()),
    };

    let config = AppConfig::default();
    let handle = init_logging(Some(LogLevel::Warn), &config)
        .expect("first public config::init_logging call should succeed");

    // Second call while active must return ConfigError::Io without changing active level/sink.
    let second_err = init_logging(Some(LogLevel::Trace), &config)
        .err()
        .expect("second public config::init_logging call must fail");
    assert!(
        matches!(second_err, ConfigError::Io(_)),
        "expected ConfigError::Io on duplicate init_logging, got: {second_err:?}"
    );

    let marker = format!("public-init-marker-pid-{}", std::process::id());
    let filtered = format!("public-init-filtered-pid-{}", std::process::id());
    log::warn!(target: "public_init_test", "{marker}");
    log::info!(target: "public_init_test", "{filtered}");

    let content = fs::read_to_string(&log_file).expect("read public log file");
    assert!(content.contains(&marker), "expected WARN marker in log");
    assert!(
        !content.contains(&filtered),
        "failed duplicate init_logging must not elevate level to TRACE/INFO"
    );

    drop(handle);

    // Subsequent call even after dropping LogHandle must still return ConfigError::Io.
    let third_err = init_logging(None, &config)
        .err()
        .expect("public config::init_logging must remain one-shot after handle drop");
    assert!(
        matches!(third_err, ConfigError::Io(_)),
        "expected ConfigError::Io on third init_logging, got: {third_err:?}"
    );
}
