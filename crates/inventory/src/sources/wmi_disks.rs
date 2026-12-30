use contracts::PhysicalDiskInfo;

use crate::sanitize::{clean_optional_text, sanitize_disks};

const MSFT_PHYSICAL_DISK_QUERY: &str =
    "SELECT FriendlyName, Model, BusType, MediaType, Size FROM MSFT_PhysicalDisk";
const WIN32_DISK_DRIVE_QUERY: &str =
    "SELECT Model, InterfaceType, MediaType, Size FROM Win32_DiskDrive";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RawMsftPhysicalDisk {
    friendly_name: Option<String>,
    model: Option<String>,
    bus_type: Option<u16>,
    media_type: Option<u16>,
    size_bytes: Option<u64>,
}

fn map_msft_bus_type(bus_type: u16) -> Option<&'static str> {
    match bus_type {
        1 => Some("SCSI"),
        2 => Some("ATAPI"),
        3 => Some("ATA"),
        4 => Some("IEEE 1394"),
        5 => Some("SSA"),
        6 => Some("Fibre Channel"),
        7 => Some("USB"),
        8 => Some("RAID"),
        9 => Some("iSCSI"),
        10 => Some("SAS"),
        11 => Some("SATA"),
        12 => Some("SD"),
        13 => Some("MMC"),
        14 => Some("Virtual"),
        15 => Some("File Backed Virtual"),
        16 => Some("Storage Spaces"),
        17 => Some("NVMe"),
        18 => Some("SCM"),
        _ => None,
    }
}

fn map_msft_media_type(media_type: u16) -> Option<&'static str> {
    match media_type {
        3 => Some("HDD"),
        4 => Some("SSD"),
        5 => Some("SCM"),
        _ => None,
    }
}

