use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use contracts::{AppConfig, ConfigLoadOutcome, ConfigWarning, SCHEMA_VERSION, StorageMode};

use crate::ConfigError;
use crate::env::ConfigEnv;

const APP_DIR_NAME: &str = "DesktopWidgets";
const CONFIG_FILE_NAME: &str = "config.toml";
const CONFIG_TMP_FILE_NAME: &str = "config.toml.tmp";
const CONFIG_BAK_FILE_NAME: &str = "config.toml.bak";
const PORTABLE_MARKER_NAME: &str = "portable";
const LOGS_DIR_NAME: &str = "logs";

const MAX_SHARING_RETRIES: usize = 3;
const SHARING_RETRY_DELAY: Duration = Duration::from_millis(50);

static PROBE_COUNTER: AtomicU64 = AtomicU64::new(0);
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
            || exe_dir.join(PORTABLE_MARKER_NAME).is_file();
        if has_portable_trigger {
            let mode = if is_dir_writable(&exe_dir) {
                StorageMode::Portable
            } else {
                StorageMode::PortableReadOnly
            };
            return Ok(Self { mode, dir: exe_dir });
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

    pub(crate) fn bak_path(&self) -> PathBuf {
        self.dir.join(CONFIG_BAK_FILE_NAME)
    }

    pub(crate) fn is_read_only_portable(&self) -> bool {
        self.mode == StorageMode::PortableReadOnly
    }
}

/// Determines directory writability via a real probe write (create + delete),
/// rather than inspecting file attributes (which miss ACLs and read-only media).
fn is_dir_writable(dir: &Path) -> bool {
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let probe_path = dir.join(format!(".desktop-widgets-probe-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)
        {
            Ok(file) => {
                drop(file);
                let _ = fs::remove_file(&probe_path);
                return true;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

enum ParsedConfig {
    Valid(AppConfig),
    SchemaTooNew { found_version: u32 },
    Corrupt,
}

fn parse_config_bytes(bytes: &[u8]) -> ParsedConfig {
    let Ok(raw) = std::str::from_utf8(bytes) else {
        return ParsedConfig::Corrupt;
    };
    let Ok(table) = toml::from_str::<toml::Table>(raw) else {
        return ParsedConfig::Corrupt;
    };
    if let Some(version_val) = table.get("schema_version") {
        let Some(version_i64) = version_val.as_integer() else {
            return ParsedConfig::Corrupt;
        };
        let Ok(version_u32) = u32::try_from(version_i64) else {
            return ParsedConfig::Corrupt;
        };
        if version_u32 > SCHEMA_VERSION {
            return ParsedConfig::SchemaTooNew {
                found_version: version_u32,
            };
        }
    }
    match toml::from_str::<AppConfig>(raw) {
        Ok(config) => ParsedConfig::Valid(config),
        Err(_) => ParsedConfig::Corrupt,
    }
}

pub(crate) struct LoadResult {
    pub outcome: ConfigLoadOutcome,
    pub suppressed_warnings: Vec<ConfigWarning>,
}

fn warning_priority(warning: &ConfigWarning) -> u8 {
    match warning {
        ConfigWarning::PortableReadOnly => 0,
        ConfigWarning::SchemaTooNew { .. } => 1,
        ConfigWarning::CorruptBackedUp { .. } => 2,
    }
}

fn resolve_warnings(
    mut warnings: Vec<ConfigWarning>,
) -> (Option<ConfigWarning>, Vec<ConfigWarning>) {
    if warnings.is_empty() {
        return (None, Vec::new());
    }
    warnings.sort_by_key(warning_priority);
    let primary = warnings.remove(0);
    (Some(primary), warnings)
}

pub(crate) fn load_or_init(location: &StorageLocation) -> Result<LoadResult, ConfigError> {
    if !location.is_read_only_portable() {
        cleanup_stale_tmp(&location.dir);
    }

    let mut warnings = Vec::new();
    if location.is_read_only_portable() {
        warnings.push(ConfigWarning::PortableReadOnly);
    }

    let config_path = location.config_path();
    let config = match retry_on_sharing_violation(false, || fs::read(&config_path)) {
        Ok(bytes) => match parse_config_bytes(&bytes) {
            ParsedConfig::Valid(config) => config,
            ParsedConfig::SchemaTooNew { found_version } => {
                warnings.push(ConfigWarning::SchemaTooNew { found_version });
                AppConfig::default()
            }
            ParsedConfig::Corrupt => {
                let default_config = AppConfig::default();
                if location.is_read_only_portable() {
                    // Cannot rename or write in a read-only portable folder; record an empty
                    // backup_path so downstream logging knows no .bak file was created.
                    warnings.push(ConfigWarning::CorruptBackedUp {
                        backup_path: String::new(),
                    });
                } else {
                    let bak_path = location.bak_path();
                    backup_existing_config_atomically(&location.dir, &config_path, &bak_path)?;
                    write_config_atomically(&location.dir, &default_config, false)?;
                    warnings.push(ConfigWarning::CorruptBackedUp {
                        backup_path: bak_path.display().to_string(),
                    });
                }
                default_config
            }
        },
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let default_config = AppConfig::default();
            if !location.is_read_only_portable() {
                write_config_atomically(&location.dir, &default_config, false)?;
            }
            default_config
        }
        Err(err) => {
            return Err(ConfigError::Io(format!(
                "failed to read {}: {err}",
                config_path.display()
            )));
        }
    };

    let (warning, suppressed_warnings) = resolve_warnings(warnings);
    Ok(LoadResult {
        outcome: ConfigLoadOutcome {
            config,
            storage_mode: location.mode,
            warning,
        },
        suppressed_warnings,
    })
}

fn create_unique_tmp_file(dir: &Path, stem: &str) -> Result<(PathBuf, File), ConfigError> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!("{stem}.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(ConfigError::Io(format!(
                    "failed to create {}: {err}",
                    tmp_path.display()
                )));
            }
        }
    }
    Err(ConfigError::Io(format!(
        "failed to allocate unique temporary file in {}",
        dir.display()
    )))
}

