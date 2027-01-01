use contracts::GpuInventory;

use crate::sanitize::{clean_text, sanitize_gpus};

const GIB: u64 = 1024 * 1024 * 1024;
const VENDOR_NVIDIA: u32 = 0x10DE;
const VENDOR_AMD_ATI: u32 = 0x1002;
const VENDOR_AMD: u32 = 0x1022;
const VENDOR_INTEL: u32 = 0x8086;
const VENDOR_MICROSOFT: u32 = 0x1414;
const DEVICE_MICROSOFT_BASIC_RENDER: u32 = 0x008C;
const VENDOR_VMWARE: u32 = 0x15AD;
const VENDOR_RED_HAT: u32 = 0x1AF4;
const VENDOR_QEMU: u32 = 0x1234;
const VENDOR_QUALCOMM_PCI: u32 = 0x5143;
const VENDOR_QUALCOMM_ACPI: u32 = 0x4D4F;
const VENDOR_MATROX: u32 = 0x102B;
const VENDOR_ASPEED: u32 = 0x1A03;
const VENDOR_MOORE_THREADS: u32 = 0x1ED5;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AdapterLuid {
    low_part: u32,
    high_part: i32,
}

const D3DKMT_ADAPTERTYPE_HYBRID_DISCRETE_BIT: u32 = 1 << 4;
const D3DKMT_ADAPTERTYPE_HYBRID_INTEGRATED_BIT: u32 = 1 << 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct D3dkmtAdapterType {
    value: u32,
}

impl D3dkmtAdapterType {
    const fn hybrid_discrete(self) -> bool {
        (self.value & D3DKMT_ADAPTERTYPE_HYBRID_DISCRETE_BIT) != 0
    }

