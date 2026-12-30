use contracts::{
    CpuInventory, GpuInventory, HardwareInventory, LogicalVolumeInfo, MemoryInventory,
    MemoryModuleInfo, MotherboardBiosInventory, NetworkAdapterInventory, OsInventory,
    PhysicalDiskInfo, StorageInventory,
};
use inventory::{InventoryError, InventoryScanner};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

#[test]
fn public_contract_types_and_traits_match_c02_v1() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<InventoryScanner>();

    let scanner = InventoryScanner::default();
    let empty = HardwareInventory::default();
    // scan() must never panic: it succeeds once any native channel produces data,
    // or returns SourceFailed cleanly when no channel is available in the environment.
    match scanner.scan() {
        Ok(inv) => {
            let summary = InventoryScanner::format_sanitized_summary(&inv);
            assert!(!summary.is_empty());
            assert!(!summary.contains("N/A"));
        }
        Err(InventoryError::SourceFailed(_)) => {}
        Err(other) => panic!("unexpected scan error on contract smoke check: {other:?}"),
    }

    // refresh_volumes() must preserve current volumes unchanged when volume enumeration fails.
    let existing = HardwareInventory {
        storage: StorageInventory {
            volumes: vec![LogicalVolumeInfo {
                mount_point: "C:\\".into(),
                label: Some("System".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 512 * GIB,
                free_bytes: 200 * GIB,
            }],
            ..Default::default()
        },
        ..empty
    };
    assert_eq!(scanner.refresh_volumes(&existing), existing);

    // InventoryError Display and Error impls
    let err_timeout: Box<dyn std::error::Error> = Box::new(InventoryError::Timeout);
    let err_busy: Box<dyn std::error::Error> = Box::new(InventoryError::SingleFlightBusy);
    let err_failed: Box<dyn std::error::Error> =
        Box::new(InventoryError::SourceFailed("boom".into()));
    assert!(!err_timeout.to_string().is_empty());
    assert!(!err_busy.to_string().is_empty());
    assert!(err_failed.to_string().contains("boom"));
}

#[test]
fn summary_renders_all_seven_categories_with_1024_units_and_deterministic_order() {
    let inv = HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 9 7950X".into()),
            manufacturer: Some("AMD".into()),
            physical_cores: Some(16),
            logical_processors: Some(32),
            base_clock_mhz: Some(4500),
            architecture: Some("x64".into()),
        },
        memory: MemoryInventory {
            total_bytes: Some(64 * GIB),
            modules: vec![
                MemoryModuleInfo {
                    slot: Some("DIMM_A2".into()),
                    manufacturer: Some("G.Skill".into()),
                    part_number: Some("F5-6000J3038F16G".into()),
                    capacity_bytes: Some(32 * GIB),
                    speed_mhz: Some(6000),
                    memory_type: Some("DDR5".into()),
                },
                MemoryModuleInfo {
                    slot: Some("DIMM_B2".into()),
                    manufacturer: Some("G.Skill".into()),
                    part_number: Some("F5-6000J3038F16G".into()),
                    capacity_bytes: Some(32 * GIB),
                    speed_mhz: Some(6000),
                    memory_type: Some("DDR5".into()),
                },
            ],
        },
        // Intentionally unsorted to verify deterministic sorting in summary output.
        gpus: vec![
            GpuInventory {
                name: "AMD Radeon Graphics".into(),
                vendor: Some("AMD".into()),
                dedicated_vram_bytes: Some(512 * MIB),
                driver_version: Some("31.0.24002".into()),
                is_discrete: false,
            },
            GpuInventory {
                name: "NVIDIA GeForce RTX 4090".into(),
                vendor: Some("NVIDIA".into()),
                dedicated_vram_bytes: Some(24 * GIB),
                driver_version: Some("560.94".into()),
                is_discrete: true,
            },
        ],
        motherboard_bios: MotherboardBiosInventory {
            board_manufacturer: Some("ASUSTeK COMPUTER INC.".into()),
            board_product: Some("ROG STRIX X670E-E".into()),
            board_version: Some("Rev 1.xx".into()),
            bios_vendor: Some("American Megatrends Inc.".into()),
            bios_version: Some("2007".into()),
            bios_release_date: Some("2024/04/12".into()),
        },
        storage: StorageInventory {
            disks: vec![PhysicalDiskInfo {
                model: "Samsung SSD 990 PRO".into(),
                interface_type: Some("NVMe".into()),
                media_type: Some("SSD".into()),
                size_bytes: Some(2 * TIB),
            }],
            volumes: vec![
                LogicalVolumeInfo {
                    mount_point: "D:\\".into(),
                    label: Some("Data".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: 1536 * GIB, // 1.5 TB
                    free_bytes: 512 * GIB,   // used = 1 TB
                },
                LogicalVolumeInfo {
                    mount_point: "C:\\".into(),
                    label: Some("System".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: 500_107_862_016, // ~465.8 GB (1024-based)
                    free_bytes: 250_053_931_008,  // ~232.9 GB
                },
            ],
        },
        networks: vec![
            NetworkAdapterInventory {
                name: "Wi-Fi".into(),
                description: Some("Intel Wi-Fi 6E AX211".into()),
                link_speed_mbps: Some(1200),
                is_connected: true,
            },
            NetworkAdapterInventory {
                name: "以太网".into(),
                description: Some("Intel I225-V".into()),
                link_speed_mbps: Some(2500),
                is_connected: true,
            },
        ],
        os: OsInventory {
            product_name: Some("Windows 11 Pro".into()),
            display_version: Some("23H2".into()),
            build_number: Some("22631.3880".into()),
            architecture: Some("x64".into()),
        },
        partial_degradation_note: None,
    };

    let summary = InventoryScanner::format_sanitized_summary(&inv);
    assert_eq!(summary, InventoryScanner::format_sanitized_summary(&inv));

    for section in [
        "[CPU]",
        "[内存]",
        "[显卡]",
        "[主板与 BIOS]",
        "[存储]",
        "[网络]",
        "[操作系统]",
    ] {
        assert!(summary.contains(section), "missing section {section}");
    }

    assert!(!summary.contains("N/A"), "summary must never contain N/A");
    // Exact integer capacities omit `.0`, fractional capacities keep decimal.
    assert!(summary.contains("64 GB"), "summary:\n{summary}");
    assert!(summary.contains("32 GB"), "summary:\n{summary}");
    assert!(summary.contains("24 GB"), "summary:\n{summary}");
    assert!(summary.contains("0.5 GB"), "summary:\n{summary}");
    assert!(summary.contains("2 TB"), "summary:\n{summary}");
    assert!(summary.contains("1.5 TB"), "summary:\n{summary}");
    assert!(summary.contains("1 TB"), "summary:\n{summary}");
    assert!(summary.contains("465.8 GB"), "summary:\n{summary}");
    assert!(!summary.contains("64.0 GB"), "must omit .0 for integers");
    assert!(!summary.contains("2.0 TB"), "must omit .0 for integers");

    // Deterministic ordering verified in rendered summary:
    // Discrete GPU before integrated GPU
    let rtx_pos = summary.find("NVIDIA GeForce RTX 4090").unwrap();
    let igpu_pos = summary.find("AMD Radeon Graphics").unwrap();
    assert!(rtx_pos < igpu_pos, "discrete GPU must come first");

    // Volumes ascending by mount_point
    let c_pos = summary.find("C:\\").unwrap();
    let d_pos = summary.find("D:\\").unwrap();
    assert!(c_pos < d_pos, "C:\\ must come before D:\\");

    // NICs descending by link_speed_mbps
    let eth_pos = summary.find("以太网").unwrap();
    let wifi_pos = summary.find("Wi-Fi").unwrap();
    assert!(
        eth_pos < wifi_pos,
        "2500 Mbps NIC must come before 1200 Mbps NIC"
    );
}

