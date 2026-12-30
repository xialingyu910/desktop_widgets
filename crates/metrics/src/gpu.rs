//! GPU enumeration, selection/fallback, utilization, and dedicated VRAM channel.

use std::collections::HashMap;
use std::time::Instant;

use contracts::{GpuDescriptor, GpuMetrics, MetricValue};

use crate::gpu_thermal::NVIDIA_VENDOR_ID;
use crate::pdh::{PdhChannelState, PdhPollOutcome, PdhPollTarget};
use crate::probes::{
    GpuAdapterInfo, GpuDiscoveryProbe, GpuLuid, GpuPdhProbe, GpuPdhSample, GpuPowerState,
    GpuPowerStateProbe, GpuThermalProbe, GpuThermalTarget, ProbeError, sanitize_percent,
    sanitize_temperature_celsius,
};

const DISCRETE_VRAM_FALLBACK_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB

impl PdhPollTarget for dyn GpuPdhProbe {
    type Output = GpuPdhSample;

    fn open(&mut self) -> Result<(), ProbeError> {
        GpuPdhProbe::open(self)
    }

    fn close(&mut self) {
        GpuPdhProbe::close(self)
    }

    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
        GpuPdhProbe::collect(self)
    }
}

/// Normalized hardware GPU metadata retained by [`GpuChannel`].
///
/// Carries `luid`, `vendor_id`, `pnp_instance_id`, and `pci_bdf` so thermal
/// probes (`CfgMgr32` `D0`-gated NVML and future vendor providers) can bind
/// directly to the active GPU without re-querying DXGI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedGpu {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) is_discrete: bool,
    pub(crate) luid: GpuLuid,
    pub(crate) vendor_id: u32,
    pub(crate) dedicated_vram_bytes: u64,
    pub(crate) pnp_instance_id: Option<String>,
    pub(crate) pci_bdf: Option<String>,
}

impl ResolvedGpu {
    fn to_descriptor(&self) -> GpuDescriptor {
        GpuDescriptor {
            id: self.id.clone(),
            name: self.name.clone(),
            is_discrete: self.is_discrete,
        }
    }
}

pub(crate) struct GpuChannel {
    selected_gpu_id: Option<String>,
    discovery_probe: Box<dyn GpuDiscoveryProbe>,
    pdh_probe: Box<dyn GpuPdhProbe>,
    power_state_probe: Box<dyn GpuPowerStateProbe>,
    thermal_probes: Vec<Box<dyn GpuThermalProbe>>,
    pdh_state: PdhChannelState,
    gpus: Vec<ResolvedGpu>,
    discovery_permission_restricted: bool,
    setup_ok: bool,
}

impl GpuChannel {
    pub(crate) fn new(
        selected_gpu_id: Option<String>,
        mut discovery_probe: Box<dyn GpuDiscoveryProbe>,
        mut pdh_probe: Box<dyn GpuPdhProbe>,
        power_state_probe: Box<dyn GpuPowerStateProbe>,
        thermal_probes: Vec<Box<dyn GpuThermalProbe>>,
    ) -> Self {
        let (gpus, discovery_ok, discovery_permission_restricted) =
            match discovery_probe.enumerate_adapters() {
                Ok(raw) => (resolve_hardware_gpus(raw), true, false),
                Err(ProbeError::PermissionRestricted) => (Vec::new(), false, true),
                Err(_) => (Vec::new(), false, false),
            };

        let pdh_open = if gpus.is_empty() {
            Err(ProbeError::Unavailable("no hardware GPU present".into()))
        } else {
            pdh_probe.open()
        };
        let pdh_ok = pdh_open.is_ok();
        let pdh_state = PdhChannelState::new(pdh_ok, pdh_open.as_ref().err());

        Self {
            selected_gpu_id,
            discovery_probe,
            pdh_probe,
            power_state_probe,
            thermal_probes,
            pdh_state,
            gpus,
            discovery_permission_restricted,
            setup_ok: discovery_ok,
        }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        self.setup_ok
    }

    /// Returns the currently active GPU metadata, if any hardware GPU is present.
    ///
    /// Resolves a manual `selected_gpu_id` when present; if it is absent (e.g.
    /// disconnected or reset), falls back at runtime to the primary discrete
    /// GPU (then integrated GPU) without mutating `selected_gpu_id`.
    pub(crate) fn active_gpu(&self) -> Option<&ResolvedGpu> {
        if let Some(target_id) = self.selected_gpu_id.as_deref().map(str::trim)
            && !target_id.is_empty()
            && let Some(matched) = self
                .gpus
                .iter()
                .find(|gpu| gpu.id.eq_ignore_ascii_case(target_id))
        {
            return Some(matched);
        }

        select_auto_gpu(&self.gpus)
    }