    const fn hybrid_integrated(self) -> bool {
        (self.value & D3DKMT_ADAPTERTYPE_HYBRID_INTEGRATED_BIT) != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RawDxgiAdapter {
    description: String,
    vendor_id: u32,
    device_id: u32,
    dedicated_vram_bytes: u64,
    adapter_luid: AdapterLuid,
    is_software: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayDriverEntry {
    matching_device_id: Option<String>,
    driver_desc: Option<String>,
    driver_version: String,
}

const WIN32_ERROR_SUCCESS: u32 = 0;
const WIN32_ERROR_MORE_DATA: u32 = 234;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegEnumAction {
    Accept { next: Option<u32> },
    Skip { next: Option<u32> },
    Stop,
}

fn next_reg_enum_action(status_code: u32, index: u32) -> RegEnumAction {
    match status_code {
        WIN32_ERROR_SUCCESS => RegEnumAction::Accept {
            next: index.checked_add(1),
        },
        WIN32_ERROR_MORE_DATA => RegEnumAction::Skip {
            next: index.checked_add(1),
        },
        _ => RegEnumAction::Stop,
    }
}

/// Collects physical GPU adapters, dedicated VRAM, discrete classification,
/// and Display Class driver versions via DXGI/D3DKMT.
pub(crate) fn collect_dxgi() -> Result<Vec<GpuInventory>, String> {
    #[cfg(windows)]
    {
        win_impl::collect_dxgi_windows()
    }
    #[cfg(not(windows))]
    {
        Err("dxgi channel is only supported on Windows".into())
    }
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::c_void;
    use std::mem::{size_of, transmute};

    use contracts::GpuInventory;
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, FreeLibrary, HMODULE};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
        RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::{PCWSTR, PWSTR, s, w};

    use super::{
        AdapterLuid, D3dkmtAdapterType, DisplayDriverEntry, RawDxgiAdapter, RegEnumAction,
        WIN32_ERROR_MORE_DATA, WIN32_ERROR_SUCCESS, build_gpu_inventory, next_reg_enum_action,
    };

    const _: () = {
        assert!(WIN32_ERROR_SUCCESS == ERROR_SUCCESS.0);
        assert!(WIN32_ERROR_MORE_DATA == ERROR_MORE_DATA.0);
    };

    const KMTQAITYPE_ADAPTERTYPE: u32 = 15;
    const DISPLAY_CLASS_REG_PATH: PCWSTR =
        w!("SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}");

    #[repr(C)]
    struct D3dkmtOpenAdapterFromLuid {
        adapter_luid: AdapterLuid,
        h_adapter: u32,
    }

    #[repr(C)]
    struct D3dkmtQueryAdapterInfo {
        h_adapter: u32,
        query_type: u32,
        private_driver_data: *mut c_void,
        private_driver_data_size: u32,
    }

    #[repr(C)]
    struct D3dkmtCloseAdapter {
        h_adapter: u32,
    }

    type OpenAdapterFromLuidFn = unsafe extern "system" fn(*mut D3dkmtOpenAdapterFromLuid) -> i32;
    type QueryAdapterInfoFn = unsafe extern "system" fn(*mut D3dkmtQueryAdapterInfo) -> i32;
    type CloseAdapterFn = unsafe extern "system" fn(*const D3dkmtCloseAdapter) -> i32;

    struct LibraryGuard(HMODULE);

    impl Drop for LibraryGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
    }

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    struct D3dkmtAdapterGuard {
        h_adapter: u32,
        close_fn: CloseAdapterFn,
    }

    impl Drop for D3dkmtAdapterGuard {
        fn drop(&mut self) {
            if self.h_adapter != 0 {
                let close_arg = D3dkmtCloseAdapter {
                    h_adapter: self.h_adapter,
                };
                unsafe {
                    let _ = (self.close_fn)(&close_arg);
                }
            }
        }
    }

    struct D3dkmtClient {
        _gdi32: LibraryGuard,
        open_adapter_from_luid: OpenAdapterFromLuidFn,
        query_adapter_info: QueryAdapterInfoFn,
        close_adapter: CloseAdapterFn,
    }

    impl D3dkmtClient {
        fn load() -> Option<Self> {
            let module = unsafe { LoadLibraryW(w!("gdi32.dll")) }.ok()?;
            let guard = LibraryGuard(module);

            let open_ptr = unsafe { GetProcAddress(guard.0, s!("D3DKMTOpenAdapterFromLuid")) }?;
            let query_ptr = unsafe { GetProcAddress(guard.0, s!("D3DKMTQueryAdapterInfo")) }?;
            let close_ptr = unsafe { GetProcAddress(guard.0, s!("D3DKMTCloseAdapter")) }?;

            // SAFETY: Each symbol is resolved from Windows `gdi32.dll` with the exact
            // `d3dkmthk.h` ABI (`NTSTATUS __stdcall (struct *)`).
            let open_adapter_from_luid: OpenAdapterFromLuidFn = unsafe { transmute(open_ptr) };
            let query_adapter_info: QueryAdapterInfoFn = unsafe { transmute(query_ptr) };
            let close_adapter: CloseAdapterFn = unsafe { transmute(close_ptr) };

            Some(Self {
                _gdi32: guard,
                open_adapter_from_luid,
                query_adapter_info,
                close_adapter,
            })
        }

        fn query_adapter_type(&self, adapter_luid: AdapterLuid) -> Option<D3dkmtAdapterType> {
            let mut open_arg = D3dkmtOpenAdapterFromLuid {
                adapter_luid,
                h_adapter: 0,
            };
            let open_status = unsafe { (self.open_adapter_from_luid)(&mut open_arg) };
            if open_status < 0 || open_arg.h_adapter == 0 {
                return None;
            }
            let _adapter_guard = D3dkmtAdapterGuard {
                h_adapter: open_arg.h_adapter,
                close_fn: self.close_adapter,
            };

            let mut adapter_type = D3dkmtAdapterType::default();
            let mut query_arg = D3dkmtQueryAdapterInfo {
                h_adapter: open_arg.h_adapter,
                query_type: KMTQAITYPE_ADAPTERTYPE,
                private_driver_data: (&mut adapter_type as *mut D3dkmtAdapterType).cast::<c_void>(),
                private_driver_data_size: size_of::<D3dkmtAdapterType>() as u32,
            };
            let query_status = unsafe { (self.query_adapter_info)(&mut query_arg) };
            (query_status >= 0).then_some(adapter_type)
        }
    }

    pub(super) fn collect_dxgi_windows() -> Result<Vec<GpuInventory>, String> {
        let raw_adapters = enumerate_dxgi_adapters()?;
        let driver_entries = read_display_driver_entries();
        let d3dkmt = D3dkmtClient::load();

        Ok(build_gpu_inventory(
            &raw_adapters,
            &driver_entries,
            |luid| {
                d3dkmt
                    .as_ref()
                    .and_then(|client| client.query_adapter_type(luid))
            },
        ))
    }

    fn enumerate_dxgi_adapters() -> Result<Vec<RawDxgiAdapter>, String> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .map_err(|err| format!("CreateDXGIFactory1 failed: {err}"))?;

        let mut adapters = Vec::new();
        let mut index = 0u32;

        loop {
            match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => {
                    let desc = unsafe { adapter.GetDesc1() }
                        .map_err(|err| format!("IDXGIAdapter1::GetDesc1({index}) failed: {err}"))?;
                    let description = decode_utf16_nul_terminated(&desc.Description);
                    let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;

                    adapters.push(RawDxgiAdapter {
                        description,
                        vendor_id: desc.VendorId,
                        device_id: desc.DeviceId,
                        dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
                        adapter_luid: AdapterLuid {
                            low_part: desc.AdapterLuid.LowPart,
                            high_part: desc.AdapterLuid.HighPart,
                        },
                        is_software,
                    });
                    index = index.saturating_add(1);
                }
                Err(err) if err.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(err) => {
                    return Err(format!(
                        "IDXGIFactory1::EnumAdapters1({index}) failed: {err}"
                    ));
                }
            }
        }

