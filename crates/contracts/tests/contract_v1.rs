use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, ConfigWarning, CpuInventory, CpuMetrics,
    DiskMetrics, DisplayAnchor, EdgeAnchor, GpuDescriptor, GpuInventory, GpuMetrics,
    HardwareInventory, InventoryState, LogLevel, LogicalVolumeInfo, MemoryInventory, MemoryMetrics,
    MemoryModuleInfo, MetricSnapshot, MetricValue, MetricVisibility, MetricsSelection,
    MotherboardBiosInventory, NetworkAdapterInventory, NetworkMetrics, NicDescriptor,
    OpacityPreset, OsInventory, PhysicalDiskInfo, RefreshInterval, SCHEMA_VERSION,
    StorageInventory, StorageMode, ThemeMode, UiEvent, WindowLayer,
};

#[test]
fn app_config_default_matches_v1_spec() {
    let cfg = AppConfig::default();

    assert_eq!(SCHEMA_VERSION, 1);
    assert_eq!(cfg.schema_version, 1);
    assert_eq!(cfg.refresh_interval, RefreshInterval::OneSec);
    assert_eq!(
        cfg.visible_metrics,
        MetricVisibility {
            cpu: true,
            memory: true,
            gpu: true,
            disk: true,
            network: true,
        }
    );
    assert_eq!(
        cfg.selection,
        MetricsSelection {
            gpu_id: None,
            nic_id: None,
        }
    );
    assert_eq!(cfg.window_layer, WindowLayer::Desktop);
    assert!(!cfg.locked);
    assert!(!cfg.click_through);
    assert_eq!(cfg.theme, ThemeMode::System);
    assert_eq!(cfg.opacity, OpacityPreset::Alpha85);
    assert_eq!(cfg.display_anchor, None);
    assert_eq!(cfg.log_level, None);
}

#[test]
fn app_config_toml_roundtrip_and_forward_compat() {
    let original = AppConfig {
        schema_version: SCHEMA_VERSION,
        refresh_interval: RefreshInterval::TwoSec,
        visible_metrics: MetricVisibility {
            cpu: true,
            memory: true,
            gpu: false,
            disk: true,
            network: false,
        },
        selection: MetricsSelection {
            gpu_id: Some("gpu-0".to_string()),
            nic_id: Some("nic-eth0".to_string()),
        },
        window_layer: WindowLayer::AlwaysOnTop,
        locked: true,
        click_through: true,
        theme: ThemeMode::Dark,
        opacity: OpacityPreset::Alpha70,
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#DELA123#4&123456".to_string(),
            is_primary: false,
            offset_x_dip: 16.0,
            offset_y_dip: 24.5,
            anchor: EdgeAnchor::TopRight,
        }),
        log_level: Some(LogLevel::Debug),
    };

    let serialized = toml::to_string(&original).expect("AppConfig should serialize to TOML");
    let decoded: AppConfig =
        toml::from_str(&serialized).expect("AppConfig should deserialize from TOML");
    assert_eq!(decoded, original);

    // Missing fields fall back to v1 defaults; unknown fields are silently ignored.
    let partial_toml = r#"
        schema_version = 1
        locked = true
        future_unknown_field = "ignored"

        [visible_metrics]
        gpu = false
        another_future_metric = true
    "#;
    let parsed: AppConfig =
        toml::from_str(partial_toml).expect("partial TOML with unknown fields should parse");
    assert_eq!(parsed.schema_version, 1);
    assert!(parsed.locked);
    assert!(!parsed.click_through);
    assert_eq!(parsed.refresh_interval, RefreshInterval::OneSec);
    assert!(parsed.visible_metrics.cpu);
    assert!(!parsed.visible_metrics.gpu);
    assert!(parsed.visible_metrics.network);
    assert_eq!(parsed.opacity, OpacityPreset::Alpha85);
    assert_eq!(parsed.theme, ThemeMode::System);
}

#[test]
fn metric_value_and_snapshot_semantics() {
    let available: MetricValue<u32> = MetricValue::Available(42);
    let unsupported: MetricValue<u32> = MetricValue::Unsupported;
    let restricted: MetricValue<u32> = MetricValue::PermissionRestricted;

    assert!(available.is_available());
    assert_eq!(available.as_option(), Some(&42));
    assert!(!unsupported.is_available());
    assert_eq!(unsupported.as_option(), None);
    assert!(!restricted.is_available());
    assert_eq!(restricted.as_option(), None);
    assert_ne!(unsupported, restricted);

    let snapshot = MetricSnapshot {
        cpu: MetricValue::Available(CpuMetrics {
            usage_percent: 23.5,
            frequency_ghz: MetricValue::Available(4.2),
        }),
        memory: MetricValue::Available(MemoryMetrics {
            usage_percent: 50.0,
            used_bytes: 16 * 1024 * 1024 * 1024,
            total_bytes: 32 * 1024 * 1024 * 1024,
        }),
        gpu: MetricValue::Available(GpuMetrics {
            active_gpu_id: Some("gpu-0".to_string()),
            active_gpu_name: Some("RTX 4070".to_string()),
            usage_percent: MetricValue::Available(12.0),
            vram_used_bytes: MetricValue::Available(2 * 1024 * 1024 * 1024),
            vram_total_bytes: MetricValue::Available(12 * 1024 * 1024 * 1024),
            temperature_celsius: MetricValue::Unsupported,
        }),
        disk: MetricValue::Available(DiskMetrics {
            read_bytes_per_sec: 1_048_576,
            write_bytes_per_sec: 524_288,
        }),
        network: MetricValue::PermissionRestricted,
        available_gpus: vec![GpuDescriptor {
            id: "gpu-0".to_string(),
            name: "RTX 4070".to_string(),
            is_discrete: true,
        }],
        available_nics: vec![NicDescriptor {
            id: "nic-0".to_string(),
            name: "Ethernet".to_string(),
            is_active: true,
        }],
    };

    assert_eq!(snapshot.clone(), snapshot);
    let net = NetworkMetrics {
        download_bytes_per_sec: 12_500_000,
        upload_bytes_per_sec: 2_500_000,
    };
    assert_eq!(MetricValue::Available(net.clone()).as_option(), Some(&net));
    assert_eq!(
        RefreshInterval::OneSec.as_duration(),
        Duration::from_secs(1)
    );
    assert_eq!(
        RefreshInterval::TwoSec.as_duration(),
        Duration::from_secs(2)
    );
    assert_eq!(
        RefreshInterval::FiveSec.as_duration(),
        Duration::from_secs(5)
    );
    assert_eq!(OpacityPreset::Opaque100.alpha_percent(), 100);
    assert_eq!(OpacityPreset::Alpha30.alpha_percent(), 30);
}

