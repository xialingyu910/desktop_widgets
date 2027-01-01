//! `CfgMgr32` `D0` power-state gating and vendor-extensible GPU thermal probing.
//!
//! v1 ships the NVIDIA NVML thin-FFI adapter (`LoadLibraryW("nvml.dll")` +
//! `GetProcAddress`) behind the [`GpuThermalProbe`] trait so future AMD ADLX /
//! Intel IGCL providers can plug into the same `D0`-gated pipeline.

use crate::probes::{
    GpuPowerStateProbe, GpuThermalProbe, GpuThermalTarget, NvmlBackend, NvmlLoadError, ProbeError,
};

pub(crate) const NVIDIA_VENDOR_ID: u32 = 0x10DE;
pub(crate) const NVML_ERROR_NO_PERMISSION: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NvmlSessionState {
    /// Not yet probed in this `MetricsSampler` session.
    Uninitialized,
    /// `nvml.dll` loaded, symbols resolved, and `nvmlInit_v2` succeeded.
    Ready,
    /// `nvml.dll` missing, symbol mismatch, or unrecoverable init failure.
    /// Never retried for the remainder of the session.
    PermanentlyUnavailable,
    /// `nvmlInit_v2` failed with `NVML_ERROR_NO_PERMISSION`.
    /// Never retried for the remainder of the session.
    PermanentlyPermissionRestricted,
}

/// One-shot session-probed NVIDIA NVML thermal adapter.
pub(crate) struct NvidiaNvmlThermalProbe {
    backend: Box<dyn NvmlBackend>,
    state: NvmlSessionState,
}

impl NvidiaNvmlThermalProbe {
    pub(crate) fn new(backend: Box<dyn NvmlBackend>) -> Self {
        Self {
            backend,
            state: NvmlSessionState::Uninitialized,
        }
    }

    pub(crate) fn native() -> Self {
        Self::new(native_nvml_backend())
    }
}

impl GpuThermalProbe for NvidiaNvmlThermalProbe {
    fn supports(&self, target: &GpuThermalTarget) -> bool {
        target.vendor_id == NVIDIA_VENDOR_ID
    }

    fn read_temperature_celsius(&mut self, target: &GpuThermalTarget) -> Result<f32, ProbeError> {
        let pci_bdf = target
            .pci_bdf
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProbeError::Unavailable("missing PCI BDF for active NVIDIA GPU".into())
            })?;

        match self.state {
            NvmlSessionState::PermanentlyUnavailable => {
                return Err(ProbeError::Unavailable(
                    "NVML permanently unavailable for this session".into(),
                ));
            }
            NvmlSessionState::PermanentlyPermissionRestricted => {
                return Err(ProbeError::PermissionRestricted);
            }
            NvmlSessionState::Uninitialized => match self.backend.load_and_init() {
                Ok(()) => {
                    self.state = NvmlSessionState::Ready;
                }
                Err(NvmlLoadError::InitFailed(NVML_ERROR_NO_PERMISSION)) => {
                    self.state = NvmlSessionState::PermanentlyPermissionRestricted;
                    return Err(ProbeError::PermissionRestricted);
                }
                Err(err) => {
                    self.state = NvmlSessionState::PermanentlyUnavailable;
                    return Err(ProbeError::Unavailable(format!(
                        "NVML session probe failed: {err:?}"
                    )));
                }
            },
            NvmlSessionState::Ready => {}
        }

        self.backend.read_temperature_by_pci_bdf(pci_bdf)
    }
}

pub(crate) fn native_gpu_power_state_probe() -> Box<dyn GpuPowerStateProbe> {
    #[cfg(windows)]
    {
        Box::new(win32_power::Win32GpuPowerStateProbe)
    }
    #[cfg(not(windows))]
    {
        Box::new(UnsupportedGpuPowerStateProbe)
    }
}

pub(crate) fn native_nvml_backend() -> Box<dyn NvmlBackend> {
    #[cfg(windows)]
    {
        Box::new(win32_nvml::Win32NvmlBackend::default())
    }
    #[cfg(not(windows))]
    {
        Box::new(UnsupportedNvmlBackend)
    }
}

pub(crate) fn native_thermal_probes() -> Vec<Box<dyn GpuThermalProbe>> {
    vec![Box::new(NvidiaNvmlThermalProbe::native())]
}

#[cfg(not(windows))]
struct UnsupportedGpuPowerStateProbe;

#[cfg(not(windows))]
impl GpuPowerStateProbe for UnsupportedGpuPowerStateProbe {
    fn query_power_state(
        &mut self,
        _pnp_instance_id: &str,
    ) -> Result<crate::probes::GpuPowerState, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(not(windows))]
struct UnsupportedNvmlBackend;

#[cfg(not(windows))]
impl NvmlBackend for UnsupportedNvmlBackend {
    fn load_and_init(&mut self) -> Result<(), NvmlLoadError> {
        Err(NvmlLoadError::LibraryMissing("non-windows host".into()))
    }

