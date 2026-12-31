use std::path::PathBuf;
use std::sync::Arc;

use crate::ConfigError;

/// Abstract registry backend under a configurable `HKCU` root subkey.
///
/// Subkey paths passed to methods are relative to the adapter's root
/// (in production: `Software\Microsoft\Windows\CurrentVersion`).
pub trait RegistryStore: Send + Sync {
    fn get_string(&self, subkey: &str, value_name: &str) -> Result<Option<String>, ConfigError>;
    fn set_string(&self, subkey: &str, value_name: &str, value: &str) -> Result<(), ConfigError>;
    fn get_binary(&self, subkey: &str, value_name: &str) -> Result<Option<Vec<u8>>, ConfigError>;
    fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), ConfigError>;
}

impl<T: RegistryStore + ?Sized> RegistryStore for Arc<T> {
    fn get_string(&self, subkey: &str, value_name: &str) -> Result<Option<String>, ConfigError> {
        (**self).get_string(subkey, value_name)
    }

    fn set_string(&self, subkey: &str, value_name: &str, value: &str) -> Result<(), ConfigError> {
        (**self).set_string(subkey, value_name, value)
    }

    fn get_binary(&self, subkey: &str, value_name: &str) -> Result<Option<Vec<u8>>, ConfigError> {
        (**self).get_binary(subkey, value_name)
    }

    fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), ConfigError> {
        (**self).delete_value(subkey, value_name)
    }
}

/// External OS view injected into [`crate::service::ConfigService`].
///
/// Supplies only the current executable path, Roaming AppData directory, and
/// registry backend; filesystem operations always run against the real OS.
pub trait ConfigEnv: Send + Sync {
    fn current_exe(&self) -> Result<PathBuf, ConfigError>;
    fn roaming_app_data_dir(&self) -> Result<PathBuf, ConfigError>;
    fn registry(&self) -> &dyn RegistryStore;
}

const DEFAULT_REGISTRY_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion";

/// Real Windows `HKCU` registry adapter rooted at a configurable subkey.
#[derive(Clone, Debug)]
pub struct SystemRegistry {
    root_subkey: String,
}

impl SystemRegistry {
    pub fn new() -> Self {
        Self {
            root_subkey: DEFAULT_REGISTRY_ROOT.to_string(),
        }
    }

    #[cfg(feature = "test-support")]
    pub fn with_root(root_subkey: impl Into<String>) -> Self {
        Self {
            root_subkey: root_subkey.into(),
        }
    }

    fn full_subkey(&self, subkey: &str) -> String {
        let root = self.root_subkey.trim_end_matches('\\');
        let sub = subkey.trim_start_matches('\\');
        if root.is_empty() {
            sub.to_string()
        } else if sub.is_empty() {
            root.to_string()
        } else {
            format!("{root}\\{sub}")
        }
    }

    #[cfg(feature = "test-support")]
    pub fn set_binary(
        &self,
        subkey: &str,
        value_name: &str,
        bytes: &[u8],
    ) -> Result<(), ConfigError> {
        let full = self.full_subkey(subkey);
        win_registry::set_binary(&full, value_name, bytes)
    }

    #[cfg(feature = "test-support")]
    pub fn delete_root_tree(&self) -> Result<(), ConfigError> {
        win_registry::delete_test_root_tree(&self.root_subkey)
    }
}

impl Default for SystemRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl RegistryStore for SystemRegistry {
    fn get_string(&self, subkey: &str, value_name: &str) -> Result<Option<String>, ConfigError> {
        let full = self.full_subkey(subkey);
        win_registry::get_string(&full, value_name)
    }

    fn set_string(&self, subkey: &str, value_name: &str, value: &str) -> Result<(), ConfigError> {
        let full = self.full_subkey(subkey);
        win_registry::set_string(&full, value_name, value)
    }

    fn get_binary(&self, subkey: &str, value_name: &str) -> Result<Option<Vec<u8>>, ConfigError> {
        let full = self.full_subkey(subkey);
        win_registry::get_binary(&full, value_name)
    }

    fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), ConfigError> {
        let full = self.full_subkey(subkey);
        win_registry::delete_value(&full, value_name)
    }
}

#[cfg(windows)]
mod win_registry {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    };
    #[cfg(feature = "test-support")]
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_EXPAND_SZ,
        REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
        RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    use crate::ConfigError;

    const MAX_QUERY_RETRIES: usize = 4;

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an exclusively owned HKEY returned by RegOpenKeyExW/RegCreateKeyExW.
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn encode_wide(value: &str, label: &str) -> Result<Vec<u16>, ConfigError> {
        if value.contains('\0') {
            return Err(ConfigError::Registry(format!(
                "{label} contains interior NUL byte"
            )));
        }
        Ok(OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect())
    }

    fn open_key(subkey: &str, access: u32) -> Result<Option<RegKeyGuard>, ConfigError> {
        let subkey_w = encode_wide(subkey, "registry subkey")?;
        let mut hkey: HKEY = ptr::null_mut();
        // SAFETY: `subkey_w` is NUL-terminated UTF-16 and `hkey` is a valid out-pointer.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                access,
                &mut hkey,
            )
        };
        match status {
            ERROR_SUCCESS => Ok(Some(RegKeyGuard(hkey))),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            code => Err(ConfigError::Registry(format!(
                "RegOpenKeyExW(HKCU\\{subkey}) failed with Win32 error {code}"
            ))),
        }
    }

    fn create_key(subkey: &str, access: u32) -> Result<RegKeyGuard, ConfigError> {
        let subkey_w = encode_wide(subkey, "registry subkey")?;
        let mut hkey: HKEY = ptr::null_mut();
        // SAFETY: `subkey_w` is NUL-terminated UTF-16 and `hkey` is a valid out-pointer.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                ptr::null_mut(),
                REG_OPTION_NON_VOLATILE,
                access,
                ptr::null(),
                &mut hkey,
                ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(ConfigError::Registry(format!(
                "RegCreateKeyExW(HKCU\\{subkey}) failed with Win32 error {status}"
            )));
        }
        Ok(RegKeyGuard(hkey))
    }

    pub(super) fn get_string(
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<String>, ConfigError> {
        let Some(key) = open_key(subkey, KEY_QUERY_VALUE)? else {
            return Ok(None);
        };
        let name_w = encode_wide(value_name, "registry value name")?;

        let mut value_type: REG_VALUE_TYPE = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: Valid HKEY, NUL-terminated UTF-16 name, and valid out-pointers for size query.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name_w.as_ptr(),
                ptr::null_mut(),
                &mut value_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        match status {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND => return Ok(None),
            code => {
                return Err(ConfigError::Registry(format!(
                    "RegQueryValueExW(HKCU\\{subkey}\\{value_name}) size query failed with Win32 error {code}"
                )));
            }
        }

        if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
            return Err(ConfigError::Registry(format!(
                "expected REG_SZ at HKCU\\{subkey}\\{value_name}, found registry type {value_type}"
            )));
        }
        if byte_len == 0 {
            return Ok(Some(String::new()));
        }

        for _ in 0..MAX_QUERY_RETRIES {
            let u16_len = (byte_len as usize).div_ceil(2);
            let mut buf = vec![0u16; u16_len];
            let mut actual_bytes = u32::try_from(buf.len() * std::mem::size_of::<u16>())
                .map_err(|_| ConfigError::Registry("registry string buffer overflow".into()))?;
            let mut actual_type: REG_VALUE_TYPE = 0;
            // SAFETY: `buf` has capacity `actual_bytes` bytes for RegQueryValueExW to populate.
            let status = unsafe {
                RegQueryValueExW(
                    key.0,
                    name_w.as_ptr(),
                    ptr::null_mut(),
                    &mut actual_type,
                    buf.as_mut_ptr().cast::<u8>(),
                    &mut actual_bytes,
                )
            };
            match status {
                ERROR_SUCCESS => {
                    if actual_type != REG_SZ && actual_type != REG_EXPAND_SZ {
                        return Err(ConfigError::Registry(format!(
                            "expected REG_SZ at HKCU\\{subkey}\\{value_name}, found registry type {actual_type}"
                        )));
                    }
                    let units = (actual_bytes as usize) / std::mem::size_of::<u16>();
                    let slice = &buf[..units.min(buf.len())];
                    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    return Ok(Some(String::from_utf16_lossy(&slice[..end])));
                }
                ERROR_MORE_DATA => {
                    byte_len = actual_bytes;
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                code => {
                    return Err(ConfigError::Registry(format!(
                        "RegQueryValueExW(HKCU\\{subkey}\\{value_name}) failed with Win32 error {code}"
                    )));
                }
            }
        }

        Err(ConfigError::Registry(format!(
            "RegQueryValueExW(HKCU\\{subkey}\\{value_name}) exceeded retry budget on ERROR_MORE_DATA"
        )))
    }

    pub(super) fn set_string(
        subkey: &str,
        value_name: &str,
        value: &str,
    ) -> Result<(), ConfigError> {
        let key = create_key(subkey, KEY_SET_VALUE)?;
        let name_w = encode_wide(value_name, "registry value name")?;
        let value_w = encode_wide(value, "registry string value")?;
        let byte_len = u32::try_from(value_w.len() * std::mem::size_of::<u16>())
            .map_err(|_| ConfigError::Registry("registry string exceeds u32 byte length".into()))?;
        // SAFETY: `name_w` and `value_w` are NUL-terminated UTF-16 buffers with valid `byte_len`.
        let status = unsafe {
            RegSetValueExW(
                key.0,
                name_w.as_ptr(),
                0,
                REG_SZ,
                value_w.as_ptr().cast::<u8>(),
                byte_len,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(ConfigError::Registry(format!(
                "RegSetValueExW(HKCU\\{subkey}\\{value_name}) failed with Win32 error {status}"
            )));
        }
        Ok(())
    }

    pub(super) fn get_binary(
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<Vec<u8>>, ConfigError> {
        let Some(key) = open_key(subkey, KEY_QUERY_VALUE)? else {
            return Ok(None);
        };
        let name_w = encode_wide(value_name, "registry value name")?;

        let mut value_type: REG_VALUE_TYPE = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: Valid HKEY, NUL-terminated UTF-16 name, and valid out-pointers for size query.
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name_w.as_ptr(),
                ptr::null_mut(),
                &mut value_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        match status {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND => return Ok(None),
            code => {
                return Err(ConfigError::Registry(format!(
                    "RegQueryValueExW(HKCU\\{subkey}\\{value_name}) size query failed with Win32 error {code}"
                )));
            }
        }

        if value_type != REG_BINARY {
            return Err(ConfigError::Registry(format!(
                "expected REG_BINARY at HKCU\\{subkey}\\{value_name}, found registry type {value_type}"
            )));
        }
        if byte_len == 0 {
            return Ok(Some(Vec::new()));
        }

        for _ in 0..MAX_QUERY_RETRIES {
            let mut buf = vec![0u8; byte_len as usize];
            let mut actual_bytes = byte_len;
            let mut actual_type: REG_VALUE_TYPE = 0;
            // SAFETY: `buf` has length `actual_bytes` bytes for RegQueryValueExW to populate.
            let status = unsafe {
                RegQueryValueExW(
                    key.0,
                    name_w.as_ptr(),
                    ptr::null_mut(),
                    &mut actual_type,
                    buf.as_mut_ptr(),
                    &mut actual_bytes,
                )
            };
            match status {
                ERROR_SUCCESS => {
                    if actual_type != REG_BINARY {
                        return Err(ConfigError::Registry(format!(
                            "expected REG_BINARY at HKCU\\{subkey}\\{value_name}, found registry type {actual_type}"
                        )));
                    }
                    buf.truncate(actual_bytes as usize);
                    return Ok(Some(buf));
                }
                ERROR_MORE_DATA => {
                    byte_len = actual_bytes;
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                code => {
                    return Err(ConfigError::Registry(format!(
                        "RegQueryValueExW(HKCU\\{subkey}\\{value_name}) failed with Win32 error {code}"
                    )));
                }
            }
        }

        Err(ConfigError::Registry(format!(
            "RegQueryValueExW(HKCU\\{subkey}\\{value_name}) exceeded retry budget on ERROR_MORE_DATA"
        )))
    }

    pub(super) fn delete_value(subkey: &str, value_name: &str) -> Result<(), ConfigError> {
        let Some(key) = open_key(subkey, KEY_SET_VALUE)? else {
            return Ok(());
        };
        let name_w = encode_wide(value_name, "registry value name")?;
        // SAFETY: Valid HKEY and NUL-terminated UTF-16 value name.
        let status = unsafe { RegDeleteValueW(key.0, name_w.as_ptr()) };
        match status {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            code => Err(ConfigError::Registry(format!(
                "RegDeleteValueW(HKCU\\{subkey}\\{value_name}) failed with Win32 error {code}"
            ))),
        }
    }

    #[cfg(feature = "test-support")]
    pub(super) fn set_binary(
        subkey: &str,
        value_name: &str,
        bytes: &[u8],
    ) -> Result<(), ConfigError> {
        let key = create_key(subkey, KEY_SET_VALUE)?;
        let name_w = encode_wide(value_name, "registry value name")?;
        let byte_len = u32::try_from(bytes.len())
            .map_err(|_| ConfigError::Registry("registry binary exceeds u32 length".into()))?;
        let data_ptr = if bytes.is_empty() {
            ptr::null()
        } else {
            bytes.as_ptr()
        };
        // SAFETY: `name_w` is NUL-terminated UTF-16 and `data_ptr` is valid for `byte_len` bytes.
        let status = unsafe { RegSetValueExW(key.0, name_w.as_ptr(), 0, REG_BINARY, data_ptr, byte_len) };
        if status != ERROR_SUCCESS {
            return Err(ConfigError::Registry(format!(
                "RegSetValueExW(HKCU\\{subkey}\\{value_name}) failed with Win32 error {status}"
            )));
        }
        Ok(())
    }

    #[cfg(feature = "test-support")]
    pub(super) fn delete_test_root_tree(root_subkey: &str) -> Result<(), ConfigError> {
        const TEST_ROOT_PREFIX: &str = r"Software\DesktopWidgetsTest\";
        let normalized = root_subkey.trim_end_matches('\\');
        let prefix_matches = normalized
            .get(..TEST_ROOT_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(TEST_ROOT_PREFIX));
        let has_child_segment = normalized.len() > TEST_ROOT_PREFIX.len();
        if !prefix_matches || !has_child_segment {
            return Err(ConfigError::Registry(format!(
                "refusing to delete non-scratch registry root: HKCU\\{root_subkey}"
            )));
        }

        let root_w = encode_wide(normalized, "registry test root")?;
        // SAFETY: `root_w` is NUL-terminated UTF-16 under the scratch prefix.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, root_w.as_ptr()) };
        match status {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
            code => Err(ConfigError::Registry(format!(
                "RegDeleteTreeW(HKCU\\{normalized}) failed with Win32 error {code}"
            ))),
        }
    }
}

#[cfg(not(windows))]
mod win_registry {
    use crate::ConfigError;

    pub(super) fn get_string(
        _subkey: &str,
        _value_name: &str,
    ) -> Result<Option<String>, ConfigError> {
        Err(ConfigError::Registry(
            "Windows registry is unavailable on non-Windows hosts".into(),
        ))
    }

    pub(super) fn set_string(
        _subkey: &str,
        _value_name: &str,
        _value: &str,
    ) -> Result<(), ConfigError> {
        Err(ConfigError::Registry(
            "Windows registry is unavailable on non-Windows hosts".into(),
        ))
    }

    pub(super) fn get_binary(
        _subkey: &str,
        _value_name: &str,
    ) -> Result<Option<Vec<u8>>, ConfigError> {
        Err(ConfigError::Registry(
            "Windows registry is unavailable on non-Windows hosts".into(),
        ))
    }

    pub(super) fn delete_value(_subkey: &str, _value_name: &str) -> Result<(), ConfigError> {
        Err(ConfigError::Registry(
            "Windows registry is unavailable on non-Windows hosts".into(),
        ))
    }

    #[cfg(feature = "test-support")]
    pub(super) fn set_binary(
        _subkey: &str,
        _value_name: &str,
        _bytes: &[u8],
    ) -> Result<(), ConfigError> {
        Err(ConfigError::Registry(
            "Windows registry is unavailable on non-Windows hosts".into(),
        ))
    }

    #[cfg(feature = "test-support")]
    pub(super) fn delete_test_root_tree(_root_subkey: &str) -> Result<(), ConfigError> {
        Err(ConfigError::Registry(
            "Windows registry is unavailable on non-Windows hosts".into(),
        ))
    }
}

/// Real OS environment adapter used by the process-wide public free functions.
pub struct SystemEnv {
    registry: SystemRegistry,
}

impl SystemEnv {
    pub fn new() -> Self {
        Self {
            registry: SystemRegistry::new(),
        }
    }
}

impl Default for SystemEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigEnv for SystemEnv {
    fn current_exe(&self) -> Result<PathBuf, ConfigError> {
        std::env::current_exe()
            .map_err(|err| ConfigError::Io(format!("failed to resolve current_exe: {err}")))
    }

    fn roaming_app_data_dir(&self) -> Result<PathBuf, ConfigError> {
        resolve_roaming_app_data_dir()
    }

    fn registry(&self) -> &dyn RegistryStore {
        &self.registry
    }
}

#[cfg(windows)]
fn resolve_roaming_app_data_dir() -> Result<PathBuf, ConfigError> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_RoamingAppData, SHGetKnownFolderPath};

    let mut raw_path: *mut u16 = ptr::null_mut();
    // SAFETY: `FOLDERID_RoamingAppData` is a valid static KNOWNFOLDERID and `raw_path`
    // is a valid out-pointer; Windows allocates the returned buffer via CoTaskMemAlloc.
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_RoamingAppData,
            0,
            ptr::null_mut(),
            &mut raw_path,
        )
    };
    if hr < 0 {
        // SAFETY: `CoTaskMemFree` is safe to call with null or a COM-allocated pointer.
        unsafe { CoTaskMemFree(raw_path.cast()) };
        return Err(ConfigError::Io(format!(
            "SHGetKnownFolderPath(FOLDERID_RoamingAppData) failed with HRESULT 0x{:08X}",
            hr as u32
        )));
    }
    if raw_path.is_null() {
        return Err(ConfigError::Io(
            "SHGetKnownFolderPath(FOLDERID_RoamingAppData) returned null pointer".into(),
        ));
    }

    // SAFETY: `raw_path` is a non-null, NUL-terminated UTF-16 string allocated by COM.
    let path = unsafe {
        let mut len = 0usize;
        while *raw_path.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(raw_path, len);
        let os_string = OsString::from_wide(slice);
        CoTaskMemFree(raw_path.cast());
        PathBuf::from(os_string)
    };

    Ok(path)
}