    pub(crate) fn sample(
        &mut self,
        now: Instant,
        dt_valid: bool,
    ) -> (MetricValue<GpuMetrics>, Vec<GpuDescriptor>) {
        let descriptors: Vec<GpuDescriptor> =
            self.gpus.iter().map(ResolvedGpu::to_descriptor).collect();

        let Some(active) = self.active_gpu().cloned() else {
            let value = if self.discovery_permission_restricted {
                MetricValue::PermissionRestricted
            } else {
                MetricValue::Unsupported
            };
            return (value, descriptors);
        };

        let vram_total_bytes = if active.dedicated_vram_bytes > 0 {
            MetricValue::Available(active.dedicated_vram_bytes)
        } else {
            MetricValue::Unsupported
        };

        let (usage_percent, vram_used_bytes) =
            match self.pdh_state.poll(now, self.pdh_probe.as_mut()) {
                PdhPollOutcome::Value(sample) => {
                    let usage = if !dt_valid {
                        MetricValue::Unsupported
                    } else if sample.engine_permission_restricted {
                        MetricValue::PermissionRestricted
                    } else {
                        aggregate_gpu_usage(&sample, active.luid)
                    };

                    let vram_used = if sample.memory_permission_restricted {
                        MetricValue::PermissionRestricted
                    } else {
                        aggregate_gpu_vram_used(&sample, active.luid)
                    };

                    (usage, vram_used)
                }
                PdhPollOutcome::BaselineEstablished => {
                    (MetricValue::Unsupported, MetricValue::Unsupported)
                }
                PdhPollOutcome::InBackoff {
                    permission_restricted: true,
                } => (
                    MetricValue::PermissionRestricted,
                    MetricValue::PermissionRestricted,
                ),
                PdhPollOutcome::InBackoff {
                    permission_restricted: false,
                } => (MetricValue::Unsupported, MetricValue::Unsupported),
            };

        let temperature_celsius = self.sample_temperature(&active);

        let metrics = GpuMetrics {
            active_gpu_id: Some(active.id),
            active_gpu_name: Some(active.name),
            usage_percent,
            vram_used_bytes,
            vram_total_bytes,
            temperature_celsius,
        };

        (MetricValue::Available(metrics), descriptors)
    }

    fn sample_temperature(&mut self, active: &ResolvedGpu) -> MetricValue<f32> {
        let target = GpuThermalTarget {
            vendor_id: active.vendor_id,
            pnp_instance_id: active.pnp_instance_id.clone(),
            pci_bdf: active.pci_bdf.clone(),
        };

        let Some(probe) = self
            .thermal_probes
            .iter_mut()
            .find(|probe| probe.supports(&target))
        else {
            return MetricValue::Unsupported;
        };

        // Conservative `CfgMgr32` `D0` gate: any missing PnP ID, non-`D0` state,
        // or query error skips thermal polling so a sleeping dGPU is never woken.
        let Some(pnp_id) = active.pnp_instance_id.as_deref() else {
            return MetricValue::Unsupported;
        };
        match self.power_state_probe.query_power_state(pnp_id) {
            Ok(GpuPowerState::D0) => {}
            Ok(GpuPowerState::LowPower) | Err(_) => return MetricValue::Unsupported,
        }

        match probe.read_temperature_celsius(&target) {
            Ok(temp) => match sanitize_temperature_celsius(temp) {
                Some(clean) => MetricValue::Available(clean),
                None => MetricValue::Unsupported,
            },
            Err(ProbeError::PermissionRestricted) => MetricValue::PermissionRestricted,
            Err(ProbeError::Unavailable(_) | ProbeError::NeedsBaseline) => MetricValue::Unsupported,
        }
    }

    pub(crate) fn reset_baseline(&mut self) {
        self.pdh_state.reset_baseline_and_backoff();
    }

    pub(crate) fn update_selection(&mut self, selected_gpu_id: Option<String>) {
        self.selected_gpu_id = selected_gpu_id;
    }

    pub(crate) fn refresh_devices(&mut self) {
        match self.discovery_probe.enumerate_adapters() {
            Ok(raw) => {
                self.gpus = resolve_hardware_gpus(raw);
                self.discovery_permission_restricted = false;
            }
            Err(ProbeError::PermissionRestricted) => {
                self.gpus.clear();
                self.discovery_permission_restricted = true;
            }
            Err(_) => {
                self.gpus.clear();
                self.discovery_permission_restricted = false;
            }
        }
        self.pdh_state.clear_backoff();
    }
}