    fn read_temperature_by_pci_bdf(&mut self, _pci_bdf: &str) -> Result<f32, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(windows)]
mod win32_power {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
    };
    use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_PowerData, DEVPROP_TYPE_BINARY};
    use windows_sys::Win32::System::Power::{CM_POWER_DATA, PowerDeviceD0};

    use crate::pdh::win32::to_wide_null;
    use crate::probes::{GpuPowerState, GpuPowerStateProbe, ProbeError};

    pub(super) struct Win32GpuPowerStateProbe;

    impl GpuPowerStateProbe for Win32GpuPowerStateProbe {
        fn query_power_state(
            &mut self,
            pnp_instance_id: &str,
        ) -> Result<GpuPowerState, ProbeError> {
            let trimmed = pnp_instance_id.trim();
            if trimmed.is_empty() {
                return Err(ProbeError::Unavailable(
                    "empty PnP device instance ID".into(),
                ));
            }

            let mut wide = to_wide_null(trimmed);
            let mut devinst: u32 = 0;
            // SAFETY: `wide` is NUL-terminated UTF-16 and `devinst` receives the node handle.
            let cr = unsafe {
                CM_Locate_DevNodeW(&mut devinst, wide.as_mut_ptr(), CM_LOCATE_DEVNODE_NORMAL)
            };
            if cr != CR_SUCCESS {
                return Err(ProbeError::Unavailable(format!(
                    "CM_Locate_DevNodeW failed with CR={cr}"
                )));
            }

            let mut power_data: CM_POWER_DATA = unsafe { std::mem::zeroed() };
            let mut prop_type: u32 = 0;
            let mut size = std::mem::size_of::<CM_POWER_DATA>() as u32;

            // SAFETY: `power_data` is a writable `CM_POWER_DATA` struct matching `size`.
            let cr = unsafe {
                CM_Get_DevNode_PropertyW(
                    devinst,
                    &DEVPKEY_Device_PowerData,
                    &mut prop_type,
                    (&mut power_data as *mut CM_POWER_DATA) as *mut u8,
                    &mut size,
                    0,
                )
            };

            if cr != CR_SUCCESS {
                return Err(ProbeError::Unavailable(format!(
                    "CM_Get_DevNode_PropertyW(DEVPKEY_Device_PowerData) failed with CR={cr}"
                )));
            }
            if prop_type != DEVPROP_TYPE_BINARY
                || (size as usize) < std::mem::size_of::<CM_POWER_DATA>()
            {
                return Err(ProbeError::Unavailable(format!(
                    "unexpected DEVPKEY_Device_PowerData type={prop_type} size={size}"
                )));
            }

            if power_data.PD_MostRecentPowerState == PowerDeviceD0 {
                Ok(GpuPowerState::D0)
            } else {
                Ok(GpuPowerState::LowPower)
            }
        }
    }
}

#[cfg(windows)]
mod win32_nvml {
    use std::ffi::{CString, c_char, c_void};
    use std::ptr;

    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    use crate::gpu_thermal::NVML_ERROR_NO_PERMISSION;
    use crate::pdh::win32::to_wide_null;
    use crate::probes::{NvmlBackend, NvmlLoadError, ProbeError};

    const NVML_SUCCESS: u32 = 0;
    const NVML_TEMPERATURE_GPU: u32 = 0;

    type NvmlDevice = *mut c_void;
    type NvmlInitV2Fn = unsafe extern "C" fn() -> u32;
    type NvmlShutdownFn = unsafe extern "C" fn() -> u32;
    type NvmlDeviceGetHandleByPciBusIdV2Fn =
        unsafe extern "C" fn(pci_bus_id: *const c_char, device: *mut NvmlDevice) -> u32;
    type NvmlDeviceGetTemperatureFn =
        unsafe extern "C" fn(device: NvmlDevice, sensor_type: u32, temp: *mut u32) -> u32;

    struct LoadedNvml {
        module: HMODULE,
        shutdown: NvmlShutdownFn,
        get_handle_by_pci_bus_id: NvmlDeviceGetHandleByPciBusIdV2Fn,
        get_temperature: NvmlDeviceGetTemperatureFn,
    }

    // SAFETY: `LoadedNvml` owns its `HMODULE` exclusively and all NVML functions are thread-safe.
    unsafe impl Send for LoadedNvml {}

    impl Drop for LoadedNvml {
        fn drop(&mut self) {
            // SAFETY: `self.module` is a live `nvml.dll` module with initialized NVML session.
            unsafe {
                let _ = (self.shutdown)();
                FreeLibrary(self.module);
            }
        }
    }

    #[derive(Default)]
    pub(super) struct Win32NvmlBackend {
        loaded: Option<LoadedNvml>,
    }

