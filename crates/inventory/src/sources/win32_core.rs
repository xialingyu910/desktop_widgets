use contracts::{LogicalVolumeInfo, NetworkAdapterInventory, OsInventory};

use super::Win32CoreData;

const WINDOWS_11_MIN_BUILD: u32 = 22_000;

const DRIVE_TYPE_REMOVABLE: u32 = 2;
const DRIVE_TYPE_FIXED: u32 = 3;

const IF_TYPE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL_VAL: u32 = 131;

#[derive(Clone, Debug, Default)]
struct RawOsInfo {
    kernel_major: Option<u32>,
    kernel_build: Option<u32>,
    registry_product_name: Option<String>,
    registry_display_version: Option<String>,
    registry_release_id: Option<String>,
    registry_build_number: Option<String>,
    registry_ubr: Option<u32>,
    architecture: Option<String>,
}

#[derive(Clone, Debug)]
struct RawVolumeCandidate {
    mount_point: String,
    drive_type: u32,
    label: Option<String>,
    file_system: Option<String>,
    capacity: Option<(u64, u64)>, // (total_bytes, free_bytes)
}

#[derive(Clone, Debug)]
struct RawNetworkRow {
    alias: String,
    description: String,
    if_type: u32,
    is_hardware: bool,
    is_filter: bool,
    is_oper_up: bool,
    tx_link_speed_bps: u64,
    rx_link_speed_bps: u64,
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|s| {
            s.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                .to_string()
        })
        .filter(|s| !s.is_empty())
}

fn build_os_inventory(raw: RawOsInfo) -> OsInventory {
    let build = raw.kernel_build.filter(|&b| b > 0).or_else(|| {
        raw.registry_build_number
            .as_deref()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&b| b > 0)
    });

    let product_name = match non_empty_trimmed(raw.registry_product_name) {
        Some(name) => {
            if build.is_some_and(|b| b >= WINDOWS_11_MIN_BUILD) && name.contains("Windows 10") {
                Some(name.replacen("Windows 10", "Windows 11", 1))
            } else {
                Some(name)
            }
        }
        None => match (raw.kernel_major, build) {
            (_, Some(b)) if b >= WINDOWS_11_MIN_BUILD => Some("Windows 11".into()),
            (Some(10), _) => Some("Windows 10".into()),
            _ => None,
        },
    };

    let display_version = non_empty_trimmed(raw.registry_display_version)
        .or_else(|| non_empty_trimmed(raw.registry_release_id));

    let build_number = match (build, raw.registry_ubr) {
        (Some(b), Some(ubr)) => Some(format!("{b}.{ubr}")),
        (Some(b), None) => Some(b.to_string()),
        (None, _) => None,
    };

    OsInventory {
        product_name,
        display_version,
        build_number,
        architecture: non_empty_trimmed(raw.architecture),
    }
}

fn should_include_drive_type(drive_type: u32) -> bool {
    matches!(drive_type, DRIVE_TYPE_FIXED | DRIVE_TYPE_REMOVABLE)
}

