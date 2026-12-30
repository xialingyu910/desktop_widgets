use std::error::Error;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    CpuInventory, GpuInventory, HardwareInventory, LogicalVolumeInfo, MemoryInventory,
    MemoryModuleInfo, MotherboardBiosInventory, NetworkAdapterInventory, OsInventory,
    PhysicalDiskInfo, StorageInventory,
};
use inventory::{InventoryError, InventoryScanner};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn contains_mac_or_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        if i + 36 <= bytes.len() {
            let s = &bytes[i..i + 36];
            let is_uuid = s.iter().enumerate().all(|(pos, &b)| {
                if matches!(pos, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            });
            if is_uuid {
                return true;
            }
        }
        if i + 17 <= bytes.len() {
            let sep = bytes[i + 2];
            if (sep == b':' || sep == b'-')
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
                && (i + 17 == bytes.len() || !bytes[i + 17].is_ascii_alphanumeric())
            {
                let is_mac = (0..6).all(|g| {
                    let base = i + g * 3;
                    bytes[base].is_ascii_hexdigit()
                        && bytes[base + 1].is_ascii_hexdigit()
                        && (g == 5 || bytes[base + 2] == sep)
                });
                if is_mac {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(windows)]
fn is_raw_oem_placeholder(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let without_dot = lower.trim_end_matches('.');
    matches!(
        without_dot,
        "to be filled by o.e.m"
            | "to be filled by oem"
            | "default string"
            | "system product name"
            | "system manufacturer"
            | "system version"
            | "base board product name"
            | "not specified"
            | "unknown"
            | "n/a"
            | "none"
    )
}

#[cfg(windows)]
fn assert_clean_inventory_strings(inv: &HardwareInventory) {
    let mut fields: Vec<(&str, &str)> = Vec::new();
    if let Some(v) = inv.cpu.name.as_deref() {
        fields.push(("cpu.name", v));
    }
    if let Some(v) = inv.cpu.manufacturer.as_deref() {
        fields.push(("cpu.manufacturer", v));
    }
    if let Some(v) = inv.cpu.architecture.as_deref() {
        fields.push(("cpu.architecture", v));
    }
    for m in &inv.memory.modules {
        if let Some(v) = m.slot.as_deref() {
            fields.push(("memory.module.slot", v));
        }
        if let Some(v) = m.manufacturer.as_deref() {
            fields.push(("memory.module.manufacturer", v));
        }
        if let Some(v) = m.part_number.as_deref() {
            fields.push(("memory.module.part_number", v));
        }
        if let Some(v) = m.memory_type.as_deref() {
            fields.push(("memory.module.memory_type", v));
        }
    }
    for g in &inv.gpus {
        fields.push(("gpu.name", &g.name));
        if let Some(v) = g.vendor.as_deref() {
            fields.push(("gpu.vendor", v));
        }
        if let Some(v) = g.driver_version.as_deref() {
            fields.push(("gpu.driver_version", v));
        }
    }
    if let Some(v) = inv.motherboard_bios.board_manufacturer.as_deref() {
        fields.push(("mb.board_manufacturer", v));
    }
    if let Some(v) = inv.motherboard_bios.board_product.as_deref() {
        fields.push(("mb.board_product", v));
    }
    if let Some(v) = inv.motherboard_bios.board_version.as_deref() {
        fields.push(("mb.board_version", v));
    }
    if let Some(v) = inv.motherboard_bios.bios_vendor.as_deref() {
        fields.push(("mb.bios_vendor", v));
    }
    if let Some(v) = inv.motherboard_bios.bios_version.as_deref() {
        fields.push(("mb.bios_version", v));
    }
    if let Some(v) = inv.motherboard_bios.bios_release_date.as_deref() {
        fields.push(("mb.bios_release_date", v));
    }
    for d in &inv.storage.disks {
        fields.push(("storage.disk.model", &d.model));
        if let Some(v) = d.interface_type.as_deref() {
            fields.push(("storage.disk.interface_type", v));
        }
        if let Some(v) = d.media_type.as_deref() {
            fields.push(("storage.disk.media_type", v));
        }
    }
    for v in &inv.storage.volumes {
        fields.push(("storage.volume.mount_point", &v.mount_point));
        if let Some(lbl) = v.label.as_deref() {
            fields.push(("storage.volume.label", lbl));
        }
        if let Some(fs) = v.file_system.as_deref() {
            fields.push(("storage.volume.file_system", fs));
        }
    }
    for n in &inv.networks {
        fields.push(("network.name", &n.name));
        if let Some(v) = n.description.as_deref() {
            fields.push(("network.description", v));
        }
    }
    if let Some(v) = inv.os.product_name.as_deref() {
        fields.push(("os.product_name", v));
    }
    if let Some(v) = inv.os.display_version.as_deref() {
        fields.push(("os.display_version", v));
    }
    if let Some(v) = inv.os.build_number.as_deref() {
        fields.push(("os.build_number", v));
    }
    if let Some(v) = inv.os.architecture.as_deref() {
        fields.push(("os.architecture", v));
    }

    for (field_name, value) in fields {
        assert!(
            !is_raw_oem_placeholder(value),
            "field {field_name} leaked raw OEM placeholder or blank value: {value:?}"
        );
        assert!(
            !contains_mac_or_uuid(value),
            "field {field_name} leaked MAC or UUID: {value:?}"
        );
    }
}

#[test]
fn c02_inventory_error_variants_equality_display_and_error_trait() {
    let timeout = InventoryError::Timeout;
    let busy = InventoryError::SingleFlightBusy;
    let failed_a = InventoryError::SourceFailed("smbios failed".into());
    let failed_a_dup = InventoryError::SourceFailed("smbios failed".into());
    let failed_b = InventoryError::SourceFailed("wmi failed".into());

    assert_eq!(timeout, InventoryError::Timeout);
    assert_eq!(busy, InventoryError::SingleFlightBusy);
    assert_eq!(failed_a, failed_a_dup);

    assert_ne!(timeout, busy);
    assert_ne!(timeout, failed_a);
    assert_ne!(busy, failed_a);
    assert_ne!(failed_a, failed_b);

    let msg_timeout = timeout.to_string();
    let msg_busy = busy.to_string();
    let msg_failed = failed_a.to_string();

    assert!(!msg_timeout.is_empty());
    assert!(!msg_busy.is_empty());
    assert!(msg_failed.contains("smbios failed"));
    assert_ne!(msg_timeout, msg_busy);
    assert_ne!(msg_timeout, msg_failed);
    assert_ne!(msg_busy, msg_failed);

    assert!(!format!("{timeout:?}").is_empty());
    assert!(!format!("{busy:?}").is_empty());
    assert!(!format!("{failed_a:?}").is_empty());

    assert!(timeout.source().is_none());
    assert!(busy.source().is_none());
    assert!(failed_a.source().is_none());
}

#[test]
fn c02_scanner_public_signatures_and_background_thread_execution() {
    // Compile-time check of exact C-02@v1 public entrypoint signatures.
    let _new_fn: fn() -> InventoryScanner = InventoryScanner::new;
    let _default_fn: fn() -> InventoryScanner = InventoryScanner::default;
    let _scan_fn: fn(&InventoryScanner) -> Result<HardwareInventory, InventoryError> =
        InventoryScanner::scan;
    let _refresh_fn: fn(&InventoryScanner, &HardwareInventory) -> HardwareInventory =
        InventoryScanner::refresh_volumes;
    let _format_fn: fn(&HardwareInventory) -> String = InventoryScanner::format_sanitized_summary;

    #[cfg(windows)]
    {
        // Synchronous & HWND-free: must run cleanly on a plain background worker thread.
        let handle = thread::spawn(|| {
            let scanner = InventoryScanner::new();

            let t0 = Instant::now();
            let first = scanner
                .scan()
                .expect("first worker-thread scan should succeed");
            let d0 = t0.elapsed();
            assert!(
                d0 < Duration::from_secs(6),
                "scan #1 exceeded 5s hard timeout envelope: {d0:?}"
            );

            let t1 = Instant::now();
            let second = scanner
                .scan()
                .expect("second sequential scan on same scanner should succeed");
            let d1 = t1.elapsed();
            assert!(
                d1 < Duration::from_secs(6),
                "scan #2 exceeded 5s hard timeout envelope: {d1:?}"
            );

            assert_eq!(first.cpu.name, second.cpu.name);
            assert_eq!(first.cpu.physical_cores, second.cpu.physical_cores);
            assert_eq!(first.os.build_number, second.os.build_number);
        });
        handle
            .join()
            .expect("background worker thread must not panic");
    }
}

#[cfg(windows)]
#[test]
fn c02_live_scan_validates_all_seven_categories_sanitization_and_summary() {
    let scanner = InventoryScanner::default();
    let started = Instant::now();
    let inv = scanner
        .scan()
        .expect("live Windows scan should return HardwareInventory");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(6),
        "live scan exceeded 5s total budget envelope: {elapsed:?}"
    );

    // Every populated string across all 7 categories must be free of OEM placeholders, MACs, and UUIDs.
    assert_clean_inventory_strings(&inv);

    // Memory DIMM invariants (when SMBIOS exposes modules)
    assert!(inv.memory.total_bytes.is_some_and(|b| b > 0));
    for module in &inv.memory.modules {
        assert!(
            module.capacity_bytes.is_none_or(|b| b > 0),
            "empty 0-byte DIMM slot must be filtered: {module:?}"
        );
        assert!(
            module.speed_mhz.is_none_or(|s| s > 0),
            "zero-speed DIMM must be normalized to None: {module:?}"
        );
    }

    // GPU invariants: discrete GPUs precede integrated GPUs; non-empty names; positive VRAM if present.
    let mut seen_integrated = false;
    for gpu in &inv.gpus {
        assert!(!gpu.name.is_empty());
        assert!(
            gpu.dedicated_vram_bytes.is_none_or(|b| b > 0),
            "zero VRAM should be normalized to None: {gpu:?}"
        );
        if !gpu.is_discrete {
            seen_integrated = true;
        } else {
            assert!(
                !seen_integrated,
                "discrete GPUs must be ordered before integrated GPUs: {:?}",
                inv.gpus
            );
        }
    }

    // Storage invariants
    for disk in &inv.storage.disks {
        assert!(!disk.model.is_empty());
        assert!(disk.size_bytes.is_none_or(|b| b > 0));
    }
    assert!(!inv.storage.volumes.is_empty());
    for vol in &inv.storage.volumes {
        assert!(!vol.mount_point.is_empty());
        assert!(vol.total_bytes > 0);
        assert!(vol.free_bytes <= vol.total_bytes);
        assert_eq!(vol.used_bytes(), vol.total_bytes - vol.free_bytes);
    }

    // Network invariants
    for nic in &inv.networks {
        assert!(nic.is_connected);
        assert!(nic.link_speed_mbps.is_none_or(|s| s > 0));
    }

    // Summary determinism, no N/A (case-insensitive), no MAC/UUID
    let summary_a = InventoryScanner::format_sanitized_summary(&inv);
    let summary_b = InventoryScanner::format_sanitized_summary(&inv);
    assert_eq!(summary_a, summary_b);
    assert!(!summary_a.trim().is_empty());
    assert!(
        !contains_case_insensitive(&summary_a, "n/a"),
        "summary must not contain N/A:\n{summary_a}"
    );
    assert!(
        !contains_mac_or_uuid(&summary_a),
        "summary must not leak MAC or UUID:\n{summary_a}"
    );
}

#[cfg(windows)]
#[test]
fn c02_concurrent_scans_never_panic_enforce_single_flight_and_recover() {
    const WORKERS: usize = 4;
    let scanner = Arc::new(InventoryScanner::new());
    let barrier = Arc::new(Barrier::new(WORKERS));

    let handles: Vec<_> = (0..WORKERS)
        .map(|_| {
            let scanner = Arc::clone(&scanner);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                scanner.scan()
            })
        })
        .collect();

    let mut ok_count = 0usize;
    for handle in handles {
        match handle.join().expect("worker thread must not panic") {
            Ok(inv) => {
                assert_clean_inventory_strings(&inv);
                ok_count += 1;
            }
            Err(InventoryError::SingleFlightBusy) => {}
            Err(other) => {
                panic!("concurrent live scan returned unexpected error: {other:?}");
            }
        }
    }

    assert!(
        ok_count >= 1,
        "at least one concurrent scan must complete with Ok"
    );

    // After all concurrent callers finish, the single-flight guard must be released.
    let followup = scanner
        .scan()
        .expect("sequential scan after concurrent burst must succeed");
    assert!(followup.os.build_number.is_some());
}

