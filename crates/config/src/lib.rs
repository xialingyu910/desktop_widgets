use std::fmt;
use std::path::PathBuf;

use contracts::{AppConfig, AutostartStatus, ConfigLoadOutcome, LogLevel};

/// Guard handle that flushes rolling file logs on drop (`C-03@v1`).
pub struct LogHandle {
    _private: (),
}

/// Failure modes for configuration, autostart, and logging operations.
#[derive(Debug)]
pub enum ConfigError {
    ReadOnlyPortable(String),
    SchemaTooNew { found_version: u32 },
    Io(String),
    Registry(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnlyPortable(path) => {
                write!(f, "portable storage directory is read-only: {path}")
            }
            Self::SchemaTooNew { found_version } => {
                write!(f, "config schema version {found_version} is newer than supported")
            }
            Self::Io(msg) => write!(f, "config I/O error: {msg}"),
            Self::Registry(msg) => write!(f, "autostart registry error: {msg}"),
        }
    }
}

impl std::error::Error for ConfigError {}

pub fn load_or_init() -> Result<ConfigLoadOutcome, ConfigError> {
    todo!("C-03@v1: load_or_init")
}

pub fn save(_config: &AppConfig) -> Result<(), ConfigError> {
    todo!("C-03@v1: save")
}

pub fn query_autostart() -> Result<AutostartStatus, ConfigError> {
    todo!("C-03@v1: query_autostart")
}

pub fn sync_autostart(_enabled: bool) -> Result<AutostartStatus, ConfigError> {
    todo!("C-03@v1: sync_autostart")
}

pub fn reconcile_autostart_on_startup() -> Result<AutostartStatus, ConfigError> {
    todo!("C-03@v1: reconcile_autostart_on_startup")
}

pub fn init_logging(
    _cli_override: Option<LogLevel>,
    _config: &AppConfig,
) -> Result<LogHandle, ConfigError> {
    todo!("C-03@v1: init_logging")
}

pub fn logs_dir() -> PathBuf {
    todo!("C-03@v1: logs_dir")
}
