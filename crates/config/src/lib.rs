mod autostart;
mod env;
mod logging;
mod service;
mod storage;

use std::fmt;
use std::path::PathBuf;
use std::sync::OnceLock;

use contracts::{AppConfig, AutostartStatus, ConfigLoadOutcome, LogLevel};

use crate::env::SystemEnv;
use crate::service::ConfigService as ServiceCore;

pub use crate::logging::LogHandle;

/// Opt-in test seam exposing [`ConfigService::with_env`] and external OS
/// environment doubles for black-box integration testing of `C-03@v1`.
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::env::{
        ConfigEnv, MemoryRegistry, RegistryStore, SystemEnv, SystemRegistry, TestEnv,
    };
    pub use crate::service::ConfigService;
}

#[cfg(feature = "test-support")]
pub use crate::service::ConfigService;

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
                write!(
                    f,
                    "config schema version {found_version} is newer than supported"
                )
            }
            Self::Io(msg) => write!(f, "config I/O error: {msg}"),
            Self::Registry(msg) => write!(f, "autostart registry error: {msg}"),
        }
    }
}

impl std::error::Error for ConfigError {}

static GLOBAL_SERVICE: OnceLock<ServiceCore<SystemEnv>> = OnceLock::new();

fn global_service() -> &'static ServiceCore<SystemEnv> {
    GLOBAL_SERVICE.get_or_init(ServiceCore::system)
}

pub fn load_or_init() -> Result<ConfigLoadOutcome, ConfigError> {
    global_service().load_or_init()
}

pub fn save(config: &AppConfig) -> Result<(), ConfigError> {
    global_service().save(config)
}

pub fn query_autostart() -> Result<AutostartStatus, ConfigError> {
    global_service().query_autostart()
}

pub fn sync_autostart(enabled: bool) -> Result<AutostartStatus, ConfigError> {
    global_service().sync_autostart(enabled)
}

pub fn reconcile_autostart_on_startup() -> Result<AutostartStatus, ConfigError> {
    global_service().reconcile_autostart_on_startup()
}

pub fn init_logging(
    cli_override: Option<LogLevel>,
    config: &AppConfig,
) -> Result<LogHandle, ConfigError> {
    global_service().init_logging_public(cli_override, config)
}

pub fn logs_dir() -> PathBuf {
    global_service().logs_dir()
}