fn build_msft_physical_disks(rows: Vec<RawMsftPhysicalDisk>) -> Vec<PhysicalDiskInfo> {
    let disks = rows
        .into_iter()
        .map(|row| {
            let model = clean_optional_text(row.friendly_name)
                .or_else(|| clean_optional_text(row.model))
                .unwrap_or_default();
            PhysicalDiskInfo {
                model,
                interface_type: row.bus_type.and_then(map_msft_bus_type).map(str::to_string),
                media_type: row
                    .media_type
                    .and_then(map_msft_media_type)
                    .map(str::to_string),
                size_bytes: row.size_bytes.filter(|&b| b > 0),
            }
        })
        .collect();
    sanitize_disks(disks)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RawWin32DiskDrive {
    model: Option<String>,
    interface_type: Option<String>,
    media_type: Option<String>,
    size_bytes: Option<u64>,
}

fn build_win32_disk_drives(rows: Vec<RawWin32DiskDrive>) -> Vec<PhysicalDiskInfo> {
    let disks = rows
        .into_iter()
        .map(|row| PhysicalDiskInfo {
            model: row.model.unwrap_or_default(),
            interface_type: row.interface_type,
            media_type: row.media_type,
            size_bytes: row.size_bytes.filter(|&b| b > 0),
        })
        .collect();
    sanitize_disks(disks)
}

fn resolve_wmi_disks<FPrimary, FFallback>(
    query_primary: FPrimary,
    query_fallback: FFallback,
) -> Result<Vec<PhysicalDiskInfo>, String>
where
    FPrimary: FnOnce() -> Result<Vec<RawMsftPhysicalDisk>, String>,
    FFallback: FnOnce() -> Result<Vec<RawWin32DiskDrive>, String>,
{
    let primary_err = match query_primary() {
        Ok(rows) => {
            let disks = build_msft_physical_disks(rows);
            if !disks.is_empty() {
                return Ok(disks);
            }
            None
        }
        Err(err) => Some(err),
    };

    match query_fallback() {
        Ok(rows) => Ok(build_win32_disk_drives(rows)),
        Err(fallback_err) => match primary_err {
            Some(primary) => Err(format!(
                "MSFT_PhysicalDisk failed ({primary}); Win32_DiskDrive fallback failed ({fallback_err})"
            )),
            None => Err(format!(
                "MSFT_PhysicalDisk returned no valid disks; Win32_DiskDrive fallback failed ({fallback_err})"
            )),
        },
    }
}

/// Collects physical disk models, bus interfaces, media types, and capacities
/// via an isolated MTA COM WMI session.
pub(crate) fn collect_wmi_disks() -> Result<Vec<PhysicalDiskInfo>, String> {
    #[cfg(windows)]
    {
        win_impl::collect_wmi_disks_windows()
    }
    #[cfg(not(windows))]
    {
        Err("wmi_disks channel is only supported on Windows".into())
    }
}

#[cfg(windows)]
mod win_impl {
    use contracts::PhysicalDiskInfo;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, RPC_E_TOO_LATE, S_FALSE, S_OK};
    use windows::Win32::Security::PSECURITY_DESCRIPTOR;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoInitializeSecurity, CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
    use windows::Win32::System::Variant::{VT_EMPTY, VT_NULL};
    use windows::Win32::System::Wmi::{
        IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices,
        WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_S_FALSE, WBEM_S_TIMEDOUT,
        WbemLocator,
    };
    use windows::core::{BSTR, HRESULT, IUnknown, Interface, PCWSTR, Param, VARIANT, w};

    use super::{
        MSFT_PHYSICAL_DISK_QUERY, RawMsftPhysicalDisk, RawWin32DiskDrive, WIN32_DISK_DRIVE_QUERY,
        resolve_wmi_disks,
    };

    const STORAGE_NAMESPACE: &str = r"ROOT\Microsoft\Windows\Storage";
    const CIMV2_NAMESPACE: &str = r"ROOT\CIMV2";
    const WMI_NEXT_TIMEOUT_MS: i32 = 2_500;

    pub(super) struct ComMtaGuard {
        should_uninit: bool,
    }

    impl ComMtaGuard {
        pub(super) fn init() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // Thread already initialized COM in another apartment model;
                // never call CoUninitialize on exit.
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(format!(
                    "CoInitializeEx(COINIT_MULTITHREADED) failed: {hr:?}"
                ))
            }
        }
    }

    impl Drop for ComMtaGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    pub(super) fn collect_wmi_disks_windows() -> Result<Vec<PhysicalDiskInfo>, String> {
        let _com_guard = ComMtaGuard::init()?;
        // Execute the entire COM/WMI session in a nested function so every COM interface
        // and VARIANT is released before `ComMtaGuard::drop` calls `CoUninitialize`.
        run_wmi_session()
    }

    fn create_wbem_locator() -> Result<IWbemLocator, String> {
        let sec_res = unsafe {
            CoInitializeSecurity(
                PSECURITY_DESCRIPTOR::default(),
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            )
        };
        if let Err(err) = sec_res
            && err.code() != RPC_E_TOO_LATE
        {
            return Err(format!("CoInitializeSecurity failed: {err}"));
        }

        unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }
            .map_err(|err| format!("CoCreateInstance(WbemLocator) failed: {err}"))
    }

    fn run_wmi_session() -> Result<Vec<PhysicalDiskInfo>, String> {
        let locator = create_wbem_locator()?;
        resolve_wmi_disks(
            || query_msft_physical_disks(&locator),
            || query_win32_disk_drives(&locator),
        )
    }

    #[cfg(test)]
    pub(super) fn query_win32_disk_drives_standalone() -> Result<Vec<RawWin32DiskDrive>, String> {
        let locator = create_wbem_locator()?;
        query_win32_disk_drives(&locator)
    }

    fn set_proxy_blanket<T>(proxy: &T, context: &str) -> Result<(), String>
    where
        T: Interface,
        for<'a> &'a T: Param<IUnknown>,
    {
        unsafe {
            CoSetProxyBlanket(
                proxy,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        }
        .map_err(|err| format!("CoSetProxyBlanket({context}) failed: {err}"))
    }

    fn connect_namespace(locator: &IWbemLocator, namespace: &str) -> Result<IWbemServices, String> {
        let ns = BSTR::from(namespace);
        let empty = BSTR::new();
        let services =
            unsafe { locator.ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None) }
                .map_err(|err| format!("IWbemLocator::ConnectServer({namespace}) failed: {err}"))?;

        set_proxy_blanket(&services, namespace)?;
        Ok(services)
    }

    fn exec_wql(services: &IWbemServices, query: &str) -> Result<IEnumWbemClassObject, String> {
        let lang = BSTR::from("WQL");
        let wql = BSTR::from(query);
        let enumerator = unsafe {
            services.ExecQuery(
                &lang,
                &wql,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(|err| format!("IWbemServices::ExecQuery failed: {err}"))?;

        // Apply IMPERSONATE blanket to the enumerator proxy as well so `Next()` succeeds
        // even when a GUI host initialized process-wide COM security with IDENTIFY.
        set_proxy_blanket(&enumerator, "IEnumWbemClassObject")?;
        Ok(enumerator)
    }

    fn for_each_wmi_object<F>(enumerator: &IEnumWbemClassObject, mut visit: F) -> Result<(), String>
    where
        F: FnMut(&IWbemClassObject),
    {
        loop {
            let mut batch: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            let hr = unsafe { enumerator.Next(WMI_NEXT_TIMEOUT_MS, &mut batch, &mut returned) };

            if hr == HRESULT(WBEM_S_TIMEDOUT.0) {
                return Err("IEnumWbemClassObject::Next timed out".into());
            }
            if hr.is_err() {
                return Err(format!("IEnumWbemClassObject::Next failed: {hr:?}"));
            }
            if returned == 0 {
                break;
            }

            for obj in batch.into_iter().take(returned as usize).flatten() {
                visit(&obj);
            }

            if hr == HRESULT(WBEM_S_FALSE.0) {
                break;
            }
        }
        Ok(())
    }

    fn query_msft_physical_disks(
        locator: &IWbemLocator,
    ) -> Result<Vec<RawMsftPhysicalDisk>, String> {
        let services = connect_namespace(locator, STORAGE_NAMESPACE)?;
        let enumerator = exec_wql(&services, MSFT_PHYSICAL_DISK_QUERY)?;
        let mut rows = Vec::new();
        for_each_wmi_object(&enumerator, |obj| {
            rows.push(RawMsftPhysicalDisk {
                friendly_name: get_string(obj, w!("FriendlyName")),
                model: get_string(obj, w!("Model")),
                bus_type: get_u16(obj, w!("BusType")),
                media_type: get_u16(obj, w!("MediaType")),
                size_bytes: get_u64(obj, w!("Size")),
            });
        })?;
        Ok(rows)
    }

    fn query_win32_disk_drives(locator: &IWbemLocator) -> Result<Vec<RawWin32DiskDrive>, String> {
        let services = connect_namespace(locator, CIMV2_NAMESPACE)?;
        let enumerator = exec_wql(&services, WIN32_DISK_DRIVE_QUERY)?;
        let mut rows = Vec::new();
        for_each_wmi_object(&enumerator, |obj| {
            rows.push(RawWin32DiskDrive {
                model: get_string(obj, w!("Model")),
                interface_type: get_string(obj, w!("InterfaceType")),
                media_type: get_string(obj, w!("MediaType")),
                size_bytes: get_u64(obj, w!("Size")),
            });
        })?;
        Ok(rows)
    }

    fn get_variant(obj: &IWbemClassObject, name: PCWSTR) -> Option<VARIANT> {
        let mut value = VARIANT::new();
        if unsafe { obj.Get(name, 0, &mut value, None, None) }.is_err() {
            return None;
        }
        let vt = unsafe { value.as_raw().Anonymous.Anonymous.vt };
        if vt == VT_EMPTY.0 || vt == VT_NULL.0 {
            return None;
        }
        Some(value)
    }

    fn get_string(obj: &IWbemClassObject, name: PCWSTR) -> Option<String> {
        let value = get_variant(obj, name)?;
        BSTR::try_from(&value).ok().map(|bstr| bstr.to_string())
    }

    fn get_u16(obj: &IWbemClassObject, name: PCWSTR) -> Option<u16> {
        let value = get_variant(obj, name)?;
        u16::try_from(&value).ok().or_else(|| {
            BSTR::try_from(&value)
                .ok()
                .and_then(|bstr| bstr.to_string().trim().parse::<u16>().ok())
        })
    }

    fn get_u64(obj: &IWbemClassObject, name: PCWSTR) -> Option<u64> {
        let value = get_variant(obj, name)?;
        u64::try_from(&value).ok().or_else(|| {
            BSTR::try_from(&value)
                .ok()
                .and_then(|bstr| bstr.to_string().trim().parse::<u64>().ok())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sanitize::FALLBACK_DISK_NAME;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn wql_queries_never_request_serial_number() {
        assert!(
            !MSFT_PHYSICAL_DISK_QUERY
                .to_ascii_lowercase()
                .contains("serial"),
            "MSFT_PhysicalDisk query must never request SerialNumber: {MSFT_PHYSICAL_DISK_QUERY}"
        );
        assert!(
            !WIN32_DISK_DRIVE_QUERY
                .to_ascii_lowercase()
                .contains("serial"),
            "Win32_DiskDrive query must never request SerialNumber: {WIN32_DISK_DRIVE_QUERY}"
        );
    }

    #[test]
    fn maps_msft_physical_disk_bus_types_media_types_sizes_and_sanitizes_models() {
        let rows = vec![
            RawMsftPhysicalDisk {
                friendly_name: Some("  Samsung SSD 990 PRO 2TB  ".into()),
                model: Some("Samsung SSD 990 PRO".into()),
                bus_type: Some(17),  // NVMe
                media_type: Some(4), // SSD
                size_bytes: Some(2000 * GIB),
            },
            RawMsftPhysicalDisk {
                // Placeholder FriendlyName falls back to valid Model.
                friendly_name: Some("To Be Filled By O.E.M.".into()),
                model: Some("ST4000DM004-2CV104".into()),
                bus_type: Some(11),  // SATA
                media_type: Some(3), // HDD
                size_bytes: Some(4000 * GIB),
            },
            RawMsftPhysicalDisk {
                // Both FriendlyName and Model are placeholders, but specs exist -> FALLBACK_DISK_NAME.
                friendly_name: Some("Default string".into()),
                model: Some("   ".into()),
                bus_type: Some(7),   // USB
                media_type: Some(5), // SCM
                size_bytes: Some(128 * GIB),
            },
            RawMsftPhysicalDisk {
                // Unspecified bus/media (0) and 0 size become None; valid model preserved.
                friendly_name: Some("Generic Storage".into()),
                model: None,
                bus_type: Some(0),
                media_type: Some(0),
                size_bytes: Some(0),
            },
            RawMsftPhysicalDisk {
                // Completely empty/placeholder row must be dropped.
                friendly_name: Some("Unknown".into()),
                model: Some("N/A".into()),
                bus_type: Some(0),
                media_type: Some(0),
                size_bytes: Some(0),
            },
            RawMsftPhysicalDisk {
                friendly_name: Some("SAS Array".into()),
                model: None,
                bus_type: Some(10), // SAS
                media_type: Some(3),
                size_bytes: Some(8000 * GIB),
            },
            RawMsftPhysicalDisk {
                friendly_name: Some("SCSI Disk".into()),
                model: None,
                bus_type: Some(1), // SCSI
                media_type: None,
                size_bytes: Some(500 * GIB),
            },
            RawMsftPhysicalDisk {
                friendly_name: Some("RAID Volume".into()),
                model: None,
                bus_type: Some(8), // RAID
                media_type: Some(4),
                size_bytes: Some(1000 * GIB),
            },
            RawMsftPhysicalDisk {
                friendly_name: Some("Spaces Pool".into()),
                model: None,
                bus_type: Some(16), // Storage Spaces
                media_type: Some(4),
                size_bytes: Some(1000 * GIB),
            },
            RawMsftPhysicalDisk {
                friendly_name: Some("SD Card".into()),
                model: None,
                bus_type: Some(12), // SD
                media_type: None,
                size_bytes: Some(64 * GIB),
            },
            RawMsftPhysicalDisk {
                friendly_name: Some("eMMC Drive".into()),
                model: None,
                bus_type: Some(13), // MMC
                media_type: None,
                size_bytes: Some(64 * GIB),
            },
        ];

        let disks = build_msft_physical_disks(rows);
        assert_eq!(disks.len(), 10);

        assert_eq!(
            disks[0],
            PhysicalDiskInfo {
                model: "Samsung SSD 990 PRO 2TB".into(),
                interface_type: Some("NVMe".into()),
                media_type: Some("SSD".into()),
                size_bytes: Some(2000 * GIB),
            }
        );
        assert_eq!(
            disks[1],
            PhysicalDiskInfo {
                model: "ST4000DM004-2CV104".into(),
                interface_type: Some("SATA".into()),
                media_type: Some("HDD".into()),
                size_bytes: Some(4000 * GIB),
            }
        );
        assert_eq!(
            disks[2],
            PhysicalDiskInfo {
                model: FALLBACK_DISK_NAME.into(),
                interface_type: Some("USB".into()),
                media_type: Some("SCM".into()),
                size_bytes: Some(128 * GIB),
            }
        );
        assert_eq!(
            disks[3],
            PhysicalDiskInfo {
                model: "Generic Storage".into(),
                interface_type: None,
                media_type: None,
                size_bytes: None,
            }
        );
        assert_eq!(disks[4].interface_type.as_deref(), Some("SAS"));
        assert_eq!(disks[5].interface_type.as_deref(), Some("SCSI"));
        assert_eq!(disks[6].interface_type.as_deref(), Some("RAID"));
        assert_eq!(disks[7].interface_type.as_deref(), Some("Storage Spaces"));
        assert_eq!(disks[8].interface_type.as_deref(), Some("SD"));
        assert_eq!(disks[9].interface_type.as_deref(), Some("MMC"));
    }

    #[test]
    fn primary_msft_success_skips_win32_disk_drive_fallback() {
        let mut fallback_called = false;
        let disks = resolve_wmi_disks(
            || {
                Ok(vec![RawMsftPhysicalDisk {
                    friendly_name: Some("WD_BLACK SN850X".into()),
                    model: None,
                    bus_type: Some(17),
                    media_type: Some(4),
                    size_bytes: Some(1000 * GIB),
                }])
            },
            || {
                fallback_called = true;
                Ok(vec![])
            },
        )
        .expect("primary MSFT_PhysicalDisk result should succeed");

        assert!(
            !fallback_called,
            "fallback must not be called when MSFT_PhysicalDisk yields disks"
        );
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].model, "WD_BLACK SN850X");
        assert_eq!(disks[0].interface_type.as_deref(), Some("NVMe"));
        assert_eq!(disks[0].media_type.as_deref(), Some("SSD"));
    }

    #[test]
    fn falls_back_to_win32_disk_drive_when_msft_fails_or_returns_empty() {
        // Case 1: MSFT_PhysicalDisk namespace query fails -> fallback to Win32_DiskDrive.
        let from_err = resolve_wmi_disks(
            || Err("WBEM_E_INVALID_NAMESPACE".into()),
            || {
                Ok(vec![
                    RawWin32DiskDrive {
                        model: Some("  WDC WD20EZBX-00AYRA0  ".into()),
                        interface_type: Some("IDE".into()),
                        media_type: Some("Fixed hard disk media".into()),
                        size_bytes: Some(2000 * GIB),
                    },
                    RawWin32DiskDrive {
                        model: Some("To Be Filled By O.E.M.".into()),
                        interface_type: Some("USB".into()),
                        media_type: Some("External hard disk media".into()),
                        size_bytes: Some(256 * GIB),
                    },
                    RawWin32DiskDrive {
                        model: Some("Default string".into()),
                        interface_type: Some("N/A".into()),
                        media_type: Some("Unknown".into()),
                        size_bytes: Some(0),
                    },
                ])
            },
        )
        .expect("Win32_DiskDrive fallback should recover after MSFT error");

        assert_eq!(from_err.len(), 2);
        assert_eq!(
            from_err[0],
            PhysicalDiskInfo {
                model: "WDC WD20EZBX-00AYRA0".into(),
                interface_type: Some("IDE".into()),
                media_type: Some("Fixed hard disk media".into()),
                size_bytes: Some(2000 * GIB),
            }
        );
        assert_eq!(
            from_err[1],
            PhysicalDiskInfo {
                model: FALLBACK_DISK_NAME.into(),
                interface_type: Some("USB".into()),
                media_type: Some("External hard disk media".into()),
                size_bytes: Some(256 * GIB),
            }
        );

        // Case 2: MSFT_PhysicalDisk returns empty vec -> fallback to Win32_DiskDrive.
        let from_empty = resolve_wmi_disks(
            || Ok(Vec::new()),
            || {
                Ok(vec![RawWin32DiskDrive {
                    model: Some("QEMU HARDDISK".into()),
                    interface_type: Some("SCSI".into()),
                    media_type: Some("Fixed hard disk media".into()),
                    size_bytes: Some(100 * GIB),
                }])
            },
        )
        .expect("Win32_DiskDrive fallback should run when MSFT returns empty");
        assert_eq!(from_empty.len(), 1);
        assert_eq!(from_empty[0].model, "QEMU HARDDISK");
        assert_eq!(from_empty[0].interface_type.as_deref(), Some("SCSI"));

        // Case 3: MSFT_PhysicalDisk returns only placeholder garbage -> cleans to empty -> fallback.
        let from_placeholders = resolve_wmi_disks(
            || {
                Ok(vec![RawMsftPhysicalDisk {
                    friendly_name: Some("Unknown".into()),
                    model: Some("Default string".into()),
                    bus_type: Some(0),
                    media_type: Some(0),
                    size_bytes: Some(0),
                }])
            },
            || {
                Ok(vec![RawWin32DiskDrive {
                    model: Some("Fallback Disk".into()),
                    interface_type: Some("SATA".into()),
                    media_type: None,
                    size_bytes: Some(500 * GIB),
                }])
            },
        )
        .expect("Win32_DiskDrive fallback should run when MSFT rows all sanitize away");
        assert_eq!(from_placeholders.len(), 1);
        assert_eq!(from_placeholders[0].model, "Fallback Disk");

        // Case 4: Both namespaces fail -> descriptive Err containing both errors.
        let both_err = resolve_wmi_disks(
            || Err("storage ns unavailable".into()),
            || Err("cimv2 access denied".into()),
        )
        .expect_err("double failure must return Err");
        assert!(both_err.contains("storage ns unavailable"), "{both_err}");
        assert!(both_err.contains("cimv2 access denied"), "{both_err}");

        // Case 5: Both namespaces succeed with empty results -> Ok(empty).
        let both_empty = resolve_wmi_disks(|| Ok(Vec::new()), || Ok(Vec::new()))
            .expect("empty on both namespaces is Ok(empty)");
        assert!(both_empty.is_empty());
    }

    #[test]
    fn scanner_wmi_failure_timeout_and_single_flight_skip_preserve_remaining_six_categories() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;

        use contracts::{
            CpuInventory, GpuInventory, LogicalVolumeInfo, MemoryModuleInfo,
            MotherboardBiosInventory, NetworkAdapterInventory, OsInventory,
        };

        use crate::InventoryScanner;
        use crate::scanner::ScanTimeouts;
        use crate::sources::{SmbiosData, SourceAdapters, Win32CoreData};

        struct WmiFaultAdapters {
            wmi_behavior: Box<dyn Fn() -> Result<Vec<PhysicalDiskInfo>, String> + Send + Sync>,
            wmi_calls: AtomicUsize,
        }

        impl SourceAdapters for WmiFaultAdapters {
            fn collect_win32_core(&self) -> Result<Win32CoreData, String> {
                Ok(Win32CoreData {
                    cpu: CpuInventory {
                        name: Some("Test CPU".into()),
                        physical_cores: Some(8),
                        logical_processors: Some(16),
                        ..Default::default()
                    },
                    memory_total_bytes: Some(32 * GIB),
                    motherboard_bios: MotherboardBiosInventory {
                        board_product: Some("Test Board".into()),
                        bios_version: Some("1.0".into()),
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
                        link_speed_mbps: Some(2500),
                        is_connected: true,
                        ..Default::default()
                    }],
                    os: OsInventory {
                        product_name: Some("Windows 11 Pro".into()),
                        build_number: Some("22631".into()),
                        architecture: Some("x64".into()),
                        ..Default::default()
                    },
                })
            }

            fn collect_smbios(&self) -> Result<SmbiosData, String> {
                Ok(SmbiosData {
                    memory_modules: vec![MemoryModuleInfo {
                        slot: Some("DIMM_A1".into()),
                        capacity_bytes: Some(32 * GIB),
                        speed_mhz: Some(6000),
                        memory_type: Some("DDR5".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
            }

            fn collect_dxgi(&self) -> Result<Vec<GpuInventory>, String> {
                Ok(vec![GpuInventory {
                    name: "Test GPU".into(),
                    vendor: Some("NVIDIA".into()),
                    dedicated_vram_bytes: Some(16 * GIB),
                    driver_version: Some("560.94".into()),
                    is_discrete: true,
                }])
            }

            fn collect_wmi_disks(&self) -> Result<Vec<PhysicalDiskInfo>, String> {
                self.wmi_calls.fetch_add(1, Ordering::SeqCst);
                (self.wmi_behavior)()
            }

            fn collect_logical_volumes(&self) -> Result<Vec<LogicalVolumeInfo>, String> {
                Ok(Vec::new())
            }
        }

        // 1. Immediate WMI failure degrades only physical disks; all other 6 categories + volumes remain intact.
        let fail_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(WmiFaultAdapters {
                wmi_behavior: Box::new(|| Err("WMI service stopped".into())),
                wmi_calls: AtomicUsize::new(0),
            }),
            ScanTimeouts::default(),
        );
        let fail_inv = fail_scanner
            .scan()
            .expect("WMI failure must degrade gracefully");
        assert!(fail_inv.storage.disks.is_empty());
        assert_eq!(fail_inv.cpu.name.as_deref(), Some("Test CPU"));
        assert_eq!(fail_inv.memory.total_bytes, Some(32 * GIB));
        assert_eq!(fail_inv.gpus.len(), 1);
        assert_eq!(
            fail_inv.motherboard_bios.board_product.as_deref(),
            Some("Test Board")
        );
        assert_eq!(fail_inv.storage.volumes.len(), 1);
        assert_eq!(fail_inv.networks.len(), 1);
        assert_eq!(fail_inv.os.product_name.as_deref(), Some("Windows 11 Pro"));
        let fail_note = fail_inv
            .partial_degradation_note
            .as_deref()
            .expect("WMI failure must record degradation note");
        assert!(fail_note.contains("WMI"), "unexpected note: {fail_note}");

        // 2. Hung WMI exceeds WMI timeout -> degrades promptly, then next scan skips hung thread.
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(Some(release_rx));
        let hung_adapters = Arc::new(WmiFaultAdapters {
            wmi_behavior: Box::new(move || {
                if let Some(rx) = release_rx.lock().unwrap().take() {
                    let _ = rx.recv();
                }
                Ok(Vec::new())
            }),
            wmi_calls: AtomicUsize::new(0),
        });
        let timeout_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::clone(&hung_adapters) as Arc<dyn SourceAdapters>,
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(60),
                total_timeout: Duration::from_secs(2),
            },
        );

        let first = timeout_scanner
            .scan()
            .expect("hung WMI must degrade at WMI deadline");
        assert!(first.storage.disks.is_empty());
        assert_eq!(first.cpu.name.as_deref(), Some("Test CPU"));
        assert_eq!(first.gpus.len(), 1);
        assert_eq!(first.storage.volumes.len(), 1);
        assert!(
            first
                .partial_degradation_note
                .as_deref()
                .is_some_and(|n| n.contains("WMI") && n.contains("超时")),
            "unexpected timeout note: {:?}",
            first.partial_degradation_note
        );
        assert_eq!(hung_adapters.wmi_calls.load(Ordering::SeqCst), 1);

        let second = timeout_scanner
            .scan()
            .expect("subsequent scan must skip still-hung WMI");
        assert!(second.storage.disks.is_empty());
        assert_eq!(second.cpu.name.as_deref(), Some("Test CPU"));
        assert!(
            second
                .partial_degradation_note
                .as_deref()
                .is_some_and(|n| n.contains("WMI") && n.contains("跳过")),
            "unexpected skip note: {:?}",
            second.partial_degradation_note
        );
        assert_eq!(hung_adapters.wmi_calls.load(Ordering::SeqCst), 1);

        let _ = release_tx.send(());
    }

    #[cfg(windows)]
    #[test]
    fn live_unprivileged_windows_wmi_disks_smoke_test() {
        // Run on a dedicated fresh thread to verify MTA COM init + cleanup.
        let disks = std::thread::Builder::new()
            .name("test-wmi-disks".into())
            .spawn(collect_wmi_disks)
            .expect("spawn test thread")
            .join()
            .expect("test thread panicked")
            .expect("unprivileged live WMI physical disk collection should succeed");

        assert!(
            !disks.is_empty(),
            "expected at least one physical disk on live Windows host"
        );
        for disk in &disks {
            assert!(!disk.model.trim().is_empty(), "disk model empty: {disk:?}");
            assert!(
                disk.size_bytes.is_some_and(|b| b > 0),
                "expected positive disk size on live host: {disk:?}"
            );
            if let Some(iface) = disk.interface_type.as_deref() {
                assert!(
                    !iface.chars().all(|c| c.is_ascii_digit()),
                    "bus type must be mapped to human-readable label, not raw code: {disk:?}"
                );
            }
            if let Some(media) = disk.media_type.as_deref() {
                assert!(
                    !media.chars().all(|c| c.is_ascii_digit()),
                    "media type must be mapped to human-readable label, not raw code: {disk:?}"
                );
            }
        }
        assert!(
            disks
                .iter()
                .any(|d| d.interface_type.is_some() && d.media_type.is_some()),
            "expected at least one disk with mapped interface_type and media_type: {disks:?}"
        );

        // Also verify the Win32_DiskDrive fallback query path runs cleanly against live ROOT\CIMV2.
        let fallback_disks = std::thread::Builder::new()
            .name("test-wmi-fallback".into())
            .spawn(|| -> Result<Vec<PhysicalDiskInfo>, String> {
                let _guard = win_impl::ComMtaGuard::init()?;
                let rows = win_impl::query_win32_disk_drives_standalone()?;
                Ok(build_win32_disk_drives(rows))
            })
            .expect("spawn fallback test thread")
            .join()
            .expect("fallback test thread panicked")
            .expect("live Win32_DiskDrive fallback query should succeed");
        assert!(
            !fallback_disks.is_empty(),
            "expected at least one Win32_DiskDrive entry on live Windows host"
        );
        for disk in &fallback_disks {
            assert!(
                !disk.model.trim().is_empty(),
                "fallback disk empty: {disk:?}"
            );
            assert!(
                disk.size_bytes.is_some_and(|b| b > 0),
                "expected positive fallback disk size: {disk:?}"
            );
        }

        // Verify full 4-channel InventoryScanner::new().scan() succeeds with disks populated.
        let scanner = crate::InventoryScanner::new();
        let inv = scanner
            .scan()
            .expect("full unprivileged Windows scan should succeed");
        assert!(
            !inv.storage.disks.is_empty(),
            "full scan should populate physical disks: {:?}",
            inv.storage
        );
        assert!(
            inv.partial_degradation_note
                .as_deref()
                .is_none_or(|n| !n.contains("WMI")),
            "live WMI channel should not degrade: {:?}",
            inv.partial_degradation_note
        );
    }
}