fn aggregate_gpu_usage(sample: &GpuPdhSample, luid: GpuLuid) -> MetricValue<f32> {
    let mut per_engine: HashMap<String, f64> = HashMap::new();

    for entry in &sample.engine_entries {
        if entry.luid != luid || !entry.utilization_percent.is_finite() {
            continue;
        }
        let key = entry.engine_type.to_ascii_lowercase();
        *per_engine.entry(key).or_insert(0.0) += entry.utilization_percent;
    }

    if per_engine.is_empty() {
        return MetricValue::Unsupported;
    }

    let max_sum = per_engine
        .into_values()
        .fold(f64::NEG_INFINITY, f64::max);

    match sanitize_percent(max_sum) {
        Some(pct) => MetricValue::Available(pct),
        None => MetricValue::Unsupported,
    }
}

fn aggregate_gpu_vram_used(sample: &GpuPdhSample, luid: GpuLuid) -> MetricValue<u64> {
    let mut total: u64 = 0;
    let mut found = false;

    for entry in &sample.memory_entries {
        if entry.luid != luid {
            continue;
        }
        total = total.saturating_add(entry.dedicated_used_bytes);
        found = true;
    }

    if found {
        MetricValue::Available(total)
    } else {
        MetricValue::Unsupported
    }
}

fn resolve_hardware_gpus(raw: Vec<GpuAdapterInfo>) -> Vec<ResolvedGpu> {
    raw.into_iter()
        .filter(|adapter| !adapter.is_software)
        .enumerate()
        .map(|(ordinal, adapter)| {
            let pnp_instance_id = adapter
                .pnp_instance_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_uppercase());

            let id = pnp_instance_id.clone().unwrap_or_else(|| {
                format!(
                    "ven_{:04x}_dev_{:04x}_subsys_{:08x}_rev_{:02x}_{}",
                    adapter.vendor_id,
                    adapter.device_id,
                    adapter.subsys_id,
                    adapter.revision,
                    ordinal
                )
            });

            let is_discrete = classify_discrete(&adapter);

            ResolvedGpu {
                id,
                name: adapter.name.trim().to_string(),
                is_discrete,
                luid: adapter.luid,
                vendor_id: adapter.vendor_id,
                dedicated_vram_bytes: adapter.dedicated_vram_bytes,
                pnp_instance_id,
                pci_bdf: adapter.pci_bdf,
            }
        })
        .collect()
}

fn classify_discrete(adapter: &GpuAdapterInfo) -> bool {
    if adapter.vendor_id == NVIDIA_VENDOR_ID {
        return true;
    }
    if let Some(bus) = adapter.pci_bus {
        return bus > 0;
    }
    adapter.dedicated_vram_bytes >= DISCRETE_VRAM_FALLBACK_BYTES
}

/// Auto-selects the primary discrete GPU (largest `dedicated_vram_bytes`,
/// breaking ties by enumeration order), falling back to the first integrated
/// GPU when no discrete GPU is present.
fn select_auto_gpu(gpus: &[ResolvedGpu]) -> Option<&ResolvedGpu> {
    let mut best_discrete: Option<&ResolvedGpu> = None;
    for gpu in gpus.iter().filter(|g| g.is_discrete) {
        match best_discrete {
            None => best_discrete = Some(gpu),
            // Strictly greater (`>`) preserves enumeration order on ties.
            Some(best) if gpu.dedicated_vram_bytes > best.dedicated_vram_bytes => {
                best_discrete = Some(gpu);
            }
            Some(_) => {}
        }
    }

    best_discrete.or_else(|| gpus.first())
}

/// Parses a PDH `GPU Engine` instance name such as
/// `pid_1234_luid_0x00000000_0x00012ABC_phys_0_eng_0_engtype_3D`
/// into `(GpuLuid, engine_type)`.
pub(crate) fn parse_gpu_engine_instance(instance: &str) -> Option<(GpuLuid, String)> {
    let luid = parse_luid_from_instance(instance)?;
    let lower = instance.to_ascii_lowercase();
    let idx = lower.find("_engtype_")?;
    let engine_type = &instance[idx + "_engtype_".len()..];
    if engine_type.is_empty() {
        return None;
    }
    Some((luid, engine_type.to_string()))
}

/// Parses a PDH `GPU Adapter Memory` instance name such as
/// `luid_0x00000000_0x00012ABC_phys_0` into `GpuLuid`.
pub(crate) fn parse_gpu_memory_instance(instance: &str) -> Option<GpuLuid> {
    parse_luid_from_instance(instance)
}