fn write_bytes_to_unique_tmp(dir: &Path, stem: &str, bytes: &[u8]) -> Result<PathBuf, ConfigError> {
    let (tmp_path, mut tmp_file) = create_unique_tmp_file(dir, stem)?;
    if let Err(err) = tmp_file.write_all(bytes).and_then(|()| tmp_file.sync_all()) {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(format!(
            "failed to write {}: {err}",
            tmp_path.display()
        )));
    }
    // Close the temporary file handle before renaming on Windows.
    drop(tmp_file);
    Ok(tmp_path)
}

/// Atomically snapshots `config_path` into `bak_path` via a copy + temp rename,
/// keeping `config_path` intact on disk so a subsequent replace failure never
/// leaves `config.toml` missing.
fn backup_existing_config_atomically(
    dir: &Path,
    config_path: &Path,
    bak_path: &Path,
) -> Result<(), ConfigError> {
    let existing_bytes =
        retry_on_sharing_violation(false, || fs::read(config_path)).map_err(|err| {
            ConfigError::Io(format!(
                "failed to read {} for backup: {err}",
                config_path.display()
            ))
        })?;
    let bak_tmp_path = write_bytes_to_unique_tmp(dir, CONFIG_BAK_FILE_NAME, &existing_bytes)?;
    if let Err(err) = retry_on_sharing_violation(true, || fs::rename(&bak_tmp_path, bak_path)) {
        let _ = fs::remove_file(&bak_tmp_path);
        return Err(ConfigError::Io(format!(
            "failed to back up {} to {}: {err}",
            config_path.display(),
            bak_path.display()
        )));
    }
    Ok(())
}

fn existing_has_newer_schema(config_path: &Path) -> Result<bool, ConfigError> {
    match retry_on_sharing_violation(false, || fs::read(config_path)) {
        Ok(bytes) => Ok(matches!(
            parse_config_bytes(&bytes),
            ParsedConfig::SchemaTooNew { .. }
        )),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(ConfigError::Io(format!(
            "failed to read {} before save: {err}",
            config_path.display()
        ))),
    }
}

pub(crate) fn save(location: &StorageLocation, config: &AppConfig) -> Result<(), ConfigError> {
    if location.is_read_only_portable() {
        return Err(ConfigError::ReadOnlyPortable(
            location.dir.display().to_string(),
        ));
    }
    let backup_before_replace = existing_has_newer_schema(&location.config_path())?;
    write_config_atomically(&location.dir, config, backup_before_replace)
}

fn is_stale_config_tmp_name(name: &str) -> bool {
    name == CONFIG_TMP_FILE_NAME || (name.starts_with("config.toml.") && name.ends_with(".tmp"))
}

fn cleanup_stale_tmp(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_stale_config_tmp_name(name) {
            continue;
        }
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();
        let _ = retry_on_sharing_violation(true, || match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        });
    }
}

fn write_config_atomically(
    dir: &Path,
    config: &AppConfig,
    backup_existing: bool,
) -> Result<(), ConfigError> {
    fs::create_dir_all(dir).map_err(|err| {
        ConfigError::Io(format!(
            "failed to create directory {}: {err}",
            dir.display()
        ))
    })?;

    let mut normalized = config.clone();
    normalized.schema_version = SCHEMA_VERSION;
    let serialized = toml::to_string_pretty(&normalized)
        .map_err(|err| ConfigError::Io(format!("failed to serialize config.toml: {err}")))?;

    let config_path = dir.join(CONFIG_FILE_NAME);
    let tmp_path = write_bytes_to_unique_tmp(dir, CONFIG_FILE_NAME, serialized.as_bytes())?;

    if backup_existing {
        let bak_path = dir.join(CONFIG_BAK_FILE_NAME);
        if let Err(err) = backup_existing_config_atomically(dir, &config_path, &bak_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }

    if let Err(err) = retry_on_sharing_violation(true, || fs::rename(&tmp_path, &config_path)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(format!(
            "failed to replace {}: {err}",
            config_path.display()
        )));
    }

    Ok(())
}

pub(crate) fn retry_on_sharing_violation<T, F>(
    allow_access_denied: bool,
    mut op: F,
) -> io::Result<T>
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