#[test]
fn summary_shows_unknown_for_empty_categories_and_omits_missing_subfields() {
    let summary = InventoryScanner::format_sanitized_summary(&HardwareInventory::default());

    assert!(!summary.contains("N/A"));
    for section in [
        "[CPU]\n未知",
        "[内存]\n未知",
        "[显卡]\n未知",
        "[主板与 BIOS]\n未知",
        "[存储]\n未知",
        "[网络]\n未知",
        "[操作系统]\n未知",
    ] {
        assert!(
            summary.contains(section),
            "expected empty category section {section:?} in:\n{summary}"
        );
    }
    assert!(!summary.contains("说明:"));
}

#[test]
fn summary_sanitizes_oem_placeholders_macs_uuids_and_appends_degradation_note() {
    let inv = HardwareInventory {
        cpu: CpuInventory {
            name: Some("To Be Filled By O.E.M.".into()),
            physical_cores: Some(8),
            ..Default::default()
        },
        gpus: vec![GpuInventory {
            name: "Default string".into(),
            vendor: Some("NVIDIA".into()),
            dedicated_vram_bytes: Some(8 * GIB),
            driver_version: Some("N/A".into()),
            is_discrete: true,
        }],
        motherboard_bios: MotherboardBiosInventory {
            board_manufacturer: Some("To Be Filled By O.E.M.".into()),
            board_product: Some("Board {550e8400-e29b-41d4-a716-446655440000} Z790".into()),
            bios_version: Some("Unknown".into()),
            ..Default::default()
        },
        networks: vec![NetworkAdapterInventory {
            name: "Intel NIC (00:1A:2B:3C:4D:5E)".into(),
            description: Some("AA-BB-CC-DD-EE-FF".into()),
            link_speed_mbps: Some(1000),
            is_connected: true,
        }],
        partial_degradation_note: Some("部分硬件信息已降级：物理磁盘信息 (WMI) 超时已降级".into()),
        ..Default::default()
    };

    let summary = InventoryScanner::format_sanitized_summary(&inv);

    assert!(!summary.contains("To Be Filled By O.E.M."));
    assert!(!summary.contains("Default string"));
    assert!(!summary.contains("N/A"));
    assert!(!summary.contains("Unknown"));
    assert!(!summary.contains("550e8400-e29b-41d4-a716-446655440000"));
    assert!(!summary.contains("00:1A:2B:3C:4D:5E"));
    assert!(!summary.contains("AA-BB-CC-DD-EE-FF"));

    assert!(summary.contains("8 核"), "summary:\n{summary}");
    assert!(summary.contains("未知 GPU"), "summary:\n{summary}");
    assert!(summary.contains("Board Z790"), "summary:\n{summary}");
    assert!(summary.contains("Intel NIC"), "summary:\n{summary}");

    let last_line = summary.lines().last().unwrap();
    assert!(
        last_line.contains("部分硬件信息已降级：物理磁盘信息 (WMI) 超时已降级"),
        "expected degradation note at end, got last line: {last_line:?}"
    );
}