fn parse_luid_from_instance(instance: &str) -> Option<GpuLuid> {
    let lower = instance.to_ascii_lowercase();
    let start = if lower.starts_with("luid_0x") {
        "luid_0x".len()
    } else {
        lower.find("_luid_0x")? + "_luid_0x".len()
    };

    let rest = &lower[start..];
    let sep = rest.find("_0x")?;
    let high_hex = &rest[..sep];
    let after_low_prefix = &rest[sep + "_0x".len()..];
    let low_hex = after_low_prefix
        .split('_')
        .next()
        .filter(|s| !s.is_empty())?;

    let high = u32::from_str_radix(high_hex, 16).ok()? as i32;
    let low = u32::from_str_radix(low_hex, 16).ok()?;
    Some(GpuLuid { high, low })
}

/// Parses PCI vendor/device/subsys/rev hex tokens from a PnP Device Instance ID
/// such as `PCI\VEN_10DE&DEV_2684&SUBSYS_12345678&REV_A1\4&...`.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PnpPciIds {
    pub(crate) vendor_id: u32,
    pub(crate) device_id: u32,
    pub(crate) subsys_id: Option<u32>,
    pub(crate) revision: Option<u32>,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_pnp_pci_ids(instance_id: &str) -> Option<PnpPciIds> {
    let upper = instance_id.to_ascii_uppercase();
    let vendor_id = extract_hex_token(&upper, "VEN_")?;
    let device_id = extract_hex_token(&upper, "DEV_")?;
    let subsys_id = extract_hex_token(&upper, "SUBSYS_");
    let revision = extract_hex_token(&upper, "REV_");
    Some(PnpPciIds {
        vendor_id,
        device_id,
        subsys_id,
        revision,
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn extract_hex_token(haystack: &str, prefix: &str) -> Option<u32> {
    let start = haystack.find(prefix)? + prefix.len();
    let hex: String = haystack[start..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    if hex.is_empty() {
        return None;
    }
    u32::from_str_radix(&hex, 16).ok()
}

#[cfg(windows)]
pub(crate) fn native_gpu_discovery_probe() -> Box<dyn GpuDiscoveryProbe> {
    Box::new(Win32GpuDiscoveryProbe)
}

#[cfg(not(windows))]
pub(crate) fn native_gpu_discovery_probe() -> Box<dyn GpuDiscoveryProbe> {
    Box::new(UnsupportedGpuDiscoveryProbe)
}

#[cfg(windows)]
pub(crate) fn native_gpu_pdh_probe() -> Box<dyn GpuPdhProbe> {
    Box::new(Win32GpuPdhProbe::default())
}

#[cfg(not(windows))]
pub(crate) fn native_gpu_pdh_probe() -> Box<dyn GpuPdhProbe> {
    Box::new(UnsupportedGpuPdhProbe)
}

#[cfg(not(windows))]
struct UnsupportedGpuDiscoveryProbe;

#[cfg(not(windows))]
impl GpuDiscoveryProbe for UnsupportedGpuDiscoveryProbe {
    fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(not(windows))]
struct UnsupportedGpuPdhProbe;

#[cfg(not(windows))]
impl GpuPdhProbe for UnsupportedGpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }

    fn close(&mut self) {}

    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(windows)]
struct Win32GpuDiscoveryProbe;

#[cfg(windows)]
impl GpuDiscoveryProbe for Win32GpuDiscoveryProbe {
    fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError> {
        win32_dxgi::enumerate_dxgi_adapters()
    }
}

#[cfg(windows)]
mod win32_dxgi {
    use std::ffi::c_void;
    use std::ptr;

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_PropertyW,
        CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_LOCATE_DEVNODE_NORMAL,
        CM_Locate_DevNodeW, CR_SUCCESS,
    };
    use windows_sys::Win32::Devices::Properties::{
        DEVPROP_TYPE_UINT32, DEVPKEY_Device_Address, DEVPKEY_Device_BusNumber,
    };
    use windows_sys::Win32::Foundation::LUID;
    use windows_sys::core::{GUID, HRESULT};

    use crate::gpu::{PnpPciIds, parse_pnp_pci_ids};
    use crate::pdh::win32::to_wide_null;
    use crate::probes::{GpuAdapterInfo, GpuLuid, ProbeError};

    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
    const DXGI_ERROR_NOT_FOUND: HRESULT = 0x887A_0002_u32 as i32;

    #[repr(C)]
    struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        subsys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: LUID,
        flags: u32,
    }

    #[link(name = "dxgi")]
    unsafe extern "system" {
        fn CreateDXGIFactory1(riid: *const GUID, pp_factory: *mut *mut c_void) -> HRESULT;
    }

    // IID_IDXGIFactory1 = {770aae78-f26f-4dba-a829-253c83d1b387}
    const IID_IDXGIFACTORY1: GUID = GUID {
        data1: 0x770aae78,
        data2: 0xf26f,
        data3: 0x4dba,
        data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };

    // GUID_DEVCLASS_DISPLAY = {4d36e968-e325-11ce-bfc1-08002be10318}
    const DISPLAY_CLASS_GUID_STR: &str = "{4d36e968-e325-11ce-bfc1-08002be10318}";

    #[repr(C)]
    struct ComObject {
        vtbl: *const *const c_void,
    }

    type ReleaseFn = unsafe extern "system" fn(this: *mut ComObject) -> u32;
    type EnumAdapters1Fn = unsafe extern "system" fn(
        this: *mut ComObject,
        adapter: u32,
        pp_adapter: *mut *mut ComObject,
    ) -> HRESULT;
    type GetDesc1Fn = unsafe extern "system" fn(
        this: *mut ComObject,
        p_desc: *mut DxgiAdapterDesc1,
    ) -> HRESULT;

    struct ComGuard(*mut ComObject);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a live COM object; vtable slot 2 is `IUnknown::Release`.
                unsafe {
                    let release: ReleaseFn = std::mem::transmute(*(*self.0).vtbl.add(2));
                    release(self.0);
                }
            }
        }
    }

    struct PnpDisplayDevice {
        instance_id: String,
        pci_ids: Option<PnpPciIds>,
        pci_bus: Option<u32>,
        pci_bdf: Option<String>,
        claimed: bool,
    }

    pub(super) fn enumerate_dxgi_adapters() -> Result<Vec<GpuAdapterInfo>, ProbeError> {
        let mut factory_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `CreateDXGIFactory1` writes an `IDXGIFactory1` COM pointer into `factory_raw`.
        let hr = unsafe { CreateDXGIFactory1(&IID_IDXGIFACTORY1, &mut factory_raw) };
        if hr < 0 || factory_raw.is_null() {
            return Err(ProbeError::Unavailable(format!(
                "CreateDXGIFactory1 failed with HRESULT 0x{:08X}",
                hr as u32
            )));
        }
        let factory = ComGuard(factory_raw as *mut ComObject);

        let mut pnp_devices = enumerate_pnp_display_devices();
        let mut adapters = Vec::new();
        let mut index = 0u32;

        loop {
            let mut adapter_raw: *mut ComObject = ptr::null_mut();
            // SAFETY: `IDXGIFactory1::EnumAdapters1` is vtable slot 12.
            let hr = unsafe {
                let enum_fn: EnumAdapters1Fn = std::mem::transmute(*(*factory.0).vtbl.add(12));
                enum_fn(factory.0, index, &mut adapter_raw)
            };

            if hr == DXGI_ERROR_NOT_FOUND {
                break;
            }
            if hr < 0 || adapter_raw.is_null() {
                break;
            }

            let adapter = ComGuard(adapter_raw);
            let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
            // SAFETY: `IDXGIAdapter1::GetDesc1` is vtable slot 10.
            let desc_hr = unsafe {
                let get_desc1: GetDesc1Fn = std::mem::transmute(*(*adapter.0).vtbl.add(10));
                get_desc1(adapter.0, &mut desc)
            };

            if desc_hr >= 0 {
                let is_software = (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0;
                let name = wide_array_to_string(&desc.description);
                let luid = GpuLuid {
                    high: desc.adapter_luid.HighPart,
                    low: desc.adapter_luid.LowPart,
                };

                let matched_pnp = if is_software {
                    None
                } else {
                    claim_pnp_device(
                        &mut pnp_devices,
                        desc.vendor_id,
                        desc.device_id,
                        desc.subsys_id,
                        desc.revision,
                    )
                };

                let (pnp_instance_id, pci_bus, pci_bdf) = match matched_pnp {
                    Some(dev) => (Some(dev.instance_id), dev.pci_bus, dev.pci_bdf),
                    None => (None, None, None),
                };

                adapters.push(GpuAdapterInfo {
                    name,
                    luid,
                    vendor_id: desc.vendor_id,
                    device_id: desc.device_id,
                    subsys_id: desc.subsys_id,
                    revision: desc.revision,
                    dedicated_vram_bytes: desc.dedicated_video_memory as u64,
                    is_software,
                    pnp_instance_id,
                    pci_bus,
                    pci_bdf,
                });
            }

            index += 1;
        }

        Ok(adapters)
    }

    fn claim_pnp_device(
        devices: &mut [PnpDisplayDevice],
        vendor_id: u32,
        device_id: u32,
        subsys_id: u32,
        revision: u32,
    ) -> Option<PnpDisplayDevice> {
        // First pass: exact match on VEN + DEV + SUBSYS + REV.
        if let Some(pos) = devices.iter().position(|d| {
            !d.claimed
                && d.pci_ids.is_some_and(|p| {
                    p.vendor_id == vendor_id
                        && p.device_id == device_id
                        && p.subsys_id.unwrap_or(subsys_id) == subsys_id
                        && p.revision.unwrap_or(revision) == revision
                })
        }) {
            devices[pos].claimed = true;
            return Some(PnpDisplayDevice {
                instance_id: devices[pos].instance_id.clone(),
                pci_ids: devices[pos].pci_ids,
                pci_bus: devices[pos].pci_bus,
                pci_bdf: devices[pos].pci_bdf.clone(),
                claimed: true,
            });
        }

        // Second pass: relaxed match on VEN + DEV.
        if let Some(pos) = devices.iter().position(|d| {
            !d.claimed
                && d.pci_ids
                    .is_some_and(|p| p.vendor_id == vendor_id && p.device_id == device_id)
        }) {
            devices[pos].claimed = true;
            return Some(PnpDisplayDevice {
                instance_id: devices[pos].instance_id.clone(),
                pci_ids: devices[pos].pci_ids,
                pci_bus: devices[pos].pci_bus,
                pci_bdf: devices[pos].pci_bdf.clone(),
                claimed: true,
            });
        }

        None
    }

    fn enumerate_pnp_display_devices() -> Vec<PnpDisplayDevice> {
        let filter = to_wide_null(DISPLAY_CLASS_GUID_STR);
        let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;

        let mut list_len: u32 = 0;
        // SAFETY: Querying required UTF-16 character count for present display devices.
        let cr = unsafe { CM_Get_Device_ID_List_SizeW(&mut list_len, filter.as_ptr(), flags) };
        if cr != CR_SUCCESS || list_len <= 1 {
            return Vec::new();
        }

        let mut buf = vec![0u16; list_len as usize];
        // SAFETY: `buf` is sized to `list_len` UTF-16 code units.
        let cr = unsafe { CM_Get_Device_ID_ListW(filter.as_ptr(), buf.as_mut_ptr(), list_len, flags) };
        if cr != CR_SUCCESS {
            return Vec::new();
        }

        let mut devices = Vec::new();
        for segment in buf.split(|&ch| ch == 0) {
            if segment.is_empty() {
                break;
            }
            let instance_id = String::from_utf16_lossy(segment);
            let pci_ids = parse_pnp_pci_ids(&instance_id);
            let (pci_bus, pci_bdf) = query_pnp_pci_location(&instance_id);

            devices.push(PnpDisplayDevice {
                instance_id,
                pci_ids,
                pci_bus,
                pci_bdf,
                claimed: false,
            });
        }

        devices
    }

    fn query_pnp_pci_location(instance_id: &str) -> (Option<u32>, Option<String>) {
        let mut wide = to_wide_null(instance_id);
        let mut devinst: u32 = 0;
        // SAFETY: `wide` is NUL-terminated and `devinst` receives the located node handle.
        let cr = unsafe { CM_Locate_DevNodeW(&mut devinst, wide.as_mut_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
        if cr != CR_SUCCESS {
            return (None, None);
        }

        let bus = get_devnode_u32(devinst, &DEVPKEY_Device_BusNumber);
        let address = get_devnode_u32(devinst, &DEVPKEY_Device_Address);

        let bdf = match (bus, address) {
            (Some(b), Some(addr)) => {
                let device = (addr >> 16) & 0xFFFF;
                let function = addr & 0xFFFF;
                Some(format!("0000:{b:02x}:{device:02x}.{function:x}"))
            }
            _ => None,
        };

        (bus, bdf)
    }

    fn get_devnode_u32(
        devinst: u32,
        key: &windows_sys::Win32::Devices::Properties::DEVPROPKEY,
    ) -> Option<u32> {
        let mut prop_type: u32 = 0;
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;

        // SAFETY: `value` is a writable 4-byte buffer matching `size`.
        let cr = unsafe {
            CM_Get_DevNode_PropertyW(
                devinst,
                key,
                &mut prop_type,
                (&mut value as *mut u32) as *mut u8,
                &mut size,
                0,
            )
        };

        if cr == CR_SUCCESS && prop_type == DEVPROP_TYPE_UINT32 {
            Some(value)
        } else {
            None
        }
    }

    fn wide_array_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    }
}

#[cfg(windows)]
#[derive(Default)]
struct Win32GpuPdhProbe {
    query: Option<crate::pdh::win32::PdhQuery>,
    engine_counter: crate::pdh::win32::PdhCounterHandle,
    memory_counter: crate::pdh::win32::PdhCounterHandle,
    engine_permission_restricted: bool,
    memory_permission_restricted: bool,
}

#[cfg(windows)]
impl GpuPdhProbe for Win32GpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        use crate::pdh::win32::PdhQuery;

        self.close();

        let mut query = PdhQuery::open()?;
        let engine_res = query.add_english_counter(r"\GPU Engine(*)\Utilization Percentage");
        let memory_res = query.add_english_counter(r"\GPU Adapter Memory(*)\Dedicated Usage");

        let engine_denied = matches!(engine_res, Err(ProbeError::PermissionRestricted));
        let memory_denied = matches!(memory_res, Err(ProbeError::PermissionRestricted));

        let engine_counter = engine_res.unwrap_or(0);
        let memory_counter = memory_res.unwrap_or(0);

        if engine_counter == 0 && memory_counter == 0 {
            return if engine_denied || memory_denied {
                Err(ProbeError::PermissionRestricted)
            } else {
                Err(ProbeError::Unavailable(
                    "failed to add GPU Engine and GPU Adapter Memory PDH counters".into(),
                ))
            };
        }

        self.query = Some(query);
        self.engine_counter = engine_counter;
        self.memory_counter = memory_counter;
        self.engine_permission_restricted = engine_denied;
        self.memory_permission_restricted = memory_denied;
        Ok(())
    }

    fn close(&mut self) {
        self.query = None;
        self.engine_counter = 0;
        self.memory_counter = 0;
        self.engine_permission_restricted = false;
        self.memory_permission_restricted = false;
    }

    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
        use crate::pdh::win32::PdhQuery;
        use crate::probes::{GpuEngineEntry, GpuMemoryEntry};

        let Some(query) = self.query.as_mut() else {
            return Err(ProbeError::Unavailable("GPU PDH query not open".into()));
        };

        query.collect()?;

        let mut sample = GpuPdhSample {
            engine_permission_restricted: self.engine_permission_restricted,
            memory_permission_restricted: self.memory_permission_restricted,
            ..Default::default()
        };

        let mut needs_baseline = false;
        let mut unavailable_err: Option<String> = None;

        if self.engine_counter != 0 {
            match PdhQuery::get_double_array(self.engine_counter) {
                Ok(items) => {
                    for (name, pct) in items {
                        if let Some((luid, engine_type)) = parse_gpu_engine_instance(&name) {
                            sample.engine_entries.push(GpuEngineEntry {
                                luid,
                                engine_type,
                                utilization_percent: pct,
                            });
                        }
                    }
                }
                Err(ProbeError::NeedsBaseline) => {
                    needs_baseline = true;
                }
                Err(ProbeError::PermissionRestricted) => {
                    sample.engine_permission_restricted = true;
                }
                Err(ProbeError::Unavailable(msg)) => {
                    unavailable_err.get_or_insert(msg);
                }
            }
        }

        if self.memory_counter != 0 {
            match PdhQuery::get_large_array(self.memory_counter) {
                Ok(items) => {
                    for (name, bytes) in items {
                        if let Some(luid) = parse_gpu_memory_instance(&name)
                            && bytes >= 0
                        {
                            sample.memory_entries.push(GpuMemoryEntry {
                                luid,
                                dedicated_used_bytes: bytes as u64,
                            });
                        }
                    }
                }
                Err(ProbeError::NeedsBaseline) => {
                    needs_baseline = true;
                }
                Err(ProbeError::PermissionRestricted) => {
                    sample.memory_permission_restricted = true;
                }
                Err(ProbeError::Unavailable(msg)) => {
                    unavailable_err.get_or_insert(msg);
                }
            }
        }

        finalize_gpu_pdh_sample(sample, needs_baseline, unavailable_err)
    }
}