        Ok(adapters)
    }

    fn decode_utf16_nul_terminated(buf: &[u16]) -> String {
        let len = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn read_display_driver_entries() -> Vec<DisplayDriverEntry> {
        let mut class_key = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                DISPLAY_CLASS_REG_PATH,
                0,
                KEY_READ,
                &mut class_key,
            )
        };
        if status != ERROR_SUCCESS {
            return Vec::new();
        }
        let class_key = RegKeyGuard(class_key);

        let mut subkey_names: Vec<String> = Vec::new();
        let mut index = 0u32;
        loop {
            let mut name_buf = [0u16; 256];
            let mut name_len = name_buf.len() as u32;
            let enum_status = unsafe {
                RegEnumKeyExW(
                    class_key.0,
                    index,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            match next_reg_enum_action(enum_status.0, index) {
                RegEnumAction::Accept { next } => {
                    let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
                        subkey_names.push(name);
                    }
                    match next {
                        Some(next_idx) => index = next_idx,
                        None => break,
                    }
                }
                RegEnumAction::Skip { next } => match next {
                    Some(next_idx) => index = next_idx,
                    None => break,
                },
                RegEnumAction::Stop => break,
            }
        }

        subkey_names.sort();

        let mut entries = Vec::new();
        for subkey_name in subkey_names {
            let wide_subkey: Vec<u16> = subkey_name.encode_utf16().chain(Some(0)).collect();
            let mut subkey = HKEY::default();
            let open_status = unsafe {
                RegOpenKeyExW(
                    class_key.0,
                    PCWSTR(wide_subkey.as_ptr()),
                    0,
                    KEY_READ,
                    &mut subkey,
                )
            };
            if open_status != ERROR_SUCCESS {
                continue;
            }
            let subkey = RegKeyGuard(subkey);

            let Some(driver_version) = read_reg_string(subkey.0, w!("DriverVersion")) else {
                continue;
            };
            let matching_device_id = read_reg_string(subkey.0, w!("MatchingDeviceId"));
            let driver_desc = read_reg_string(subkey.0, w!("DriverDesc"));

            entries.push(DisplayDriverEntry {
                matching_device_id,
                driver_desc,
                driver_version,
            });
        }

        entries
    }

    fn read_reg_string(hkey: HKEY, value_name: PCWSTR) -> Option<String> {
        let mut value_type = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;
        let query_len_status = unsafe {
            RegQueryValueExW(
                hkey,
                value_name,
                None,
                Some(&mut value_type),
                None,
                Some(&mut byte_len),
            )
        };
        if query_len_status != ERROR_SUCCESS
            || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
            || byte_len < 2
        {
            return None;
        }

        let mut wide_buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let mut actual_bytes = (wide_buf.len() * size_of::<u16>()) as u32;
        let query_status = unsafe {
            RegQueryValueExW(
                hkey,
                value_name,
                None,
                Some(&mut value_type),
                Some(wide_buf.as_mut_ptr().cast::<u8>()),
                Some(&mut actual_bytes),
            )
        };
        if query_status != ERROR_SUCCESS {
            return None;
        }

        let u16_len = (actual_bytes as usize) / size_of::<u16>();
        let text = decode_utf16_nul_terminated(&wide_buf[..u16_len.min(wide_buf.len())]);
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

fn map_pci_vendor_id(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        VENDOR_NVIDIA => Some("NVIDIA"),
        VENDOR_AMD_ATI | VENDOR_AMD => Some("AMD"),
        VENDOR_INTEL => Some("Intel"),
        VENDOR_MICROSOFT => Some("Microsoft"),
        VENDOR_VMWARE => Some("VMware"),
        VENDOR_RED_HAT => Some("Red Hat"),
        VENDOR_QEMU => Some("QEMU"),
        VENDOR_QUALCOMM_PCI | VENDOR_QUALCOMM_ACPI => Some("Qualcomm"),
        VENDOR_MATROX => Some("Matrox"),
        VENDOR_ASPEED => Some("ASPEED"),
        VENDOR_MOORE_THREADS => Some("Moore Threads"),
        _ => None,
    }
}

fn classify_discrete(
    adapter_type: Option<D3dkmtAdapterType>,
    vendor_id: u32,
    dedicated_vram_bytes: u64,
) -> bool {
    if let Some(info) = adapter_type {
        if info.hybrid_integrated() {
            return false;
        }
        if info.hybrid_discrete() {
            return true;
        }
    }

    vendor_id == VENDOR_NVIDIA || dedicated_vram_bytes >= GIB
}

struct CleanedDriverEntry<'a> {
    matching_device_id: Option<&'a str>,
    driver_desc_norm: Option<String>,
    driver_version: String,
}

fn normalize_match_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn matches_pci_ven_dev(matching_device_id: &str, vendor_id: u32, device_id: u32) -> bool {
    if vendor_id == 0 || device_id == 0 {
        return false;
    }

    let needle = format!("pci\\ven_{vendor_id:04x}&dev_{device_id:04x}");
    let lower = matching_device_id.trim().to_ascii_lowercase();
    let bytes = lower.as_bytes();

    let Some(pos) = lower.find(&needle) else {
        return false;
    };
    let end = pos + needle.len();
    let boundary_before = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
    let boundary_after = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
    boundary_before && boundary_after
}

fn select_candidate(candidates: &[usize], claimed: &mut [bool]) -> Option<usize> {
    if let Some(&idx) = candidates.iter().find(|&&idx| !claimed[idx]) {
        claimed[idx] = true;
        return Some(idx);
    }
    candidates.first().copied()
}