#[cfg(windows)]
#[test]
fn c02_refresh_volumes_is_fast_immutable_and_works_on_default_inventory() {
    let scanner = InventoryScanner::new();

    // Case 1: Empty/default inventory
    let empty = HardwareInventory::default();
    let empty_before = empty.clone();
    let started = Instant::now();
    let refreshed_empty = scanner.refresh_volumes(&empty);
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "lightweight refresh_volumes took unexpectedly long: {elapsed:?}"
    );
    assert_eq!(empty, empty_before, "refresh_volumes must not mutate input");
    assert!(!refreshed_empty.storage.volumes.is_empty());
    assert_eq!(refreshed_empty.cpu, empty.cpu);
    assert_eq!(refreshed_empty.memory, empty.memory);
    assert_eq!(refreshed_empty.gpus, empty.gpus);
    assert_eq!(refreshed_empty.motherboard_bios, empty.motherboard_bios);
    assert_eq!(refreshed_empty.storage.disks, empty.storage.disks);
    assert_eq!(refreshed_empty.networks, empty.networks);
    assert_eq!(refreshed_empty.os, empty.os);
    assert_eq!(
        refreshed_empty.partial_degradation_note,
        empty.partial_degradation_note
    );

    for pair in refreshed_empty.storage.volumes.windows(2) {
        assert!(
            pair[0].mount_point.to_ascii_uppercase() <= pair[1].mount_point.to_ascii_uppercase(),
            "refreshed volumes must be sorted ascending: {:?}",
            refreshed_empty.storage.volumes
        );
    }
}