#[test]
fn hardware_inventory_and_volume_boundaries() {
    let normal_vol = LogicalVolumeInfo {
        mount_point: r"C:\".to_string(),
        label: Some("System".to_string()),
        file_system: Some("NTFS".to_string()),
        total_bytes: 1_000_000,
        free_bytes: 350_000,
    };
    assert_eq!(normal_vol.used_bytes(), 650_000);

    // Defensive saturation if free_bytes ever exceeds total_bytes from an OS reading.
    let overflow_vol = LogicalVolumeInfo {
        mount_point: r"D:\".to_string(),
        label: None,
        file_system: None,
        total_bytes: 100,
        free_bytes: 250,
    };
    assert_eq!(overflow_vol.used_bytes(), 0);

    let inventory = HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 7 7800X3D".to_string()),
            manufacturer: Some("AMD".to_string()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            base_clock_mhz: Some(4200),
            architecture: Some("x86_64".to_string()),
        },
        memory: MemoryInventory {
            total_bytes: Some(32 * 1024 * 1024 * 1024),
            modules: vec![MemoryModuleInfo {
                slot: Some("DIMM_A2".to_string()),
                manufacturer: Some("G.Skill".to_string()),
                part_number: Some("F5-6000J3038F16G".to_string()),
                capacity_bytes: Some(16 * 1024 * 1024 * 1024),
                speed_mhz: Some(6000),
                memory_type: Some("DDR5".to_string()),
            }],
        },
        gpus: vec![GpuInventory {
            name: "NVIDIA GeForce RTX 4070".to_string(),
            vendor: Some("NVIDIA".to_string()),
            dedicated_vram_bytes: Some(12 * 1024 * 1024 * 1024),
            driver_version: Some("566.14".to_string()),
            is_discrete: true,
        }],
        motherboard_bios: MotherboardBiosInventory {
            board_manufacturer: Some("ASUS".to_string()),
            board_product: Some("ROG STRIX B650E-F".to_string()),
            board_version: None,
            bios_vendor: Some("American Megatrends".to_string()),
            bios_version: Some("2613".to_string()),
            bios_release_date: Some("2024-04-12".to_string()),
        },
        storage: StorageInventory {
            disks: vec![PhysicalDiskInfo {
                model: "Samsung SSD 990 PRO 2TB".to_string(),
                interface_type: Some("NVMe".to_string()),
                media_type: Some("SSD".to_string()),
                size_bytes: Some(2_000_398_934_016),
            }],
            volumes: vec![normal_vol],
        },
        networks: vec![NetworkAdapterInventory {
            name: "Intel(R) Ethernet Controller I225-V".to_string(),
            description: Some("2.5GbE".to_string()),
            link_speed_mbps: Some(2500),
            is_connected: true,
        }],
        os: OsInventory {
            product_name: Some("Windows 11 Pro".to_string()),
            display_version: Some("24H2".to_string()),
            build_number: Some("26100".to_string()),
            architecture: Some("x86_64".to_string()),
        },
        partial_degradation_note: None,
    };

    let state = InventoryState::Ready(inventory.clone());
    assert_eq!(state, InventoryState::Ready(inventory.clone()));

    let failed = InventoryState::Failed {
        cached: Some(inventory),
        reason: "WMI timed out".to_string(),
    };
    assert!(matches!(
        failed,
        InventoryState::Failed {
            cached: Some(_),
            ..
        }
    ));
}

#[test]
fn contract_types_are_send_and_sync_value_types() {
    fn assert_send_sync<T: Send + Sync + Clone + std::fmt::Debug>() {}

    assert_send_sync::<AppConfig>();
    assert_send_sync::<MetricSnapshot>();
    assert_send_sync::<HardwareInventory>();
    assert_send_sync::<InventoryState>();
    assert_send_sync::<StorageMode>();
    assert_send_sync::<AutostartStatus>();
    assert_send_sync::<ConfigWarning>();
    assert_send_sync::<ConfigLoadOutcome>();
    assert_send_sync::<UiEvent>();

    let outcome = ConfigLoadOutcome {
        config: AppConfig::default(),
        storage_mode: StorageMode::PortableReadOnly,
        warning: Some(ConfigWarning::PortableReadOnly),
    };
    assert_eq!(outcome.storage_mode, StorageMode::PortableReadOnly);
    assert_eq!(
        UiEvent::PowerPauseChanged { paused: true },
        UiEvent::PowerPauseChanged { paused: true }
    );
    assert_ne!(AutostartStatus::Disabled, AutostartStatus::DisabledBySystem);
}