    impl NvmlBackend for Win32NvmlBackend {
        fn load_and_init(&mut self) -> Result<(), NvmlLoadError> {
            if self.loaded.is_some() {
                return Ok(());
            }

            let dll_name = to_wide_null("nvml.dll");
            // SAFETY: `dll_name` is a valid NUL-terminated UTF-16 string. Restricting the
            // search order to System32 prevents untrusted `nvml.dll` hijacking from the
            // application directory, CWD, or `PATH` (CWE-427).
            let module = unsafe {
                LoadLibraryExW(
                    dll_name.as_ptr(),
                    ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if module.is_null() {
                return Err(NvmlLoadError::LibraryMissing(
                    "LoadLibraryExW(\"nvml.dll\", LOAD_LIBRARY_SEARCH_SYSTEM32) returned null"
                        .into(),
                ));
            }

            let resolve_result = (|| -> Result<(NvmlInitV2Fn, LoadedNvml), NvmlLoadError> {
                let init_fn: NvmlInitV2Fn = resolve_symbol(module, b"nvmlInit_v2\0")?;
                let shutdown: NvmlShutdownFn = resolve_symbol(module, b"nvmlShutdown\0")?;
                let get_handle_by_pci_bus_id: NvmlDeviceGetHandleByPciBusIdV2Fn =
                    resolve_symbol(module, b"nvmlDeviceGetHandleByPciBusId_v2\0")?;
                let get_temperature: NvmlDeviceGetTemperatureFn =
                    resolve_symbol(module, b"nvmlDeviceGetTemperature\0")?;

                Ok((
                    init_fn,
                    LoadedNvml {
                        module,
                        shutdown,
                        get_handle_by_pci_bus_id,
                        get_temperature,
                    },
                ))
            })();

            let (init_fn, loaded) = match resolve_result {
                Ok(pair) => pair,
                Err(err) => {
                    // SAFETY: `module` was returned by `LoadLibraryExW` and not yet wrapped in `LoadedNvml`.
                    unsafe {
                        FreeLibrary(module);
                    }
                    return Err(err);
                }
            };

            // SAFETY: `init_fn` was resolved from `nvml.dll`.
            let rc = unsafe { init_fn() };
            if rc != NVML_SUCCESS {
                // `loaded` is not initialized, so avoid calling `nvmlShutdown` on drop.
                let module_to_free = loaded.module;
                std::mem::forget(loaded);
                // SAFETY: `module_to_free` was returned by `LoadLibraryExW`.
                unsafe {
                    FreeLibrary(module_to_free);
                }
                return Err(NvmlLoadError::InitFailed(rc));
            }

            self.loaded = Some(loaded);
            Ok(())
        }

        fn read_temperature_by_pci_bdf(&mut self, pci_bdf: &str) -> Result<f32, ProbeError> {
            let Some(loaded) = self.loaded.as_ref() else {
                return Err(ProbeError::Unavailable("NVML not initialized".into()));
            };

            let c_bdf = CString::new(pci_bdf)
                .map_err(|_| ProbeError::Unavailable("PCI BDF contains interior NUL".into()))?;

            let mut device: NvmlDevice = ptr::null_mut();
            // SAFETY: `c_bdf` is NUL-terminated and `device` receives the opaque NVML handle.
            let rc = unsafe { (loaded.get_handle_by_pci_bus_id)(c_bdf.as_ptr(), &mut device) };
            if rc == NVML_ERROR_NO_PERMISSION {
                return Err(ProbeError::PermissionRestricted);
            }
            if rc != NVML_SUCCESS || device.is_null() {
                return Err(ProbeError::Unavailable(format!(
                    "nvmlDeviceGetHandleByPciBusId_v2 failed with code {rc}"
                )));
            }

            let mut temp_c: u32 = 0;
            // SAFETY: `device` is a valid NVML device handle and `temp_c` is writable.
            let rc = unsafe { (loaded.get_temperature)(device, NVML_TEMPERATURE_GPU, &mut temp_c) };
            if rc == NVML_ERROR_NO_PERMISSION {
                return Err(ProbeError::PermissionRestricted);
            }
            if rc != NVML_SUCCESS {
                return Err(ProbeError::Unavailable(format!(
                    "nvmlDeviceGetTemperature failed with code {rc}"
                )));
            }

            Ok(temp_c as f32)
        }
    }

    fn resolve_symbol<F>(module: HMODULE, name_with_nul: &[u8]) -> Result<F, NvmlLoadError> {
        // SAFETY: `module` is a valid loaded library and `name_with_nul` is NUL-terminated ASCII.
        let proc = unsafe { GetProcAddress(module, name_with_nul.as_ptr()) };
        match proc {
            Some(f) => {
                // SAFETY: Caller specifies the exact C ABI function pointer type matching the symbol.
                Ok(unsafe { std::mem::transmute_copy(&f) })
            }
            None => {
                let name = String::from_utf8_lossy(
                    name_with_nul.strip_suffix(b"\0").unwrap_or(name_with_nul),
                );
                Err(NvmlLoadError::SymbolMissing(name.into_owned()))
            }
        }
    }
}
