use std::path::PathBuf;

use crate::ConfigError;

/// Abstract registry backend under a configurable `HKCU` root subkey.
///
/// Subkey paths passed to methods are relative to the adapter's root
/// (in production: `Software\Microsoft\Windows\CurrentVersion`).
#[cfg_attr(not(feature = "test-support"), allow(dead_code))]
pub trait RegistryStore: Send + Sync {
    fn get_string(&self, subkey: &str, value_name: &str) -> Result<Option<String>, ConfigError>;
    fn set_string(&self, subkey: &str, value_name: &str, value: &str) -> Result<(), ConfigError>;
    fn get_binary(&self, subkey: &str, value_name: &str) -> Result<Option<Vec<u8>>, ConfigError>;
    fn delete_value(&self, subkey: &str, value_name: &str) -> Result<(), ConfigError>;
}

/// External OS view injected into [`crate::service::ConfigService`].
///
/// Supplies only the current executable path, Roaming AppData directory, and
/// registry backend; filesystem operations always run against the real OS.
pub trait ConfigEnv: Send + Sync {
    fn current_exe(&self) -> Result<PathBuf, ConfigError>;
    fn roaming_app_data_dir(&self) -> Result<PathBuf, ConfigError>;
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    fn registry(&self) -> &dyn RegistryStore;
}

/// Placeholder real registry adapter (implemented in ticket #36).
struct SystemRegistry;

impl RegistryStore for SystemRegistry {
    fn get_string(&self, _subkey: &str, _value_name: &str) -> Result<Option<String>, ConfigError> {
        todo!("C-03@v1: Windows registry adapter (#36)")
    }

    fn set_string(
        &self,
        _subkey: &str,
        _value_name: &str,
        _value: &str,
    ) -> Result<(), ConfigError> {
        todo!("C-03@v1: Windows registry adapter (#36)")
    }

    fn get_binary(&self, _subkey: &str, _value_name: &str) -> Result<Option<Vec<u8>>, ConfigError> {
        todo!("C-03@v1: Windows registry adapter (#36)")
    }

    fn delete_value(&self, _subkey: &str, _value_name: &str) -> Result<(), ConfigError> {
        todo!("C-03@v1: Windows registry adapter (#36)")
    }
}

/// Real OS environment adapter used by the process-wide public free functions.
pub struct SystemEnv {
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    registry: SystemRegistry,
}

impl SystemEnv {
    pub fn new() -> Self {
        Self {
            registry: SystemRegistry,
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