#[cfg(not(windows))]
fn resolve_roaming_app_data_dir() -> Result<PathBuf, ConfigError> {
    std::env::var_os("APPDATA").map(PathBuf::from).ok_or_else(|| {
        ConfigError::Io("APPDATA environment variable is not set on non-Windows host".into())
    })
}

#[cfg(feature = "test-support")]
pub use test_doubles::{MemoryRegistry, TestEnv};

#[cfg(feature = "test-support")]
mod test_doubles {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use crate::ConfigError;

    use super::{ConfigEnv, RegistryStore};

    #[derive(Clone, Debug)]
    enum RegValue {
        String(String),
        Binary(Vec<u8>),
    }

    #[derive(Default)]
    struct MemoryRegistryState {
        entries: HashMap<(String, String), RegValue>,
        read_error: Option<String>,
        write_error: Option<String>,
    }

    /// In-memory [`RegistryStore`] double for black-box tests and fault injection.
    #[derive(Default)]
    pub struct MemoryRegistry {
        state: Mutex<MemoryRegistryState>,
    }

    impl MemoryRegistry {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn set_binary(&self, subkey: &str, value_name: &str, bytes: Vec<u8>) {
            let mut state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            state.entries.insert(
                (subkey.to_string(), value_name.to_string()),
                RegValue::Binary(bytes),
            );
        }