#[test]
fn c05_boundary_extreme_numeric_values_zero_max_and_free_exceeds_total() {
    let extreme = HardwareInventory {
        cpu: CpuInventory {
            name: Some("Extreme CPU".into()),
            manufacturer: Some("ExtremeVendor".into()),
            physical_cores: Some(u32::MAX),
            logical_processors: Some(u32::MAX),
            base_clock_mhz: Some(u32::MAX),
            architecture: Some("x64".into()),
        },
        memory: MemoryInventory {
            total_bytes: Some(u64::MAX),
            modules: vec![
                MemoryModuleInfo {
                    slot: Some("DIMM_ZERO".into()),
                    capacity_bytes: Some(0), // empty slot must be filtered out
                    speed_mhz: Some(0),
                    ..Default::default()
                },
                MemoryModuleInfo {
                    slot: Some("DIMM_MAX".into()),
                    manufacturer: Some("MaxMem".into()),
                    capacity_bytes: Some(u64::MAX),
                    speed_mhz: Some(u32::MAX),
                    memory_type: Some("DDR5".into()),
                    part_number: Some("MAX-1".into()),
                },
            ],
        },
        gpus: vec![
            GpuInventory {
                name: "Zero VRAM GPU".into(),
                vendor: Some("VendorA".into()),
                dedicated_vram_bytes: Some(0),
                driver_version: Some("1.0".into()),
                is_discrete: false,
            },
            GpuInventory {
                name: "Max VRAM GPU".into(),
                vendor: Some("VendorB".into()),
                dedicated_vram_bytes: Some(u64::MAX),
                driver_version: Some("999.99".into()),
                is_discrete: true,
            },
        ],
        motherboard_bios: MotherboardBiosInventory::default(),
        storage: StorageInventory {
            disks: vec![
                PhysicalDiskInfo {
                    model: "Zero Size Disk".into(),
                    interface_type: Some("SATA".into()),
                    media_type: Some("SSD".into()),
                    size_bytes: Some(0),
                },
                PhysicalDiskInfo {
                    model: "Max Size Disk".into(),
                    interface_type: Some("NVMe".into()),
                    media_type: Some("SSD".into()),
                    size_bytes: Some(u64::MAX),
                },
            ],
            volumes: vec![
                LogicalVolumeInfo {
                    mount_point: "Z:\\".into(),
                    label: Some("Empty".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: 0,
                    free_bytes: 0,
                },
                LogicalVolumeInfo {
                    mount_point: "Y:\\".into(),
                    label: Some("OverFree".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: 10 * GIB,
                    free_bytes: 20 * GIB, // free > total must clamp to total -> used = 0 GB
                },
                LogicalVolumeInfo {
                    mount_point: "X:\\".into(),
                    label: Some("MaxFull".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: u64::MAX,
                    free_bytes: 0,
                },
                LogicalVolumeInfo {
                    mount_point: "W:\\".into(),
                    label: Some("MaxFree".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: u64::MAX,
                    free_bytes: u64::MAX,
                },
            ],
        },
        networks: vec![
            NetworkAdapterInventory {
                name: "Zero Speed NIC".into(),
                description: Some("ZeroDesc".into()),
                link_speed_mbps: Some(0),
                is_connected: true,
            },
            NetworkAdapterInventory {
                name: "Max Speed NIC".into(),
                description: Some("MaxDesc".into()),
                link_speed_mbps: Some(u64::MAX),
                is_connected: true,
            },
        ],
        os: OsInventory::default(),
        partial_degradation_note: None,
    };

    let summary = InventoryScanner::format_sanitized_summary(&extreme);

    assert!(!contains_case_insensitive(&summary, "n/a"));
    assert!(!summary.contains("NaN"));
    assert!(!contains_case_insensitive(&summary, "inf"));

    // Zero-byte DIMM slot and zero-byte volume must be omitted.
    assert!(!summary.contains("DIMM_ZERO"), "summary:\n{summary}");
    assert!(!summary.contains("Z:\\"), "summary:\n{summary}");

    // free_bytes > total_bytes must clamp free to total and compute 0 GB used.
    assert!(
        summary.contains("Y:\\ (OverFree / NTFS): 已用 0 GB / 共 10 GB (可用 10 GB)"),
        "summary:\n{summary}"
    );

    // Zero-valued optional numeric fields must be omitted cleanly rather than printing 0.
    assert!(!summary.contains("显存 0 GB"), "summary:\n{summary}");
    assert!(!summary.contains("0 Mbps"), "summary:\n{summary}");

    // Max-valued fields must render without overflow.
    assert!(summary.contains("DIMM_MAX"), "summary:\n{summary}");
    assert!(summary.contains("Max Size Disk"), "summary:\n{summary}");
    assert!(summary.contains("W:\\ (MaxFree / NTFS): 已用 0 GB"));
    assert!(summary.contains("X:\\ (MaxFull / NTFS):"));
    assert!(summary.contains(&format!("{} Mbps", u64::MAX)));

    // Also test a zero-only optional numeric inventory to verify 0 values are treated as absent.
    let zero_optionals = HardwareInventory {
        cpu: CpuInventory {
            physical_cores: Some(0),
            logical_processors: Some(0),
            base_clock_mhz: Some(0),
            ..Default::default()
        },
        memory: MemoryInventory {
            total_bytes: Some(0),
            modules: Vec::new(),
        },
        ..Default::default()
    };
    let zero_summary = InventoryScanner::format_sanitized_summary(&zero_optionals);
    assert!(
        zero_summary.contains("[CPU]\n未知"),
        "zero-only CPU fields should degrade to 未知:\n{zero_summary}"
    );
    assert!(
        zero_summary.contains("[内存]\n未知"),
        "zero-only memory total should degrade to 未知:\n{zero_summary}"
    );
}

#[test]
fn c05_single_category_and_partial_field_combinations_render_cleanly_without_na() {
    // 1. CPU with only logical_processors
    let cpu_threads_only = HardwareInventory {
        cpu: CpuInventory {
            logical_processors: Some(12),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&cpu_threads_only);
    assert!(!contains_case_insensitive(&s, "n/a"));
    assert!(s.contains("[CPU]\n规格: 12 线程"), "{s}");

    // 2. CPU with only name (no specs line)
    let cpu_name_only = HardwareInventory {
        cpu: CpuInventory {
            name: Some("Custom RISC CPU".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&cpu_name_only);
    assert!(s.contains("[CPU]\n型号: Custom RISC CPU\n\n[内存]"), "{s}");

    // 3. Memory with modules only (no total_bytes), including slot-only and detail-only modules
    let mem_modules_only = HardwareInventory {
        memory: MemoryInventory {
            total_bytes: None,
            modules: vec![
                MemoryModuleInfo {
                    slot: Some("DIMM_1".into()),
                    ..Default::default()
                },
                MemoryModuleInfo {
                    manufacturer: Some("Crucial".into()),
                    part_number: Some("CT16G48C40U5".into()),
                    ..Default::default()
                },
            ],
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&mem_modules_only);
    assert!(!contains_case_insensitive(&s, "n/a"));
    assert!(!s.contains("总容量:"), "{s}");
    assert!(s.contains("- DIMM_1"), "{s}");
    assert!(s.contains("- Crucial / CT16G48C40U5"), "{s}");

    // 4. Integrated GPU with minimal fields
    let gpu_minimal = HardwareInventory {
        gpus: vec![GpuInventory {
            name: "Intel Iris Xe".into(),
            is_discrete: false,
            ..Default::default()
        }],
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&gpu_minimal);
    assert!(s.contains("- Intel Iris Xe (核显)"), "{s}");

    // 5. Motherboard version-only without BIOS, and BIOS date-only without Motherboard
    let board_version_only = HardwareInventory {
        motherboard_bios: MotherboardBiosInventory {
            board_version: Some("Rev 2.1".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&board_version_only);
    assert!(s.contains("主板: 版本 Rev 2.1"), "{s}");
    assert!(!s.contains("BIOS:"), "{s}");

    let bios_date_only = HardwareInventory {
        motherboard_bios: MotherboardBiosInventory {
            bios_release_date: Some("2025/01/15".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&bios_date_only);
    assert!(s.contains("BIOS: 2025/01/15"), "{s}");
    assert!(!s.contains("主板:"), "{s}");

    // 6. Storage disks-only vs volumes-only (volume without label/file_system)
    let disks_only = HardwareInventory {
        storage: StorageInventory {
            disks: vec![PhysicalDiskInfo {
                model: "Minimal Disk".into(),
                ..Default::default()
            }],
            volumes: Vec::new(),
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&disks_only);
    assert!(s.contains("物理磁盘:\n- Minimal Disk\n"), "{s}");
    assert!(!s.contains("逻辑卷:"), "{s}");

    let volumes_only = HardwareInventory {
        storage: StorageInventory {
            disks: Vec::new(),
            volumes: vec![LogicalVolumeInfo {
                mount_point: "E:\\".into(),
                label: None,
                file_system: None,
                total_bytes: 512 * MIB,
                free_bytes: 256 * MIB,
            }],
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&volumes_only);
    assert!(!s.contains("物理磁盘:"), "{s}");
    assert!(
        s.contains("逻辑卷:\n- E:\\: 已用 0.3 GB / 共 0.5 GB (可用 0.3 GB)"),
        "{s}"
    );

    // 7. Disconnected NIC with no description or link speed
    let nic_disconnected = HardwareInventory {
        networks: vec![NetworkAdapterInventory {
            name: "备用网口".into(),
            description: None,
            link_speed_mbps: None,
            is_connected: false,
        }],
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&nic_disconnected);
    assert!(s.contains("- 备用网口 (未连接)"), "{s}");

    // 8. OS partial combinations
    let os_meta_only = HardwareInventory {
        os: OsInventory {
            build_number: Some("26100.1".into()),
            architecture: Some("ARM64".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&os_meta_only);
    assert!(s.contains("[操作系统]\n内部版本 26100.1 / ARM64"), "{s}");

    let os_title_only = HardwareInventory {
        os: OsInventory {
            product_name: Some("Windows 11 Home".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let s = InventoryScanner::format_sanitized_summary(&os_title_only);
    assert!(s.contains("[操作系统]\nWindows 11 Home"), "{s}");
    assert!(!s.contains("Windows 11 Home ("), "{s}");
}

#[test]
fn c02_comprehensive_oem_placeholder_and_pii_redaction_across_all_categories() {
    let dirty = HardwareInventory {
        cpu: CpuInventory {
            name: Some("Ryzen 7 {A1B2C3D4-E5F6-7890-ABCD-EF1234567890} Pro".into()),
            manufacturer: Some("System Manufacturer".into()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            base_clock_mhz: Some(3800),
            architecture: Some("Not Specified".into()),
        },
        memory: MemoryInventory {
            total_bytes: Some(32 * GIB),
            modules: vec![MemoryModuleInfo {
                slot: Some("DIMM_A1".into()),
                manufacturer: Some("00000000".into()),
                part_number: Some("Part 11-22-33-44-55-66 Kit".into()),
                capacity_bytes: Some(32 * GIB),
                speed_mhz: Some(5600),
                memory_type: Some("FFFFFFFF".into()),
            }],
        },
        gpus: vec![GpuInventory {
            name: "显卡AA:BB:CC:DD:EE:FF核心".into(),
            vendor: Some("To Be Filled By O.E.M.".into()),
            dedicated_vram_bytes: Some(12 * GIB),
            driver_version: Some("n/a".into()),
            is_discrete: true,
        }],
        motherboard_bios: MotherboardBiosInventory {
            board_manufacturer: Some("  \t\r\n  ".into()),
            board_product: Some("主板{550e8400-e29b-41d4-a716-446655440000}旗舰版".into()),
            board_version: Some("System Version".into()),
            bios_vendor: Some("Base Board Product Name".into()),
            bios_version: Some("123e4567-e89b-12d3-a456-426614174000".into()),
            bios_release_date: Some("None".into()),
        },
        storage: StorageInventory {
            disks: vec![PhysicalDiskInfo {
                model: "NVMe Disk [00:1A:2B:3C:4D:5E]".into(),
                interface_type: Some("Default string".into()),
                media_type: Some("Unknown".into()),
                size_bytes: Some(1024 * GIB),
            }],
            volumes: vec![LogicalVolumeInfo {
                mount_point: "C:\\".into(),
                label: Some("系统盘 123e4567-e89b-12d3-a456-426614174000".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 512 * GIB,
                free_bytes: 256 * GIB,
            }],
        },
        networks: vec![NetworkAdapterInventory {
            name: "以太网00:1A:2B:3C:4D:5E适配器".into(),
            description: Some("Intel (AA-BB-CC-DD-EE-FF) I226-V".into()),
            link_speed_mbps: Some(2500),
            is_connected: true,
        }],
        os: OsInventory {
            product_name: Some("Windows 11 Pro 123e4567-e89b-12d3-a456-426614174000".into()),
            display_version: Some("System Product Name".into()),
            build_number: Some("26100".into()),
            architecture: Some("x64".into()),
        },
        partial_degradation_note: Some(
            "部分降级 (550e8400-e29b-41d4-a716-446655440000) 已忽略".into(),
        ),
    };

    let summary = InventoryScanner::format_sanitized_summary(&dirty);

    // No N/A (case-insensitive) and no MAC or UUID anywhere.
    assert!(
        !contains_case_insensitive(&summary, "n/a"),
        "summary leaked N/A:\n{summary}"
    );
    assert!(
        !contains_mac_or_uuid(&summary),
        "summary leaked MAC or UUID:\n{summary}"
    );

    // None of the injected OEM placeholders may survive.
    for placeholder in [
        "To Be Filled By O.E.M.",
        "Default string",
        "System Product Name",
        "System Manufacturer",
        "System Version",
        "Base Board Product Name",
        "Not Specified",
        "Unknown",
        "None",
        "00000000",
        "FFFFFFFF",
    ] {
        assert!(
            !summary.contains(placeholder),
            "summary leaked OEM placeholder {placeholder:?}:\n{summary}"
        );
    }

    // Valid surrounding ASCII & CJK text must remain intact after scrubbing.
    assert!(summary.contains("Ryzen 7 Pro"), "{summary}");
    assert!(summary.contains("Part Kit"), "{summary}");
    assert!(summary.contains("显卡 核心"), "{summary}");
    assert!(summary.contains("主板 旗舰版"), "{summary}");
    assert!(summary.contains("NVMe Disk"), "{summary}");
    assert!(summary.contains("系统盘"), "{summary}");
    assert!(summary.contains("以太网 适配器"), "{summary}");
    assert!(summary.contains("Intel I226-V"), "{summary}");
    assert!(summary.contains("Windows 11 Pro"), "{summary}");
    assert!(summary.contains("说明: 部分降级 已忽略"), "{summary}");

    // Placeholder-only degradation note must be omitted completely.
    let blank_note_inv = HardwareInventory {
        partial_degradation_note: Some("   N/A   ".into()),
        ..Default::default()
    };
    let blank_note_summary = InventoryScanner::format_sanitized_summary(&blank_note_inv);
    assert!(
        !blank_note_summary.contains("说明:"),
        "placeholder degradation note should be omitted:\n{blank_note_summary}"
    );
}

#[test]
fn c05_ghost_placeholder_devices_are_dropped_while_spec_bearing_fallbacks_stay() {
    let inv = HardwareInventory {
        gpus: vec![GpuInventory {
            name: "To Be Filled By O.E.M.".into(),
            vendor: Some("Default string".into()),
            dedicated_vram_bytes: Some(0),
            driver_version: Some("Unknown".into()),
            is_discrete: false,
        }],
        storage: StorageInventory {
            disks: vec![
                PhysicalDiskInfo {
                    model: "Default string".into(),
                    interface_type: Some("N/A".into()),
                    media_type: Some("Unknown".into()),
                    size_bytes: Some(0),
                },
                PhysicalDiskInfo {
                    model: "To Be Filled By O.E.M.".into(),
                    interface_type: Some("NVMe".into()),
                    media_type: Some("SSD".into()),
                    size_bytes: Some(512 * GIB),
                },
            ],
            volumes: Vec::new(),
        },
        networks: vec![
            NetworkAdapterInventory {
                name: "00:11:22:33:44:55".into(),
                description: Some("N/A".into()),
                link_speed_mbps: Some(0),
                is_connected: true,
            },
            NetworkAdapterInventory {
                name: "AA-BB-CC-DD-EE-FF".into(),
                description: Some("Realtek PCIe 2.5GbE".into()),
                link_speed_mbps: Some(2500),
                is_connected: true,
            },
        ],
        ..Default::default()
    };

    let summary = InventoryScanner::format_sanitized_summary(&inv);

    assert!(!contains_case_insensitive(&summary, "n/a"));
    assert!(!contains_mac_or_uuid(&summary));

    // Only ghost GPU existed -> GPU section renders as 未知.
    assert!(summary.contains("[显卡]\n未知"), "{summary}");

    // Ghost disk dropped, spec-bearing disk retained with fallback name.
    assert!(
        summary.contains("未知磁盘 (NVMe / SSD / 512 GB)"),
        "{summary}"
    );

    // Ghost MAC-only NIC dropped, spec-bearing NIC retained with fallback name.
    assert!(
        summary.contains("未知网卡 (Realtek PCIe 2.5GbE / 2500 Mbps / 已连接)"),
        "{summary}"
    );
}
