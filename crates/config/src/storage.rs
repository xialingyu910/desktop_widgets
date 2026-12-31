use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use contracts::{AppConfig, ConfigLoadOutcome, SCHEMA_VERSION, StorageMode};

use crate::ConfigError;
use crate::env::ConfigEnv;

const APP_DIR_NAME: &str = "DesktopWidgets";
const CONFIG_FILE_NAME: &str = "config.toml";
const CONFIG_TMP_FILE_NAME: &str = "config.toml.tmp";
const PORTABLE_MARKER_NAME: &str = "portable";
const LOGS_DIR_NAME: &str = "logs";

const MAX_SHARING_RETRIES: usize = 3;
const SHARING_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Resolved process-wide **Storage Location** for `config.toml` and `logs\`.
#[derive(Clone, Debug)]
pub(crate) struct StorageLocation {
    pub mode: StorageMode,
    pub dir: PathBuf,
}

impl StorageLocation {
    pub(crate) fn resolve(env: &dyn ConfigEnv) -> Result<Self, ConfigError> {
        let exe_path = env.current_exe()?;
        let exe_dir = match exe_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => {
                return Err(ConfigError::Io(format!(
                    "executable path has no parent directory: {}",
                    exe_path.display()
                )));
            }
        };

        let has_portable_trigger = exe_dir.join(CONFIG_FILE_NAME).is_file()
            || exe_dir.join(PORTABLE_MARKER_NAME).exists();
        if has_portable_trigger {
            return Ok(Self {
                mode: StorageMode::Portable,
                dir: exe_dir,
            });
        }

        let roaming_dir = env.roaming_app_data_dir()?;
        Ok(Self {
            mode: StorageMode::Standard,
            dir: roaming_dir.join(APP_DIR_NAME),
        })
    }

    pub(crate) fn logs_dir(&self) -> PathBuf {
        self.dir.join(LOGS_DIR_NAME)
    }

    pub(crate) fn config_path(&self) -> PathBuf {
        self.dir.join(CONFIG_FILE_NAME)
    }
}

pub(crate) fn load_or_init(location: &StorageLocation) -> Result<ConfigLoadOutcome, ConfigError> {
    cleanup_stale_tmp(&location.dir);

    let config_path = location.config_path();
    match fs::read_to_string(&config_path) {
        Ok(raw) => {
            let config: AppConfig = toml::from_str(&raw).map_err(|err| {
                ConfigError::Io(format!("failed to parse {}: {err}", config_path.display()))
            })?;
            Ok(ConfigLoadOutcome {
                config,
                storage_mode: location.mode,
                warning: None,
            })
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let default_config = AppConfig::default();
            write_config_atomically(&location.dir, &default_config)?;
            Ok(ConfigLoadOutcome {
                config: default_config,
                storage_mode: location.mode,
                warning: None,
            })
        }
        Err(err) => Err(ConfigError::Io(format!(
            "failed to read {}: {err}",
            config_path.display()
        ))),
    }
}

pub(crate) fn save(location: &StorageLocation, config: &AppConfig) -> Result<(), ConfigError> {
    write_config_atomically(&location.dir, config)
}

fn cleanup_stale_tmp(dir: &Path) {
    let tmp_path = dir.join(CONFIG_TMP_FILE_NAME);
    let _ = retry_on_sharing_violation(true, || match fs::remove_file(&tmp_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    });
}

fn write_config_atomically(dir: &Path, config: &AppConfig) -> Result<(), ConfigError> {
    fs::create_dir_all(dir).map_err(|err| {
        ConfigError::Io(format!("failed to create directory {}: {err}", dir.display()))
    })?;

    let mut normalized = config.clone();
    normalized.schema_version = SCHEMA_VERSION;
    let serialized = toml::to_string_pretty(&normalized)
        .map_err(|err| ConfigError::Io(format!("failed to serialize config.toml: {err}")))?;

    let tmp_path = dir.join(CONFIG_TMP_FILE_NAME);
    let config_path = dir.join(CONFIG_FILE_NAME);

    let mut tmp_file = retry_on_sharing_violation(false, || File::create(&tmp_path))
        .map_err(|err| ConfigError::Io(format!("failed to create {}: {err}", tmp_path.display())))?;

    if let Err(err) = tmp_file
        .write_all(serialized.as_bytes())
        .and_then(|()| tmp_file.sync_all())
    {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(format!(
            "failed to write {}: {err}",
            tmp_path.display()
        )));
    }
    // Close the temporary file handle before renaming on Windows.
    drop(tmp_file);

    if let Err(err) = retry_on_sharing_violation(true, || fs::rename(&tmp_path, &config_path)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(format!(
            "failed to replace {}: {err}",
            config_path.display()
        )));
    }

    Ok(())
}

fn retry_on_sharing_violation<T, F>(allow_access_denied: bool, mut op: F) -> io::Result<T>
where
    F: FnMut() -> io::Result<T>,
{
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(err)
                if attempt < MAX_SHARING_RETRIES
                    && is_sharing_conflict(&err, allow_access_denied) =>
            {
                attempt += 1;
                thread::sleep(SHARING_RETRY_DELAY);
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(windows)]
fn is_sharing_conflict(err: &io::Error, allow_access_denied: bool) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
    };

    match err.raw_os_error() {
        Some(code) if code == ERROR_SHARING_VIOLATION as i32 => true,
        Some(code) if code == ERROR_LOCK_VIOLATION as i32 => true,
        // On Windows, replacing a file transiently held open without FILE_SHARE_DELETE
        // can surface as ERROR_ACCESS_DENIED on rename even in a writable directory.
        Some(code) if allow_access_denied && code == ERROR_ACCESS_DENIED as i32 => true,
        _ => false,
    }
}

#[cfg(not(windows))]
fn is_sharing_conflict(_err: &io::Error, _allow_access_denied: bool) -> bool {
    false
}
