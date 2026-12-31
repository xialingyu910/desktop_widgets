use std::path::Path;

use contracts::AutostartStatus;

use crate::ConfigError;
use crate::env::ConfigEnv;

const RUN_SUBKEY: &str = "Run";
const STARTUP_APPROVED_SUBKEY: &str = r"Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "DesktopWidgets";

pub(crate) fn query_autostart(env: &dyn ConfigEnv) -> Result<AutostartStatus, ConfigError> {
    let Some(_) = env.registry().get_string(RUN_SUBKEY, VALUE_NAME)? else {
        return Ok(AutostartStatus::Disabled);
    };
    query_approved_status(env)
}

pub(crate) fn sync_autostart(
    env: &dyn ConfigEnv,
    enabled: bool,
) -> Result<AutostartStatus, ConfigError> {
    let registry = env.registry();
    if enabled {
        let exe_path = env.current_exe()?;
        let quoted_cmd = format_quoted_exe_command(&exe_path)?;
        registry.set_string(RUN_SUBKEY, VALUE_NAME, &quoted_cmd)?;
        registry.delete_value(STARTUP_APPROVED_SUBKEY, VALUE_NAME)?;
        Ok(AutostartStatus::Enabled)
    } else {
        registry.delete_value(RUN_SUBKEY, VALUE_NAME)?;
        registry.delete_value(STARTUP_APPROVED_SUBKEY, VALUE_NAME)?;
        Ok(AutostartStatus::Disabled)
    }
}

pub(crate) fn reconcile_autostart_on_startup(
    env: &dyn ConfigEnv,
) -> Result<AutostartStatus, ConfigError> {
    let registry = env.registry();
    let Some(recorded_command) = registry.get_string(RUN_SUBKEY, VALUE_NAME)? else {
        return Ok(AutostartStatus::Disabled);
    };

    if !recorded_target_exists(&recorded_command) {
        let exe_path = env.current_exe()?;
        let quoted_cmd = format_quoted_exe_command(&exe_path)?;
        registry.set_string(RUN_SUBKEY, VALUE_NAME, &quoted_cmd)?;
    }

    query_approved_status(env)
}

fn recorded_target_exists(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }

    if let Some(after_open) = trimmed.strip_prefix('"') {
        let exe = match after_open.find('"') {
            Some(end) => &after_open[..end],
            None => after_open.trim_end(),
        };
        return !exe.is_empty() && Path::new(exe).is_file();
    }

    // Unquoted Windows command lines may contain spaces in the path as well as
    // trailing arguments; probe progressive whitespace boundaries to match how
    // Windows resolves unquoted paths without misclassifying a valid install.
    let mut in_whitespace = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_whitespace() {
            if !in_whitespace {
                let candidate = &trimmed[..idx];
                if !candidate.is_empty() && Path::new(candidate).is_file() {
                    return true;
                }
                in_whitespace = true;
            }
        } else {
            in_whitespace = false;
        }
    }

    Path::new(trimmed).is_file()
}

fn query_approved_status(env: &dyn ConfigEnv) -> Result<AutostartStatus, ConfigError> {
    let approved = env
        .registry()
        .get_binary(STARTUP_APPROVED_SUBKEY, VALUE_NAME)?;
    let disabled_by_system = approved
        .as_deref()
        .and_then(|bytes| bytes.first().copied())
        .is_some_and(|first| (first & 0x01) == 1);
    if disabled_by_system {
        Ok(AutostartStatus::DisabledBySystem)
    } else {
        Ok(AutostartStatus::Enabled)
    }
}

fn format_quoted_exe_command(exe_path: &Path) -> Result<String, ConfigError> {
    let exe_str = exe_path.to_str().ok_or_else(|| {
        ConfigError::Registry("current executable path is not valid UTF-8".into())
    })?;
    Ok(format!("\"{exe_str}\""))
}
