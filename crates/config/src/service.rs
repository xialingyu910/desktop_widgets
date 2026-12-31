use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use contracts::{AppConfig, AutostartStatus, ConfigLoadOutcome, ConfigWarning, LogLevel};

use crate::env::{ConfigEnv, SystemEnv};
use crate::storage::StorageLocation;
use crate::{ConfigError, LogHandle, autostart, logging, storage};

/// Deep core behind `C-03@v1`, parameterized by a [`ConfigEnv`] so tests can
/// inject temporary executable/AppData directories and registry doubles.
pub struct ConfigService<E: ConfigEnv> {
    env: E,
    storage_location: OnceLock<StorageLocation>,
    io_lock: Mutex<()>,
    suppressed_warnings: Mutex<Vec<ConfigWarning>>,
}

impl ConfigService<SystemEnv> {
    pub(crate) fn system() -> Self {
        Self::new_internal(SystemEnv::new())
    }
}

impl<E: ConfigEnv> ConfigService<E> {
    fn new_internal(env: E) -> Self {
        Self {
            env,
            storage_location: OnceLock::new(),
            io_lock: Mutex::new(()),
            suppressed_warnings: Mutex::new(Vec::new()),
        }
    }

    #[cfg(feature = "test-support")]
    pub fn with_env(env: E) -> Self {
        Self::new_internal(env)
    }

    fn resolve_location(&self) -> Result<&StorageLocation, ConfigError> {
        if let Some(location) = self.storage_location.get() {
            return Ok(location);
        }
        let resolved = StorageLocation::resolve(&self.env)?;
        Ok(self.storage_location.get_or_init(|| resolved))
    }

    pub fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        let location = self.resolve_location()?;
        let _io_guard = self
            .io_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = storage::load_or_init(location)?;
        let mut suppressed = self
            .suppressed_warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *suppressed = result.suppressed_warnings;
        Ok(result.outcome)
    }

    /// Drains load-time warnings that lost the single `ConfigLoadOutcome.warning`
    /// priority slot so `init_logging` (#37) can replay them as `WARN` lines.
    pub(crate) fn take_suppressed_warnings(&self) -> Vec<ConfigWarning> {
        let mut suppressed = self
            .suppressed_warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *suppressed)
    }

    /// Inspects suppressed load-time warnings buffered for post-logging replay.
    #[cfg(feature = "test-support")]
    pub fn suppressed_warnings(&self) -> Vec<ConfigWarning> {
        self.suppressed_warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Seeds suppressed load-time warnings so black-box logging tests can verify
    /// post-header replay and redaction in writable storage modes.
    #[cfg(feature = "test-support")]
    pub fn seed_suppressed_warnings(&self, warnings: Vec<ConfigWarning>) {
        let mut suppressed = self
            .suppressed_warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *suppressed = warnings;
    }

    pub fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        let location = self.resolve_location()?;
        let _io_guard = self
            .io_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        storage::save(location, config)
    }

    pub fn logs_dir(&self) -> PathBuf {
        match self.resolve_location() {
            Ok(location) => location.logs_dir(),
            Err(_) => PathBuf::from("logs"),
        }
    }

    pub fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        autostart::query_autostart(&self.env)
    }

    pub fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError> {
        autostart::sync_autostart(&self.env, enabled)
    }

    pub fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        autostart::reconcile_autostart_on_startup(&self.env)
    }

    pub(crate) fn init_logging_public(
        &self,
        cli_override: Option<LogLevel>,
        config: &AppConfig,
    ) -> Result<LogHandle, ConfigError> {
        let location = self.resolve_location()?;
        logging::init_logging(location, cli_override, config, false, || {
            self.take_suppressed_warnings()
        })
    }

    #[cfg(feature = "test-support")]
    pub fn init_logging(
        &self,
        cli_override: Option<LogLevel>,
        config: &AppConfig,
    ) -> Result<LogHandle, ConfigError> {
        let location = self.resolve_location()?;
        logging::init_logging(location, cli_override, config, true, || {
            self.take_suppressed_warnings()
        })
    }
}
