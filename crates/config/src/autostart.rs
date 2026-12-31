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
        return !exe.is_empty() && expanded_path_is_file(exe);
    }

    // Unquoted Windows command lines may contain spaces in the path as well as
    // trailing arguments; probe progressive whitespace boundaries to match how
    // Windows resolves unquoted paths without misclassifying a valid install.
    let mut in_whitespace = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_whitespace() {
            if !in_whitespace {
                let candidate = &trimmed[..idx];
                if !candidate.is_empty() && expanded_path_is_file(candidate) {
                    return true;
                }
                in_whitespace = true;
            }
        } else {
            in_whitespace = false;
        }
    }

    expanded_path_is_file(trimmed)
}

fn expanded_path_is_file(raw: &str) -> bool {
    if !raw.contains('%') {
        return Path::new(raw).is_file();
    }
    let expanded = expand_env_vars(raw);
    Path::new(&expanded).is_file()
}

#[cfg(windows)]
fn expand_env_vars(raw: &str) -> String {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;

    if raw.contains('\0') {
        return raw.to_string();
    }
    let src: Vec<u16> = OsStr::new(raw)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `src` is NUL-terminated UTF-16; passing null dst with size 0 queries required length.
    let mut capacity = unsafe { ExpandEnvironmentStringsW(src.as_ptr(), std::ptr::null_mut(), 0) };
    if capacity == 0 {
        return raw.to_string();
    }

    for _ in 0..2 {
        let mut dst = vec![0u16; capacity as usize];
        // SAFETY: `src` is NUL-terminated UTF-16 and `dst` has capacity `capacity` UTF-16 units.
        let written =
            unsafe { ExpandEnvironmentStringsW(src.as_ptr(), dst.as_mut_ptr(), capacity) };
        if written == 0 {
            return raw.to_string();
        }
        if written > capacity {
            capacity = written;
            continue;
        }
        let slice = &dst[..(written as usize)];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        return OsString::from_wide(&slice[..end])
            .to_string_lossy()
            .into_owned();
    }

    raw.to_string()
}

#[cfg(not(windows))]
fn expand_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty()
                && let Ok(val) = std::env::var(var_name)
            {
                out.push_str(&val);
                rest = &after_start[end + 1..];
                continue;
            }
            out.push('%');
            out.push_str(var_name);
            rest = &after_start[end..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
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