        pub fn set_read_error(&self, error: Option<String>) {
            let mut state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            state.read_error = error;
        }

        pub fn set_write_error(&self, error: Option<String>) {
            let mut state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            state.write_error = error;
        }
    }

    impl RegistryStore for MemoryRegistry {
        fn get_string(
            &self,
            subkey: &str,
            value_name: &str,
        ) -> Result<Option<String>, ConfigError> {
            let state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            if let Some(err) = &state.read_error {
                return Err(ConfigError::Registry(err.clone()));
            }
            match state
                .entries
                .get(&(subkey.to_string(), value_name.to_string()))
            {
                Some(RegValue::String(val)) => Ok(Some(val.clone())),
                Some(RegValue::Binary(_)) => Err(ConfigError::Registry(format!(
                    "expected REG_SZ at {subkey}\\{value_name}, found REG_BINARY"
                ))),
                None => Ok(None),
            }
        }

        fn set_string(
            &self,
            subkey: &str,
            value_name: &str,
            value: &str,
        ) -> Result<(), ConfigError> {
            let mut state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            if let Some(err) = &state.write_error {
                return Err(ConfigError::Registry(err.clone()));
            }
            state.entries.insert(
                (subkey.to_string(), value_name.to_string()),
                RegValue::String(value.to_string()),
            );
            Ok(())
        }