fn filter_and_sort_volumes(candidates: Vec<RawVolumeCandidate>) -> Vec<LogicalVolumeInfo> {
    let mut volumes: Vec<LogicalVolumeInfo> = candidates
        .into_iter()
        .filter_map(|candidate| {
            if !should_include_drive_type(candidate.drive_type) {
                return None;
            }
            let mount_point = non_empty_trimmed(Some(candidate.mount_point))?;
            let (total_bytes, free_bytes) = candidate.capacity?;
            if total_bytes == 0 {
                return None;
            }
            Some(LogicalVolumeInfo {
                mount_point,
                label: non_empty_trimmed(candidate.label),
                file_system: non_empty_trimmed(candidate.file_system),
                total_bytes,
                free_bytes: free_bytes.min(total_bytes),
            })
        })
        .collect();

    volumes.sort_by(|a, b| {
        a.mount_point
            .to_ascii_uppercase()
            .cmp(&b.mount_point.to_ascii_uppercase())
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    volumes
}

fn link_speed_mbps(tx_bps: u64, rx_bps: u64) -> Option<u64> {
    let valid = |bps: u64| -> Option<u64> { (bps > 0 && bps != u64::MAX).then_some(bps) };
    let best_bps = match (valid(tx_bps), valid(rx_bps)) {
        (Some(tx), Some(rx)) => tx.max(rx),
        (Some(tx), None) => tx,
        (None, Some(rx)) => rx,
        (None, None) => return None,
    };
    let mbps = best_bps.saturating_add(500_000) / 1_000_000;
    (mbps > 0).then_some(mbps)
}

fn filter_and_sort_networks(rows: Vec<RawNetworkRow>) -> Vec<NetworkAdapterInventory> {
    let mut nics: Vec<NetworkAdapterInventory> = rows
        .into_iter()
        .filter_map(|row| {
            if !row.is_hardware
                || row.is_filter
                || !row.is_oper_up
                || row.if_type == IF_TYPE_LOOPBACK
                || row.if_type == IF_TYPE_TUNNEL_VAL
            {
                return None;
            }

            let alias = non_empty_trimmed(Some(row.alias));
            let description = non_empty_trimmed(Some(row.description));
            let name = alias.or_else(|| description.clone())?;

            Some(NetworkAdapterInventory {
                name,
                description,
                link_speed_mbps: link_speed_mbps(row.tx_link_speed_bps, row.rx_link_speed_bps),
                is_connected: true,
            })
        })
        .collect();

    nics.sort_by(|a, b| {
        b.link_speed_mbps
            .cmp(&a.link_speed_mbps)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.description.cmp(&b.description))
    });
    nics
}

/// Collects CPU, memory total fallback, motherboard/BIOS registry fallback,
/// logical volumes, active physical NICs, and OS info via native Win32 APIs.
pub(crate) fn collect_win32_core() -> Result<Win32CoreData, String> {
    #[cfg(windows)]
    {
        win32_impl::collect_win32_core()
    }
    #[cfg(not(windows))]
    {
        Err("win32_core channel is only supported on Windows".into())
    }
}

/// Lightweight logical volume enumerator used by `InventoryScanner::refresh_volumes`.
pub(crate) fn collect_logical_volumes() -> Result<Vec<LogicalVolumeInfo>, String> {
    #[cfg(windows)]
    {
        win32_impl::collect_logical_volumes()
    }
    #[cfg(not(windows))]
    {
        Err("win32_core logical volume enumeration is only supported on Windows".into())
    }
}

#[cfg(windows)]
mod win32_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::{addr_of, null_mut};

    use contracts::{
        CpuInventory, LogicalVolumeInfo, MotherboardBiosInventory, NetworkAdapterInventory,
        OsInventory,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError, NO_ERROR,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, MIB_IF_ROW2,
        MIB_IF_TABLE2,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, GetNativeSystemInfo, GlobalMemoryStatusEx,
        MEMORYSTATUSEX, OSVERSIONINFOW, PROCESSOR_ARCHITECTURE_AMD64, PROCESSOR_ARCHITECTURE_ARM,
        PROCESSOR_ARCHITECTURE_ARM64, PROCESSOR_ARCHITECTURE_INTEL, RelationProcessorCore,
        SYSTEM_INFO, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};

    use super::{
        IF_TYPE_LOOPBACK, IF_TYPE_TUNNEL_VAL, RawNetworkRow, RawOsInfo, RawVolumeCandidate,
        build_os_inventory, filter_and_sort_networks, filter_and_sort_volumes,
        should_include_drive_type,
    };
    use crate::sources::Win32CoreData;

    const _: () = {
        assert!(IF_TYPE_LOOPBACK == IF_TYPE_SOFTWARE_LOOPBACK);
        assert!(IF_TYPE_TUNNEL_VAL == IF_TYPE_TUNNEL);
    };

    const CPU_REG_SUBKEY: &str = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0";
    const BIOS_REG_SUBKEY: &str = "HARDWARE\\DESCRIPTION\\System\\BIOS";
    const OS_REG_SUBKEY: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn decode_utf16_z(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    }

    fn read_hklm_string(subkey: &str, value_name: &str) -> Option<String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut byte_len: u32 = 0;

        // SAFETY: `subkey_w` and `value_w` are NUL-terminated UTF-16 strings; passing a null
        // buffer queries the required byte length from HKLM with read-only access.
        let query_status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                value_w.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                &mut byte_len,
            )
        };
        if query_status != ERROR_SUCCESS || byte_len == 0 {
            return None;
        }

        let wide_len = (byte_len as usize).div_ceil(size_of::<u16>());
        let mut buf = vec![0u16; wide_len];
        let mut actual_bytes = (buf.len() * size_of::<u16>()) as u32;

        // SAFETY: `buf` is sized to hold at least `byte_len` bytes and receives a NUL-terminated
        // UTF-16 string when `RegGetValueW` succeeds with `RRF_RT_REG_SZ`.
        let read_status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                value_w.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast::<c_void>(),
                &mut actual_bytes,
            )
        };
        if read_status != ERROR_SUCCESS {
            return None;
        }

        let used_wides = ((actual_bytes as usize) / size_of::<u16>()).min(buf.len());
        let decoded = decode_utf16_z(&buf[..used_wides]);
        (!decoded.is_empty()).then_some(decoded)
    }

    fn read_hklm_dword(subkey: &str, value_name: &str) -> Option<u32> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut data: u32 = 0;
        let mut byte_len: u32 = size_of::<u32>() as u32;

        // SAFETY: `data` has size `sizeof(u32)` matching `RRF_RT_REG_DWORD`.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                value_w.as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&mut data as *mut u32).cast::<c_void>(),
                &mut byte_len,
            )
        };
        (status == ERROR_SUCCESS).then_some(data)
    }

    fn read_native_system_info() -> SYSTEM_INFO {
        // SAFETY: `SYSTEM_INFO` is a plain C struct safe to zero-initialize before
        // `GetNativeSystemInfo` populates all fields.
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid writable `SYSTEM_INFO` out-pointer.
        unsafe { GetNativeSystemInfo(&mut info) };
        info
    }

    fn architecture_from_sys_info(info: &SYSTEM_INFO) -> Option<String> {
        // SAFETY: `GetNativeSystemInfo` populates the `wProcessorArchitecture` union branch.
        let arch = unsafe { info.Anonymous.Anonymous.wProcessorArchitecture };
        let label = match arch {
            PROCESSOR_ARCHITECTURE_AMD64 => "x64",
            PROCESSOR_ARCHITECTURE_ARM64 => "ARM64",
            PROCESSOR_ARCHITECTURE_INTEL => "x86",
            PROCESSOR_ARCHITECTURE_ARM => "ARM",
            _ => return None,
        };
        Some(label.to_string())
    }

    fn count_physical_cores_across_groups() -> Option<u32> {
        let mut required_bytes: u32 = 0;
        // SAFETY: Querying buffer size with null output pointer is the documented pattern for
        // `GetLogicalProcessorInformationEx`.
        let first_ok = unsafe {
            GetLogicalProcessorInformationEx(RelationProcessorCore, null_mut(), &mut required_bytes)
        };
        if first_ok != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        if required_bytes == 0 {
            return None;
        }

        // Allocate via `u64` words so the buffer satisfies pointer/8-byte alignment.
        let mut words = vec![0u64; (required_bytes as usize).div_ceil(size_of::<u64>())];
        let mut byte_len = (words.len() * size_of::<u64>()) as u32;

        // SAFETY: `words` provides a properly aligned buffer of `byte_len` writable bytes.
        let ok = unsafe {
            GetLogicalProcessorInformationEx(
                RelationProcessorCore,
                words
                    .as_mut_ptr()
                    .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>(),
                &mut byte_len,
            )
        };
        if ok == 0 {
            return None;
        }

        let total_bytes = (byte_len as usize).min(words.len() * size_of::<u64>());
        let base = words.as_ptr().cast::<u8>();
        let header_size =
            std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Size) + size_of::<u32>();
        let mut offset = 0usize;
        let mut core_count = 0u32;

        while offset + header_size <= total_bytes {
            // SAFETY: `offset + header_size <= total_bytes` bounds reading `Relationship` and
            // `Size` within `words`, and `read_unaligned` avoids alignment assumptions.
            let (relationship, entry_size) = unsafe {
                let entry_ptr = base
                    .add(offset)
                    .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
                let rel = addr_of!((*entry_ptr).Relationship).read_unaligned();
                let sz = addr_of!((*entry_ptr).Size).read_unaligned() as usize;
                (rel, sz)
            };

            if entry_size < header_size || offset.saturating_add(entry_size) > total_bytes {
                break;
            }
            if relationship == RelationProcessorCore {
                core_count = core_count.saturating_add(1);
            }
            offset += entry_size;
        }

        (core_count > 0).then_some(core_count)
    }

    fn collect_cpu(sys_info: &SYSTEM_INFO) -> CpuInventory {
        let name = read_hklm_string(CPU_REG_SUBKEY, "ProcessorNameString");
        let manufacturer = read_hklm_string(CPU_REG_SUBKEY, "VendorIdentifier");
        let base_clock_mhz = read_hklm_dword(CPU_REG_SUBKEY, "~MHz").filter(|&mhz| mhz > 0);
        let physical_cores = count_physical_cores_across_groups();

        // SAFETY: `ALL_PROCESSOR_GROUPS` queries the active logical processor count across
        // every processor group on the system.
        let active_logical = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        let logical_processors = if active_logical > 0 {
            Some(active_logical)
        } else if sys_info.dwNumberOfProcessors > 0 {
            Some(sys_info.dwNumberOfProcessors)
        } else {
            None
        };

        CpuInventory {
            name,
            manufacturer,
            physical_cores,
            logical_processors,
            base_clock_mhz,
            architecture: architecture_from_sys_info(sys_info),
        }
    }

    fn collect_memory_total_bytes() -> Option<u64> {
        // SAFETY: `MEMORYSTATUSEX` is a plain C struct; `dwLength` is initialized as required.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;

        // SAFETY: `status` is valid and properly sized with `dwLength` set.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        (ok != 0 && status.ullTotalPhys > 0).then_some(status.ullTotalPhys)
    }

    fn collect_motherboard_bios_fallback() -> MotherboardBiosInventory {
        // Deliberately excludes serial numbers and system UUID.
        MotherboardBiosInventory {
            board_manufacturer: read_hklm_string(BIOS_REG_SUBKEY, "BaseBoardManufacturer"),
            board_product: read_hklm_string(BIOS_REG_SUBKEY, "BaseBoardProduct"),
            board_version: read_hklm_string(BIOS_REG_SUBKEY, "BaseBoardVersion"),
            bios_vendor: read_hklm_string(BIOS_REG_SUBKEY, "BIOSVendor"),
            bios_version: read_hklm_string(BIOS_REG_SUBKEY, "BIOSVersion"),
            bios_release_date: read_hklm_string(BIOS_REG_SUBKEY, "BIOSReleaseDate"),
        }
    }

    struct ThreadErrorModeGuard {
        previous_mode: u32,
        active: bool,
    }

    impl ThreadErrorModeGuard {
        fn suppress_critical_errors() -> Self {
            let mut previous_mode = 0u32;
            // SAFETY: Suppressing critical-error popups on the current thread prevents Windows
            // from displaying modal dialogs when probing empty removable drives.
            let ok = unsafe {
                SetThreadErrorMode(
                    SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX,
                    &mut previous_mode,
                )
            };
            Self {
                previous_mode,
                active: ok != 0,
            }
        }
    }

    impl Drop for ThreadErrorModeGuard {
        fn drop(&mut self) {
            if self.active {
                // SAFETY: Restores the exact thread error mode previously returned by
                // `SetThreadErrorMode`.
                unsafe {
                    SetThreadErrorMode(self.previous_mode, null_mut());
                }
            }
        }
    }

    pub(super) fn collect_logical_volumes() -> Result<Vec<LogicalVolumeInfo>, String> {
        let _err_mode = ThreadErrorModeGuard::suppress_critical_errors();

        // SAFETY: `GetLogicalDrives` takes no pointers and returns a bitmask of drive letters.
        let drive_mask = unsafe { GetLogicalDrives() };
        if drive_mask == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("GetLogicalDrives failed with Win32 error {err}"));
        }

        let mut candidates = Vec::new();
        for idx in 0..26u8 {
            if (drive_mask & (1u32 << idx)) == 0 {
                continue;
            }
            let letter = (b'A' + idx) as char;
            let root_w = [letter as u16, b':' as u16, b'\\' as u16, 0];

            // SAFETY: `root_w` is a NUL-terminated UTF-16 drive root path (`X:\`).
            let drive_type = unsafe { GetDriveTypeW(root_w.as_ptr()) };
            if !should_include_drive_type(drive_type) {
                continue;
            }

            let mut free_bytes_available = 0u64;
            let mut total_bytes = 0u64;
            let mut total_free_bytes = 0u64;
            // SAFETY: All pointers are valid writable `u64` out-parameters and `root_w` is
            // NUL-terminated.
            let space_ok = unsafe {
                GetDiskFreeSpaceExW(
                    root_w.as_ptr(),
                    &mut free_bytes_available,
                    &mut total_bytes,
                    &mut total_free_bytes,
                )
            };

            let capacity = (space_ok != 0).then_some((total_bytes, free_bytes_available));
            let (label, file_system) = if capacity.is_some_and(|(total, _)| total > 0) {
                let mut label_buf = [0u16; 261];
                let mut fs_buf = [0u16; 261];
                // SAFETY: `lpVolumeSerialNumber` is explicitly null so volume serial numbers are
                // never queried; output buffers and lengths match.
                let info_ok = unsafe {
                    GetVolumeInformationW(
                        root_w.as_ptr(),
                        label_buf.as_mut_ptr(),
                        label_buf.len() as u32,
                        null_mut(),
                        null_mut(),
                        null_mut(),
                        fs_buf.as_mut_ptr(),
                        fs_buf.len() as u32,
                    )
                };
                if info_ok != 0 {
                    (
                        Some(decode_utf16_z(&label_buf)),
                        Some(decode_utf16_z(&fs_buf)),
                    )
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };

            candidates.push(RawVolumeCandidate {
                mount_point: format!("{letter}:\\"),
                drive_type,
                label,
                file_system,
                capacity,
            });
        }

        let volumes = filter_and_sort_volumes(candidates);
        if volumes.is_empty() {
            return Err("no ready logical volumes found".into());
        }
        Ok(volumes)
    }

    struct MibIfTable2Guard(*mut MIB_IF_TABLE2);

    impl Drop for MibIfTable2Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `GetIfTable2` and is freed exactly once here.
                unsafe { FreeMibTable(self.0.cast::<c_void>()) };
            }
        }
    }

    fn collect_active_physical_networks() -> Result<Vec<NetworkAdapterInventory>, String> {
        // `MIB_IF_ROW2.InterfaceAndOperStatusFlags` bit positions per Windows SDK `netioapi.h`:
        // bit 0 = HardwareInterface, bit 1 = FilterInterface.
        const HARDWARE_INTERFACE_BIT: u8 = 1 << 0;
        const FILTER_INTERFACE_BIT: u8 = 1 << 1;

        let mut table_ptr: *mut MIB_IF_TABLE2 = null_mut();
        // SAFETY: `table_ptr` receives an IP Helper allocation released by `MibIfTable2Guard`.
        let status = unsafe { GetIfTable2(&mut table_ptr) };
        if status != NO_ERROR {
            return Err(format!("GetIfTable2 failed with Win32 error {status}"));
        }
        if table_ptr.is_null() {
            return Err("GetIfTable2 returned null table pointer".into());
        }
        let _guard = MibIfTable2Guard(table_ptr);

        // SAFETY: `table_ptr` is non-null and holds `NumEntries` contiguous `MIB_IF_ROW2` entries
        // starting at `Table`.
        let rows = unsafe {
            let num_entries = (*table_ptr).NumEntries as usize;
            let first_row = addr_of!((*table_ptr).Table).cast::<MIB_IF_ROW2>();
            std::slice::from_raw_parts(first_row, num_entries)
        };

        // Deliberately never reads `PhysicalAddress` or `PermanentPhysicalAddress` (MAC).
        let raw_rows = rows
            .iter()
            .map(|row| {
                let flags = row.InterfaceAndOperStatusFlags._bitfield;
                RawNetworkRow {
                    alias: decode_utf16_z(&row.Alias),
                    description: decode_utf16_z(&row.Description),
                    if_type: row.Type,
                    is_hardware: (flags & HARDWARE_INTERFACE_BIT) != 0,
                    is_filter: (flags & FILTER_INTERFACE_BIT) != 0,
                    is_oper_up: row.OperStatus == IfOperStatusUp,
                    tx_link_speed_bps: row.TransmitLinkSpeed,
                    rx_link_speed_bps: row.ReceiveLinkSpeed,
                }
            })
            .collect();

        Ok(filter_and_sort_networks(raw_rows))
    }

    fn read_kernel_version() -> Option<(u32, u32)> {
        type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;

        let ntdll_w = to_wide_null("ntdll.dll");
        // SAFETY: `ntdll.dll` is always loaded in every Windows process; `GetModuleHandleW` does
        // not increment reference count and takes a NUL-terminated UTF-16 module name.
        let module = unsafe { GetModuleHandleW(ntdll_w.as_ptr()) };
        if module.is_null() {
            return None;
        }

        // SAFETY: `"RtlGetVersion\0"` is a valid NUL-terminated ASCII symbol name in `ntdll.dll`.
        let proc = unsafe { GetProcAddress(module, c"RtlGetVersion".as_ptr().cast::<u8>()) }?;
        // SAFETY: `RtlGetVersion` has the documented `NTSTATUS (NTAPI *)(PRTL_OSVERSIONINFOW)`
        // signature.
        let rtl_get_version: RtlGetVersionFn = unsafe { std::mem::transmute(proc) };

        // SAFETY: `OSVERSIONINFOW` is a plain C struct with `dwOSVersionInfoSize` set.
        let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
        info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;

        // SAFETY: `info` is properly initialized and writable.
        let status = unsafe { rtl_get_version(&mut info) };
        (status == 0 && info.dwBuildNumber > 0).then_some((info.dwMajorVersion, info.dwBuildNumber))
    }

    fn collect_os(sys_info: &SYSTEM_INFO) -> OsInventory {
        let kernel_ver = read_kernel_version();
        let registry_build = read_hklm_string(OS_REG_SUBKEY, "CurrentBuildNumber")
            .or_else(|| read_hklm_string(OS_REG_SUBKEY, "CurrentBuild"));

        build_os_inventory(RawOsInfo {
            kernel_major: kernel_ver.map(|(major, _)| major),
            kernel_build: kernel_ver.map(|(_, build)| build),
            registry_product_name: read_hklm_string(OS_REG_SUBKEY, "ProductName"),
            registry_display_version: read_hklm_string(OS_REG_SUBKEY, "DisplayVersion"),
            registry_release_id: read_hklm_string(OS_REG_SUBKEY, "ReleaseId"),
            registry_build_number: registry_build,
            registry_ubr: read_hklm_dword(OS_REG_SUBKEY, "UBR"),
            architecture: architecture_from_sys_info(sys_info),
        })
    }

    fn has_any_core_data(data: &Win32CoreData) -> bool {
        data.cpu != CpuInventory::default()
            || data.memory_total_bytes.is_some()
            || data.motherboard_bios != MotherboardBiosInventory::default()
            || !data.volumes.is_empty()
            || !data.networks.is_empty()
            || data.os != OsInventory::default()
    }

    pub(super) fn collect_win32_core() -> Result<Win32CoreData, String> {
        let sys_info = read_native_system_info();
        let data = Win32CoreData {
            cpu: collect_cpu(&sys_info),
            memory_total_bytes: collect_memory_total_bytes(),
            motherboard_bios: collect_motherboard_bios_fallback(),
            volumes: collect_logical_volumes().unwrap_or_default(),
            networks: collect_active_physical_networks().unwrap_or_default(),
            os: collect_os(&sys_info),
        };

        if has_any_core_data(&data) {
            Ok(data)
        } else {
            Err("win32_core failed to collect any hardware data".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_inventory_fixes_windows_11_name_when_build_is_22000_or_higher() {
        let win11_boundary = build_os_inventory(RawOsInfo {
            kernel_major: Some(10),
            kernel_build: Some(22000),
            registry_product_name: Some("Windows 10 Pro".into()),
            registry_display_version: Some("21H2".into()),
            registry_ubr: Some(194),
            architecture: Some("x64".into()),
            ..Default::default()
        });
        assert_eq!(
            win11_boundary.product_name.as_deref(),
            Some("Windows 11 Pro")
        );
        assert_eq!(win11_boundary.display_version.as_deref(), Some("21H2"));
        assert_eq!(win11_boundary.build_number.as_deref(), Some("22000.194"));
        assert_eq!(win11_boundary.architecture.as_deref(), Some("x64"));

        let win11_home = build_os_inventory(RawOsInfo {
            kernel_major: Some(10),
            kernel_build: Some(22631),
            registry_product_name: Some("Windows 10 Home".into()),
            registry_display_version: Some("23H2".into()),
            registry_ubr: Some(3880),
            architecture: Some("x64".into()),
            ..Default::default()
        });
        assert_eq!(win11_home.product_name.as_deref(), Some("Windows 11 Home"));
        assert_eq!(win11_home.build_number.as_deref(), Some("22631.3880"));

        let already_win11 = build_os_inventory(RawOsInfo {
            kernel_major: Some(10),
            kernel_build: Some(26100),
            registry_product_name: Some("Windows 11 Enterprise".into()),
            registry_display_version: Some("24H2".into()),
            registry_ubr: None,
            architecture: Some("ARM64".into()),
            ..Default::default()
        });
        assert_eq!(
            already_win11.product_name.as_deref(),
            Some("Windows 11 Enterprise")
        );
        assert_eq!(already_win11.build_number.as_deref(), Some("26100"));
        assert_eq!(already_win11.architecture.as_deref(), Some("ARM64"));
    }

    #[test]
    fn os_inventory_preserves_windows_10_below_22000_and_prefers_kernel_build() {
        let win10 = build_os_inventory(RawOsInfo {
            kernel_major: Some(10),
            kernel_build: Some(19045),
            registry_product_name: Some("Windows 10 Pro".into()),
            registry_display_version: None,
            registry_release_id: Some("2009".into()),
            registry_build_number: Some("18362".into()), // stale/different registry value
            registry_ubr: Some(4651),
            architecture: Some("x64".into()),
        });
        assert_eq!(win10.product_name.as_deref(), Some("Windows 10 Pro"));
        assert_eq!(win10.display_version.as_deref(), Some("2009"));
        assert_eq!(win10.build_number.as_deref(), Some("19045.4651"));

        let fallback_registry_build = build_os_inventory(RawOsInfo {
            kernel_major: None,
            kernel_build: None,
            registry_product_name: Some("Windows 10 Pro".into()),
            registry_build_number: Some("22621".into()),
            registry_ubr: Some(1702),
            ..Default::default()
        });
        assert_eq!(
            fallback_registry_build.product_name.as_deref(),
            Some("Windows 11 Pro")
        );
        assert_eq!(
            fallback_registry_build.build_number.as_deref(),
            Some("22621.1702")
        );
    }

    #[test]
    fn volume_filtering_keeps_ready_fixed_and_removable_and_excludes_remote_cdrom_unready_and_zero()
    {
        const DRIVE_TYPE_UNKNOWN: u32 = 0;
        const DRIVE_TYPE_NO_ROOT_DIR: u32 = 1;
        const DRIVE_TYPE_REMOTE: u32 = 4;
        const DRIVE_TYPE_CDROM: u32 = 5;
        const DRIVE_TYPE_RAMDISK: u32 = 6;

        assert!(should_include_drive_type(DRIVE_TYPE_FIXED));
        assert!(should_include_drive_type(DRIVE_TYPE_REMOVABLE));
        assert!(!should_include_drive_type(DRIVE_TYPE_UNKNOWN));
        assert!(!should_include_drive_type(DRIVE_TYPE_NO_ROOT_DIR));
        assert!(!should_include_drive_type(DRIVE_TYPE_REMOTE));
        assert!(!should_include_drive_type(DRIVE_TYPE_CDROM));
        assert!(!should_include_drive_type(DRIVE_TYPE_RAMDISK));

        let volumes = filter_and_sort_volumes(vec![
            RawVolumeCandidate {
                mount_point: "Z:\\".into(),
                drive_type: DRIVE_TYPE_REMOTE,
                label: Some("NAS".into()),
                file_system: Some("NTFS".into()),
                capacity: Some((4_000_000_000_000, 1_000_000_000_000)),
            },
            RawVolumeCandidate {
                mount_point: "F:\\".into(),
                drive_type: DRIVE_TYPE_CDROM,
                label: Some("DVD".into()),
                file_system: Some("UDF".into()),
                capacity: Some((4_700_000_000, 0)),
            },
            RawVolumeCandidate {
                mount_point: "G:\\".into(),
                drive_type: DRIVE_TYPE_REMOVABLE,
                label: None,
                file_system: None,
                capacity: None, // unready card reader
            },
            RawVolumeCandidate {
                mount_point: "H:\\".into(),
                drive_type: DRIVE_TYPE_FIXED,
                label: Some("Zero".into()),
                file_system: Some("NTFS".into()),
                capacity: Some((0, 0)), // zero-byte volume
            },
            RawVolumeCandidate {
                mount_point: "E:\\".into(),
                drive_type: DRIVE_TYPE_REMOVABLE,
                label: Some("   ".into()),
                file_system: Some("exFAT".into()),
                capacity: Some((64_000, 70_000)), // free clamped to total
            },
            RawVolumeCandidate {
                mount_point: "C:\\".into(),
                drive_type: DRIVE_TYPE_FIXED,
                label: Some("System".into()),
                file_system: Some("NTFS".into()),
                capacity: Some((500_000, 200_000)),
            },
        ]);

        assert_eq!(volumes.len(), 2);
        assert_eq!(volumes[0].mount_point, "C:\\");
        assert_eq!(volumes[0].label.as_deref(), Some("System"));
        assert_eq!(volumes[0].file_system.as_deref(), Some("NTFS"));
        assert_eq!(volumes[0].total_bytes, 500_000);
        assert_eq!(volumes[0].free_bytes, 200_000);

        assert_eq!(volumes[1].mount_point, "E:\\");
        assert_eq!(volumes[1].label, None);
        assert_eq!(volumes[1].file_system.as_deref(), Some("exFAT"));
        assert_eq!(volumes[1].total_bytes, 64_000);
        assert_eq!(volumes[1].free_bytes, 64_000);
    }

    #[test]
    fn network_filtering_keeps_only_connected_non_filter_physical_adapters_and_sorts() {
        let nics = filter_and_sort_networks(vec![
            // Loopback -> excluded
            RawNetworkRow {
                alias: "Loopback Pseudo-Interface 1".into(),
                description: "Software Loopback Interface 1".into(),
                if_type: IF_TYPE_LOOPBACK,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: 1_073_741_824,
                rx_link_speed_bps: 1_073_741_824,
            },
            // Tunnel -> excluded
            RawNetworkRow {
                alias: "Teredo Tunneling".into(),
                description: "Microsoft Teredo Tunneling Adapter".into(),
                if_type: IF_TYPE_TUNNEL_VAL,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: 1_000_000_000,
                rx_link_speed_bps: 1_000_000_000,
            },
            // Virtual / software adapter (HardwareInterface == false) -> excluded
            RawNetworkRow {
                alias: "vEthernet (WSL)".into(),
                description: "Hyper-V Virtual Ethernet Adapter".into(),
                if_type: 6,
                is_hardware: false,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: 10_000_000_000,
                rx_link_speed_bps: 10_000_000_000,
            },
            // NDIS lightweight filter stacked over physical NIC -> excluded
            RawNetworkRow {
                alias: "以太网".into(),
                description: "Intel I225-V-WFP Native MAC Layer LightWeight Filter-0000".into(),
                if_type: 6,
                is_hardware: true,
                is_filter: true,
                is_oper_up: true,
                tx_link_speed_bps: 2_500_000_000,
                rx_link_speed_bps: 2_500_000_000,
            },
            // Disconnected physical NIC -> excluded
            RawNetworkRow {
                alias: "以太网 2".into(),
                description: "Realtek PCIe GbE Family Controller".into(),
                if_type: 6,
                is_hardware: true,
                is_filter: false,
                is_oper_up: false,
                tx_link_speed_bps: 1_000_000_000,
                rx_link_speed_bps: 1_000_000_000,
            },
            // Active Wi-Fi (tx/rx differ slightly, round to nearest Mbps)
            RawNetworkRow {
                alias: "Wi-Fi".into(),
                description: "Intel(R) Wi-Fi 6E AX211".into(),
                if_type: 71,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: 866_700_000,
                rx_link_speed_bps: 1_201_000_000,
            },
            // Active Ethernet (2500 Mbps)
            RawNetworkRow {
                alias: "以太网".into(),
                description: "Intel(R) Ethernet Controller I225-V".into(),
                if_type: 6,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: 2_500_000_000,
                rx_link_speed_bps: 2_500_000_000,
            },
            // Active NIC with unknown speed (u64::MAX) and empty alias (falls back to description)
            RawNetworkRow {
                alias: "   ".into(),
                description: "USB Gigabit Ethernet".into(),
                if_type: 6,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: u64::MAX,
                rx_link_speed_bps: 0,
            },
            // Active NIC tying with Wi-Fi speed (1201 Mbps) to test name tie-breaker
            RawNetworkRow {
                alias: "Adapter A".into(),
                description: "Secondary NIC".into(),
                if_type: 6,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                tx_link_speed_bps: 1_201_000_000,
                rx_link_speed_bps: 1_201_000_000,
            },
        ]);

        assert_eq!(nics.len(), 4);

        assert_eq!(nics[0].name, "以太网");
        assert_eq!(
            nics[0].description.as_deref(),
            Some("Intel(R) Ethernet Controller I225-V")
        );
        assert_eq!(nics[0].link_speed_mbps, Some(2500));
        assert!(nics[0].is_connected);

        assert_eq!(nics[1].name, "Adapter A");
        assert_eq!(nics[1].link_speed_mbps, Some(1201));
        assert!(nics[1].is_connected);

        assert_eq!(nics[2].name, "Wi-Fi");
        assert_eq!(nics[2].link_speed_mbps, Some(1201));
        assert!(nics[2].is_connected);

        assert_eq!(nics[3].name, "USB Gigabit Ethernet");
        assert_eq!(nics[3].link_speed_mbps, None);
        assert!(nics[3].is_connected);
    }

    #[test]
    fn nul_wrapped_whitespace_is_trimmed_to_empty() {
        assert_eq!(non_empty_trimmed(Some("\0   \0".into())), None);
        assert_eq!(non_empty_trimmed(Some("  \0\t\0  ".into())), None);
        assert_eq!(
            non_empty_trimmed(Some("\0  C:\\  \0".into())),
            Some("C:\\".into())
        );

        let volumes = filter_and_sort_volumes(vec![
            RawVolumeCandidate {
                mount_point: "\0   \0".into(),
                drive_type: DRIVE_TYPE_FIXED,
                label: Some("Ghost".into()),
                file_system: Some("NTFS".into()),
                capacity: Some((1000, 500)),
            },
            RawVolumeCandidate {
                mount_point: "\0 C:\\ \0".into(),
                drive_type: DRIVE_TYPE_FIXED,
                label: Some("\0   \0".into()),
                file_system: Some("NTFS".into()),
                capacity: Some((1000, 500)),
            },
        ]);

        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].mount_point, "C:\\");
        assert_eq!(volumes[0].label, None);
    }
}
