use contracts::{AppConfig, LogLevel};

use crate::ConfigError;
use crate::storage::StorageLocation;

/// Guard handle that flushes rolling file logs on drop (`C-03@v1`).
pub struct LogHandle {
    _private: (),
}

pub(crate) fn init_logging(
    _location: &StorageLocation,
    _cli_override: Option<LogLevel>,
    _config: &AppConfig,
) -> Result<LogHandle, ConfigError> {
    todo!("C-03@v1: init_logging")
}