fn match_driver_version(
    adapter: &RawDxgiAdapter,
    entries: &[CleanedDriverEntry<'_>],
    claimed: &mut [bool],
) -> Option<String> {
    let adapter_name_norm = normalize_match_key(&adapter.description);

    let ven_dev_matches: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry
                .matching_device_id
                .is_some_and(|id| matches_pci_ven_dev(id, adapter.vendor_id, adapter.device_id))
        })
        .map(|(idx, _)| idx)
        .collect();

    if ven_dev_matches.len() == 1 {
        let idx = select_candidate(&ven_dev_matches, claimed)?;
        return Some(entries[idx].driver_version.clone());
    }

    if ven_dev_matches.len() > 1 {
        if !adapter_name_norm.is_empty() {
            let exact_desc: Vec<usize> = ven_dev_matches
                .iter()
                .copied()
                .filter(|&idx| entries[idx].driver_desc_norm.as_deref() == Some(&adapter_name_norm))
                .collect();
            if let Some(idx) = select_candidate(&exact_desc, claimed) {
                return Some(entries[idx].driver_version.clone());
            }

            let partial_desc: Vec<usize> = ven_dev_matches
                .iter()
                .copied()
                .filter(|&idx| {
                    entries[idx]
                        .driver_desc_norm
                        .as_deref()
                        .is_some_and(|desc| {
                            !desc.is_empty()
                                && (desc.contains(&adapter_name_norm)
                                    || adapter_name_norm.contains(desc))
                        })
                })
                .collect();
            if let Some(idx) = select_candidate(&partial_desc, claimed) {
                return Some(entries[idx].driver_version.clone());
            }
        }

        let idx = select_candidate(&ven_dev_matches, claimed)?;
        return Some(entries[idx].driver_version.clone());
    }

    if !adapter_name_norm.is_empty() {
        let desc_matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.driver_desc_norm.as_deref() == Some(&adapter_name_norm))
            .map(|(idx, _)| idx)
            .collect();
        if let Some(idx) = select_candidate(&desc_matches, claimed) {
            return Some(entries[idx].driver_version.clone());
        }
    }

    None
}

fn is_software_adapter(adapter: &RawDxgiAdapter) -> bool {
    // On headless/VM Windows hosts without a physical GPU, DXGI may return
    // Microsoft Basic Render Driver (0x1414:0x008C) without setting
    // DXGI_ADAPTER_FLAG_SOFTWARE.
    adapter.is_software
        || (adapter.vendor_id == VENDOR_MICROSOFT
            && (adapter.device_id == DEVICE_MICROSOFT_BASIC_RENDER
                || normalize_match_key(&adapter.description) == "microsoft basic render driver"))
}