#[cfg(any(windows, test))]
fn finalize_gpu_pdh_sample(
    sample: GpuPdhSample,
    needs_baseline: bool,
    unavailable_err: Option<String>,
) -> Result<GpuPdhSample, ProbeError> {
    let has_any_entries = !sample.engine_entries.is_empty() || !sample.memory_entries.is_empty();
    let has_any_permission_restricted =
        sample.engine_permission_restricted || sample.memory_permission_restricted;

    if !has_any_entries && !has_any_permission_restricted {
        if let Some(err) = unavailable_err {
            return Err(ProbeError::Unavailable(err));
        }
        if needs_baseline {
            return Err(ProbeError::NeedsBaseline);
        }
    }

    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gpu_engine_and_memory_pdh_instance_names() {
        let eng = parse_gpu_engine_instance(
            "pid_4120_luid_0x00000000_0x00012ABC_phys_0_eng_0_engtype_3D",
        );
        assert_eq!(
            eng,
            Some((
                GpuLuid {
                    high: 0,
                    low: 0x0001_2ABC,
                },
                "3D".to_string()
            ))
        );

        let eng_sub = parse_gpu_engine_instance(
            "pid_99_luid_0x00000001_0x000000FF_phys_0_eng_2_engtype_VideoDecode_0",
        );
        assert_eq!(
            eng_sub,
            Some((
                GpuLuid {
                    high: 1,
                    low: 0xFF,
                },
                "VideoDecode_0".to_string()
            ))
        );

        let mem = parse_gpu_memory_instance("luid_0x00000000_0x00012ABC_phys_0");
        assert_eq!(
            mem,
            Some(GpuLuid {
                high: 0,
                low: 0x0001_2ABC,
            })
        );

        assert_eq!(parse_gpu_engine_instance("invalid_name"), None);
        assert_eq!(parse_gpu_memory_instance("invalid_name"), None);
    }

    #[test]
    fn parses_pnp_pci_ids_case_insensitively() {
        let ids = parse_pnp_pci_ids(r"PCI\VEN_10de&DEV_2684&SUBSYS_12345678&REV_a1\4&1A2B&0&0008");
        assert_eq!(
            ids,
            Some(PnpPciIds {
                vendor_id: 0x10DE,
                device_id: 0x2684,
                subsys_id: Some(0x1234_5678),
                revision: Some(0xA1),
            })
        );
        assert_eq!(parse_pnp_pci_ids(r"ROOT\BASICDISPLAY\0000"), None);
    }

    #[test]
    fn finalize_gpu_pdh_sample_propagates_unavailable_and_preserves_partial_availability() {
        use crate::probes::{GpuEngineEntry, GpuMemoryEntry};

        // All counters failed with Unavailable -> propagates Unavailable (triggers recovery/backoff).
        let err = finalize_gpu_pdh_sample(
            GpuPdhSample::default(),
            false,
            Some("PDH_INVALID_HANDLE".into()),
        );
        assert_eq!(err, Err(ProbeError::Unavailable("PDH_INVALID_HANDLE".into())));

        // One NeedsBaseline + one Unavailable -> propagates Unavailable rather than masking as NeedsBaseline.
        let err = finalize_gpu_pdh_sample(
            GpuPdhSample::default(),
            true,
            Some("PDH_INVALID_HANDLE".into()),
        );
        assert_eq!(err, Err(ProbeError::Unavailable("PDH_INVALID_HANDLE".into())));

        // Only NeedsBaseline -> returns NeedsBaseline.
        let err = finalize_gpu_pdh_sample(GpuPdhSample::default(), true, None);
        assert_eq!(err, Err(ProbeError::NeedsBaseline));

        // Partial availability: memory entries present while engine returned NeedsBaseline -> Ok(sample).
        let partial_mem = GpuPdhSample {
            memory_entries: vec![GpuMemoryEntry {
                luid: GpuLuid { high: 0, low: 1 },
                dedicated_used_bytes: 1024,
            }],
            ..Default::default()
        };
        assert_eq!(
            finalize_gpu_pdh_sample(partial_mem.clone(), true, None),
            Ok(partial_mem)
        );

        // Partial availability: engine PermissionRestricted + memory entries present -> Ok(sample).
        let partial_denied = GpuPdhSample {
            engine_permission_restricted: true,
            engine_entries: vec![],
            memory_entries: vec![GpuMemoryEntry {
                luid: GpuLuid { high: 0, low: 1 },
                dedicated_used_bytes: 2048,
            }],
            memory_permission_restricted: false,
        };
        assert_eq!(
            finalize_gpu_pdh_sample(partial_denied.clone(), false, None),
            Ok(partial_denied)
        );

        // Engine entries present while memory counter returned Unavailable -> preserves partial availability.
        let partial_eng = GpuPdhSample {
            engine_entries: vec![GpuEngineEntry {
                luid: GpuLuid { high: 0, low: 1 },
                engine_type: "3D".into(),
                utilization_percent: 42.0,
            }],
            ..Default::default()
        };
        assert_eq!(
            finalize_gpu_pdh_sample(
                partial_eng.clone(),
                false,
                Some("memory counter unavailable".into())
            ),
            Ok(partial_eng)
        );
    }
}