        fn get_binary(
            &self,
            subkey: &str,
            value_name: &str,
        ) -> Result<Option<Vec<u8>>, ConfigError> {
            let state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            if let Some(err) = &state.read_error {
                return Err(ConfigError::Registry(err.clone()));
            }
            match state
                .entries
                .get(&(subkey.to_string(), value_name.to_string()))
            {
                Some(RegValue::Binary(bytes)) => Ok(Some(bytes.clone())),
                Some(RegValue::String(_)) => Err(ConfigError::Registry(format!(
                    "expected REG_BINARY at {subkey}\\{value_name}, found REG_SZ"
                ))),
                None => Ok(None),
            }
        }

        fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), ConfigError> {
            let mut state = self.state.lock().expect("MemoryRegistry mutex poisoned");
            if let Some(err) = &state.write_error {
                return Err(ConfigError::Registry(err.clone()));
            }
            state
                .entries
                .remove(&(subkey.to_string(), value_name.to_string()));
            Ok(())
        }
    }

    /// Configurable [`ConfigEnv`] helper backed by real directories and an injectable registry.
    pub struct TestEnv {
        exe_path: PathBuf,
        roaming_app_data_dir: PathBuf,
        registry: Box<dyn RegistryStore>,
    }

    impl TestEnv {
        pub fn new(exe_path: PathBuf, roaming_app_data_dir: PathBuf) -> Self {
            Self {
                exe_path,
                roaming_app_data_dir,
                registry: Box::new(MemoryRegistry::new()),
            }
        }

        pub fn with_registry<R: RegistryStore + 'static>(
            exe_path: PathBuf,
            roaming_app_data_dir: PathBuf,
            registry: R,
        ) -> Self {
            Self {
                exe_path,
                roaming_app_data_dir,
                registry: Box::new(registry),
            }
        }
    }

    impl ConfigEnv for TestEnv {
        fn current_exe(&self) -> Result<PathBuf, ConfigError> {
            Ok(self.exe_path.clone())
        }

        fn roaming_app_data_dir(&self) -> Result<PathBuf, ConfigError> {
            Ok(self.roaming_app_data_dir.clone())
        }

        fn registry(&self) -> &dyn RegistryStore {
            self.registry.as_ref()
        }
    }
}