fn build_gpu_inventory<F>(
    raw_adapters: &[RawDxgiAdapter],
    driver_entries: &[DisplayDriverEntry],
    mut query_adapter_type: F,
) -> Vec<GpuInventory>
where
    F: FnMut(AdapterLuid) -> Option<D3dkmtAdapterType>,
{
    let cleaned_entries: Vec<CleanedDriverEntry<'_>> = driver_entries
        .iter()
        .filter_map(|entry| {
            let driver_version = clean_text(&entry.driver_version)?;
            let driver_desc_norm = entry
                .driver_desc
                .as_deref()
                .map(normalize_match_key)
                .filter(|desc| !desc.is_empty());
            Some(CleanedDriverEntry {
                matching_device_id: entry.matching_device_id.as_deref(),
                driver_desc_norm,
                driver_version,
            })
        })
        .collect();
    let mut claimed = vec![false; cleaned_entries.len()];

    let gpus = raw_adapters
        .iter()
        .filter(|adapter| !is_software_adapter(adapter))
        .map(|adapter| {
            let adapter_type = query_adapter_type(adapter.adapter_luid);
            let is_discrete = classify_discrete(
                adapter_type,
                adapter.vendor_id,
                adapter.dedicated_vram_bytes,
            );
            let driver_version = match_driver_version(adapter, &cleaned_entries, &mut claimed);
            GpuInventory {
                name: adapter.description.clone(),
                vendor: map_pci_vendor_id(adapter.vendor_id).map(str::to_string),
                dedicated_vram_bytes: (adapter.dedicated_vram_bytes > 0)
                    .then_some(adapter.dedicated_vram_bytes),
                driver_version,
                is_discrete,
            }
        })
        .collect();

    sanitize_gpus(gpus)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(
        description: &str,
        vendor_id: u32,
        device_id: u32,
        vram_bytes: u64,
        luid_low: u32,
        is_software: bool,
    ) -> RawDxgiAdapter {
        RawDxgiAdapter {
            description: description.into(),
            vendor_id,
            device_id,
            dedicated_vram_bytes: vram_bytes,
            adapter_luid: AdapterLuid {
                low_part: luid_low,
                high_part: 0,
            },
            is_software,
        }
    }

    #[test]
    fn filters_microsoft_basic_render_driver_even_without_software_flag() {
        let raw = vec![
            adapter("Microsoft Basic Render Driver", 0x1414, 0x008C, 0, 1, false),
            adapter("Microsoft Basic Render Driver", 0x1414, 0x0000, 0, 2, false),
            adapter("Microsoft Hyper-V Video", 0x1414, 0x5353, 0, 3, false),
        ];

        let gpus = build_gpu_inventory(&raw, &[], |_| None);
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "Microsoft Hyper-V Video");
    }

    #[test]
    fn filters_software_adapters_preserves_64bit_vram_maps_vendors_and_sanitizes_oem_names() {
        let raw = vec![
            adapter(
                "NVIDIA GeForce RTX 4090",
                0x10DE,
                0x2684,
                24 * GIB, // > 4 GiB must not truncate to 32-bit
                1,
                false,
            ),
            adapter(
                "Microsoft Basic Render Driver",
                0x1414,
                0x008C,
                0,
                2,
                true, // software adapter must be excluded
            ),
            adapter("AMD Radeon RX 7900 XTX", 0x1002, 0x744C, 24 * GIB, 3, false),
            adapter("AMD Ryzen Embedded GPU", 0x1022, 0x15D8, 2 * GIB, 4, false),
            adapter(
                "Intel(R) Arc(TM) A770 Graphics",
                0x8086,
                0x56A0,
                16 * GIB,
                5,
                false,
            ),
            adapter("To Be Filled By O.E.M.", 0x10DE, 0x2803, 8 * GIB, 6, false),
            adapter("Custom Accelerator", 0x9999, 0x0001, 12 * GIB, 7, false),
        ];

        let gpus = build_gpu_inventory(&raw, &[], |_| None);
        assert_eq!(gpus.len(), 6);

        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(gpus[0].vendor.as_deref(), Some("NVIDIA"));
        assert_eq!(gpus[0].dedicated_vram_bytes, Some(24 * GIB));

        assert_eq!(gpus[1].name, "AMD Radeon RX 7900 XTX");
        assert_eq!(gpus[1].vendor.as_deref(), Some("AMD"));
        assert_eq!(gpus[1].dedicated_vram_bytes, Some(24 * GIB));

        assert_eq!(gpus[2].vendor.as_deref(), Some("AMD"));
        assert_eq!(gpus[3].vendor.as_deref(), Some("Intel"));
        assert_eq!(gpus[3].dedicated_vram_bytes, Some(16 * GIB));

        // OEM placeholder GPU name falls back to localized "未知 GPU" since specs exist.
        assert_eq!(gpus[4].name, "未知 GPU");
        assert_eq!(gpus[4].vendor.as_deref(), Some("NVIDIA"));
        assert_eq!(gpus[4].dedicated_vram_bytes, Some(8 * GIB));

        // Unknown PCI vendor maps to None rather than raw hex noise.
        assert_eq!(gpus[5].name, "Custom Accelerator");
        assert_eq!(gpus[5].vendor, None);
    }

    #[test]
    fn discrete_classification_prefers_d3dkmt_flags_and_falls_back_to_heuristic() {
        const HYBRID_DISCRETE: u32 = 1 << 4;
        const HYBRID_INTEGRATED: u32 = 1 << 5;
        const RENDER_AND_DISPLAY: u32 = 0x03;

        let raw = vec![
            // 1. AMD APU with 2 GiB VRAM, but D3DKMT reports HybridIntegrated -> integrated
            adapter("AMD Radeon 780M", 0x1002, 0x15BF, 2 * GIB, 1, false),
            // 2. Older AMD dGPU with 512 MiB VRAM, but D3DKMT reports HybridDiscrete -> discrete
            adapter(
                "AMD Radeon Mobile",
                0x1002,
                0x6900,
                512 * 1024 * 1024,
                2,
                false,
            ),
            // 3. Desktop Intel iGPU with 128 MiB VRAM, D3DKMT has neither hybrid bit -> heuristic -> integrated
            adapter("Intel UHD 770", 0x8086, 0xA780, 128 * 1024 * 1024, 3, false),
            // 4. D3DKMT unavailable: NVIDIA with < 1 GiB VRAM -> heuristic NVIDIA => discrete
            adapter(
                "NVIDIA GeForce GT 710",
                0x10DE,
                0x128B,
                512 * 1024 * 1024,
                4,
                false,
            ),
            // 5. D3DKMT unavailable: AMD with exactly 1 GiB VRAM -> heuristic >= 1 GiB => discrete
            adapter("AMD Radeon 1G", 0x1002, 0x1111, GIB, 5, false),
            // 6. D3DKMT unavailable: AMD with 1 GiB - 1 -> heuristic < 1 GiB => integrated
            adapter("AMD Radeon Sub1G", 0x1002, 0x1112, GIB - 1, 6, false),
            // 7. D3DKMT unavailable: Intel Arc with 8 GiB VRAM -> heuristic >= 1 GiB => discrete
            adapter("Intel Arc A750", 0x8086, 0x56A1, 8 * GIB, 7, false),
        ];

        let gpus = build_gpu_inventory(&raw, &[], |luid| match luid.low_part {
            1 => Some(D3dkmtAdapterType {
                value: RENDER_AND_DISPLAY | HYBRID_INTEGRATED,
            }),
            2 => Some(D3dkmtAdapterType {
                value: RENDER_AND_DISPLAY | HYBRID_DISCRETE,
            }),
            3 => Some(D3dkmtAdapterType {
                value: RENDER_AND_DISPLAY,
            }),
            _ => None,
        });

        let by_name = |name: &str| {
            gpus.iter()
                .find(|g| g.name == name)
                .unwrap_or_else(|| panic!("missing GPU {name}"))
                .is_discrete
        };

        assert!(!by_name("AMD Radeon 780M"));
        assert!(by_name("AMD Radeon Mobile"));
        assert!(!by_name("Intel UHD 770"));
        assert!(by_name("NVIDIA GeForce GT 710"));
        assert!(by_name("AMD Radeon 1G"));
        assert!(!by_name("AMD Radeon Sub1G"));
        assert!(by_name("Intel Arc A750"));
    }

    #[test]
    fn orders_discrete_gpus_first_preserving_dxgi_enumeration_order_within_each_group() {
        let raw = vec![
            adapter("Intel UHD 770", 0x8086, 0xA780, 128 * 1024 * 1024, 1, false),
            adapter(
                "NVIDIA GeForce RTX 4090",
                0x10DE,
                0x2684,
                24 * GIB,
                2,
                false,
            ),
            adapter(
                "AMD Radeon Graphics",
                0x1002,
                0x164E,
                512 * 1024 * 1024,
                3,
                false,
            ),
            adapter("AMD Radeon RX 7900 XTX", 0x1002, 0x744C, 24 * GIB, 4, false),
        ];

        let gpus = build_gpu_inventory(&raw, &[], |_| None);
        let names: Vec<&str> = gpus.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "NVIDIA GeForce RTX 4090",
                "AMD Radeon RX 7900 XTX",
                "Intel UHD 770",
                "AMD Radeon Graphics",
            ]
        );
    }

    fn driver_entry(
        matching_device_id: Option<&str>,
        driver_desc: Option<&str>,
        driver_version: &str,
    ) -> DisplayDriverEntry {
        DisplayDriverEntry {
            matching_device_id: matching_device_id.map(str::to_string),
            driver_desc: driver_desc.map(str::to_string),
            driver_version: driver_version.into(),
        }
    }

    #[test]
    fn matches_driver_version_by_exact_ven_dev_case_insensitively_including_subsys() {
        let raw = vec![
            adapter(
                "NVIDIA GeForce RTX 4060 Ti",
                0x10DE,
                0x2803,
                8 * GIB,
                1,
                false,
            ),
            adapter(
                "Intel(R) UHD Graphics 770",
                0x8086,
                0xA780,
                128 * 1024 * 1024,
                2,
                false,
            ),
        ];
        let entries = vec![
            driver_entry(
                Some("pci\\ven_10de&dev_2803"),
                Some("NVIDIA GeForce RTX 4060 Ti (OEM)"),
                "32.0.16.1088",
            ),
            driver_entry(
                Some("PCI\\VEN_8086&DEV_A780&SUBSYS_86941043&REV_04"),
                Some("Intel UHD Graphics"),
                "31.0.101.5590",
            ),
        ];

        let gpus = build_gpu_inventory(&raw, &entries, |_| None);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4060 Ti");
        assert_eq!(gpus[0].driver_version.as_deref(), Some("32.0.16.1088"));
        assert_eq!(gpus[1].name, "Intel(R) UHD Graphics 770");
        assert_eq!(gpus[1].driver_version.as_deref(), Some("31.0.101.5590"));
    }

    #[test]
    fn disambiguates_multiple_ven_dev_matches_by_driver_desc() {
        let raw = vec![
            adapter(
                "NVIDIA GeForce RTX 4070 Laptop GPU",
                0x10DE,
                0x2860,
                8 * GIB,
                1,
                false,
            ),
            adapter(
                "NVIDIA GeForce RTX 4070 Max-Q",
                0x10DE,
                0x2860,
                8 * GIB,
                2,
                false,
            ),
        ];
        let entries = vec![
            driver_entry(
                Some("PCI\\VEN_10DE&DEV_2860"),
                Some("NVIDIA GeForce RTX 4070 Max-Q"),
                "32.0.15.6094",
            ),
            driver_entry(
                Some("PCI\\VEN_10DE&DEV_2860"),
                Some("NVIDIA GeForce RTX 4070 Laptop GPU"),
                "32.0.15.6614",
            ),
        ];

        let gpus = build_gpu_inventory(&raw, &entries, |_| None);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4070 Laptop GPU");
        assert_eq!(gpus[0].driver_version.as_deref(), Some("32.0.15.6614"));
        assert_eq!(gpus[1].name, "NVIDIA GeForce RTX 4070 Max-Q");
        assert_eq!(gpus[1].driver_version.as_deref(), Some("32.0.15.6094"));
    }

    #[test]
    fn matches_same_model_multi_gpu_cards_with_multiple_or_single_registry_entry() {
        let dual_cards = vec![
            adapter(
                "NVIDIA GeForce RTX 4090",
                0x10DE,
                0x2684,
                24 * GIB,
                1,
                false,
            ),
            adapter(
                "NVIDIA GeForce RTX 4090",
                0x10DE,
                0x2684,
                24 * GIB,
                2,
                false,
            ),
        ];

        // Case A: two matching registry entries (0000 and 0001) -> claimed in order
        let two_entries = vec![
            driver_entry(
                Some("pci\\ven_10de&dev_2684"),
                Some("NVIDIA GeForce RTX 4090"),
                "32.0.15.6094",
            ),
            driver_entry(
                Some("pci\\ven_10de&dev_2684"),
                Some("NVIDIA GeForce RTX 4090"),
                "32.0.15.6614",
            ),
        ];
        let gpus_two = build_gpu_inventory(&dual_cards, &two_entries, |_| None);
        assert_eq!(gpus_two.len(), 2);
        assert_eq!(gpus_two[0].driver_version.as_deref(), Some("32.0.15.6094"));
        assert_eq!(gpus_two[1].driver_version.as_deref(), Some("32.0.15.6614"));

        // Case B: single matching registry entry -> reused for second identical card
        let one_entry = vec![driver_entry(
            Some("pci\\ven_10de&dev_2684"),
            Some("NVIDIA GeForce RTX 4090"),
            "32.0.15.6094",
        )];
        let gpus_one = build_gpu_inventory(&dual_cards, &one_entry, |_| None);
        assert_eq!(gpus_one.len(), 2);
        assert_eq!(gpus_one[0].driver_version.as_deref(), Some("32.0.15.6094"));
        assert_eq!(gpus_one[1].driver_version.as_deref(), Some("32.0.15.6094"));
    }

    #[test]
    fn falls_back_to_driver_desc_match_and_ignores_placeholder_driver_versions() {
        let raw = vec![
            adapter(
                "Qualcomm Adreno X1-85 GPU",
                0x4D4F,
                0x0001,
                4 * GIB,
                1,
                false,
            ),
            adapter("Unmatched Adapter", 0x1002, 0x9999, 4 * GIB, 2, false),
        ];
        let entries = vec![
            // Broken OEM placeholder version must be ignored even if VEN/DEV matches.
            driver_entry(
                Some("PCI\\VEN_4D4F&DEV_0001"),
                Some("Qualcomm Adreno X1-85 GPU"),
                "N/A",
            ),
            // Non-PCI MatchingDeviceId -> falls back to normalized DriverDesc match.
            driver_entry(
                Some("ACPI\\QCOM0D0A"),
                Some("  qualcomm  adreno x1-85 gpu "),
                "31.0.82.0",
            ),
        ];

        let gpus = build_gpu_inventory(&raw, &entries, |_| None);
        assert_eq!(gpus[0].name, "Qualcomm Adreno X1-85 GPU");
        assert_eq!(gpus[0].driver_version.as_deref(), Some("31.0.82.0"));
        assert_eq!(gpus[1].name, "Unmatched Adapter");
        assert_eq!(gpus[1].driver_version, None);
    }

    #[test]
    fn dxgi_failure_and_timeout_degrade_only_gpu_category_without_affecting_other_categories() {
        use std::sync::Arc;
        use std::time::Duration;

        use contracts::{
            CpuInventory, LogicalVolumeInfo, MemoryModuleInfo, MotherboardBiosInventory,
            NetworkAdapterInventory, OsInventory, PhysicalDiskInfo,
        };

        use crate::InventoryScanner;
        use crate::scanner::ScanTimeouts;
        use crate::sources::{SmbiosData, SourceAdapters, Win32CoreData};

        struct DxgiFaultAdapters {
            delay: Option<Duration>,
        }

        impl SourceAdapters for DxgiFaultAdapters {
            fn collect_win32_core(&self) -> Result<Win32CoreData, String> {
                Ok(Win32CoreData {
                    cpu: CpuInventory {
                        name: Some("Test CPU".into()),
                        physical_cores: Some(8),
                        ..Default::default()
                    },
                    memory_total_bytes: Some(16 * GIB),
                    motherboard_bios: MotherboardBiosInventory {
                        board_product: Some("Test Board".into()),
                        ..Default::default()
                    },
                    volumes: vec![LogicalVolumeInfo {
                        mount_point: "C:\\".into(),
                        total_bytes: 512 * GIB,
                        free_bytes: 256 * GIB,
                        ..Default::default()
                    }],
                    networks: vec![NetworkAdapterInventory {
                        name: "Ethernet".into(),
                        link_speed_mbps: Some(1000),
                        is_connected: true,
                        ..Default::default()
                    }],
                    os: OsInventory {
                        product_name: Some("Windows 11 Pro".into()),
                        ..Default::default()
                    },
                })
            }

            fn collect_smbios(&self) -> Result<SmbiosData, String> {
                Ok(SmbiosData {
                    memory_modules: vec![MemoryModuleInfo {
                        slot: Some("DIMM_A1".into()),
                        capacity_bytes: Some(16 * GIB),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
            }

            fn collect_dxgi(&self) -> Result<Vec<GpuInventory>, String> {
                if let Some(delay) = self.delay {
                    std::thread::sleep(delay);
                }
                Err("simulated DXGI failure".into())
            }

            fn collect_wmi_disks(&self) -> Result<Vec<PhysicalDiskInfo>, String> {
                Ok(vec![PhysicalDiskInfo {
                    model: "Test NVMe".into(),
                    size_bytes: Some(512 * GIB),
                    ..Default::default()
                }])
            }

            fn collect_logical_volumes(&self) -> Result<Vec<LogicalVolumeInfo>, String> {
                Ok(Vec::new())
            }
        }

        // Case 1: Immediate DXGI error degrades only GPUs and keeps all other 6 categories intact.
        let fail_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(DxgiFaultAdapters { delay: None }),
            ScanTimeouts::default(),
        );
        let fail_inv = fail_scanner
            .scan()
            .expect("DXGI failure must degrade gracefully");
        assert!(fail_inv.gpus.is_empty());
        assert_eq!(fail_inv.cpu.name.as_deref(), Some("Test CPU"));
        assert_eq!(fail_inv.memory.total_bytes, Some(16 * GIB));
        assert_eq!(
            fail_inv.motherboard_bios.board_product.as_deref(),
            Some("Test Board")
        );
        assert_eq!(fail_inv.storage.disks.len(), 1);
        assert_eq!(fail_inv.storage.volumes.len(), 1);
        assert_eq!(fail_inv.networks.len(), 1);
        assert_eq!(fail_inv.os.product_name.as_deref(), Some("Windows 11 Pro"));
        let note = fail_inv
            .partial_degradation_note
            .as_deref()
            .expect("DXGI failure must record degradation note");
        assert!(note.contains("DXGI"), "unexpected note: {note}");

        // Case 2: Slow DXGI exceeding total timeout degrades only GPUs.
        let timeout_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(DxgiFaultAdapters {
                delay: Some(Duration::from_millis(250)),
            }),
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(40),
                total_timeout: Duration::from_millis(80),
            },
        );
        let timeout_inv = timeout_scanner
            .scan()
            .expect("DXGI timeout must degrade gracefully");
        assert!(timeout_inv.gpus.is_empty());
        assert_eq!(timeout_inv.cpu.name.as_deref(), Some("Test CPU"));
        let timeout_note = timeout_inv
            .partial_degradation_note
            .as_deref()
            .expect("DXGI timeout must record degradation note");
        assert!(
            timeout_note.contains("DXGI") && timeout_note.contains("超时"),
            "unexpected timeout note: {timeout_note}"
        );
    }

    #[test]
    fn reg_enum_action_stops_on_errors_and_overflow_and_skips_more_data() {
        const ERROR_ACCESS_DENIED: u32 = 5;
        const ERROR_INVALID_HANDLE: u32 = 6;
        const ERROR_NO_MORE_ITEMS: u32 = 259;
        const ERROR_KEY_DELETED: u32 = 1018;

        assert_eq!(
            next_reg_enum_action(WIN32_ERROR_SUCCESS, 0),
            RegEnumAction::Accept { next: Some(1) }
        );
        assert_eq!(
            next_reg_enum_action(WIN32_ERROR_SUCCESS, u32::MAX),
            RegEnumAction::Accept { next: None }
        );
        assert_eq!(
            next_reg_enum_action(WIN32_ERROR_MORE_DATA, 4),
            RegEnumAction::Skip { next: Some(5) }
        );
        assert_eq!(
            next_reg_enum_action(WIN32_ERROR_MORE_DATA, u32::MAX),
            RegEnumAction::Skip { next: None }
        );

        for terminal_err in [
            ERROR_NO_MORE_ITEMS,
            ERROR_ACCESS_DENIED,
            ERROR_INVALID_HANDLE,
            ERROR_KEY_DELETED,
        ] {
            assert_eq!(
                next_reg_enum_action(terminal_err, 0),
                RegEnumAction::Stop,
                "Win32 error {terminal_err} must terminate enumeration immediately"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_dxgi_collection_runs_unprivileged_and_excludes_software_adapters() {
        let gpus = collect_dxgi().expect("live unprivileged DXGI collection should succeed");

        let mut seen_integrated = false;
        for gpu in &gpus {
            assert!(!gpu.name.trim().is_empty());
            assert!(
                !gpu.name.contains("Microsoft Basic Render Driver"),
                "software adapter must be filtered out: {gpu:?}"
            );
            if gpu.is_discrete {
                assert!(
                    !seen_integrated,
                    "discrete GPUs must be ordered before integrated GPUs: {gpus:?}"
                );
            } else {
                seen_integrated = true;
            }
        }

        // On desktop hosts with a standard physical GPU, verify driver version & VRAM metadata.
        if let Some(primary) = gpus.first()
            && matches!(primary.vendor.as_deref(), Some("NVIDIA" | "AMD" | "Intel"))
        {
            assert!(
                primary.dedicated_vram_bytes.is_some(),
                "expected dedicated VRAM on live GPU: {primary:?}"
            );
            assert!(
                primary.driver_version.is_some(),
                "expected Display Class driver_version match on live GPU: {primary:?}"
            );
        }
    }
}
