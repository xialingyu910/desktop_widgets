#![cfg(feature = "test-support")]

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuInventory, GpuInventory, HardwareInventory, InventoryState,
    LogicalVolumeInfo, MemoryInventory, MemoryModuleInfo, MotherboardBiosInventory,
    NetworkAdapterInventory, OsInventory, PhysicalDiskInfo, StorageInventory,
};
use desktop_ui::test_support::{
    CompactScene, DETAIL_KV_KEY_WIDTH_DIP, DETAIL_KV_ROW_HEIGHT_DIP, DETAIL_NAV_RAIL_WIDTH_DIP,
    DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_WIDTH_DIP, DetailCategory, DetailEntry, DetailHitZone,
    DetailKvRow, DetailLayout, DetailLayoutItem, DetailScene, DetailViewModel,
    EMPTY_CATEGORY_PLACEHOLDER, HostBackend, HostController, MenuCommand, MonitorDescriptor,
    PixelRect, RenderError, ResolvedTheme, UNAVAILABLE_DASH, VK_DOWN_CODE, VK_ESCAPE_CODE,
    VK_UP_CODE, VolumeBarTone, WakeupMessage, WakeupPoster, WindowInfo, compute_detail_layout,
    detail_hit_test, dispatch_detail_key_down, dispatch_detail_left_click, dispatch_menu_command,
    dispatch_session_lock, dispatch_wakeup, format_volume_bar, run_host_with_backend,
};
use desktop_ui::{StateReadSlot, UiError};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

fn sample_full_inventory() -> HardwareInventory {
    HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 7 7800X3D".into()),
            manufacturer: Some("AuthenticAMD".into()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            base_clock_mhz: Some(4200),
            architecture: Some("x86_64".into()),
        },
        memory: MemoryInventory {
            total_bytes: Some(32 * GIB),
            modules: vec![
                MemoryModuleInfo {
                    slot: Some("DIMM_A2".into()),
                    manufacturer: Some("SK Hynix".into()),
                    part_number: Some("HMCG78AGBUA081N".into()),
                    capacity_bytes: Some(16 * GIB),
                    speed_mhz: Some(6000),
                    memory_type: Some("DDR5".into()),
                },
                MemoryModuleInfo {
                    slot: Some("DIMM_B2".into()),
                    manufacturer: None,
                    part_number: Some("HMCG78AGBUA081N".into()),
                    capacity_bytes: Some(16 * GIB),
                    speed_mhz: Some(6000),
                    memory_type: Some("DDR5".into()),
                },
            ],
        },
        gpus: vec![
            GpuInventory {
                name: "NVIDIA GeForce RTX 4080 SUPER".into(),
                vendor: Some("NVIDIA".into()),
                dedicated_vram_bytes: Some(16 * GIB),
                driver_version: Some("566.36".into()),
                is_discrete: true,
            },
            GpuInventory {
                name: "AMD Radeon(TM) Graphics".into(),
                vendor: Some("AMD".into()),
                dedicated_vram_bytes: Some(512 * MIB),
                driver_version: None,
                is_discrete: false,
            },
        ],
        motherboard_bios: MotherboardBiosInventory {
            board_manufacturer: Some("ASUSTeK".into()),
            board_product: Some("ROG STRIX B650E-F".into()),
            board_version: Some("Rev 1.xx".into()),
            bios_vendor: Some("American Megatrends".into()),
            bios_version: Some("3024".into()),
            bios_release_date: Some("2024-08-12".into()),
        },
        storage: StorageInventory {
            disks: vec![
                PhysicalDiskInfo {
                    model: "Samsung SSD 990 PRO 2TB".into(),
                    interface_type: Some("NVMe".into()),
                    media_type: Some("SSD".into()),
                    size_bytes: Some(2 * TIB),
                },
                PhysicalDiskInfo {
                    model: "WDC WD40EZAZ".into(),
                    interface_type: Some("SATA".into()),
                    media_type: None,
                    size_bytes: Some(4 * TIB),
                },
            ],
            volumes: vec![
                LogicalVolumeInfo {
                    mount_point: "C:\\".into(),
                    label: Some("系统".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: 500 * GIB,
                    free_bytes: 300 * GIB,
                },
                LogicalVolumeInfo {
                    mount_point: "D:".into(),
                    label: None,
                    file_system: Some("NTFS".into()),
                    total_bytes: 2 * TIB,
                    free_bytes: 512 * GIB,
                },
            ],
        },
        networks: vec![
            NetworkAdapterInventory {
                name: "以太网".into(),
                description: Some("Intel(R) Ethernet Controller I225-V".into()),
                link_speed_mbps: Some(2500),
                is_connected: true,
            },
            NetworkAdapterInventory {
                name: "WLAN".into(),
                description: Some("MediaTek Wi-Fi 6E".into()),
                link_speed_mbps: Some(100),
                is_connected: false,
            },
        ],
        os: OsInventory {
            product_name: Some("Windows 11 Pro".into()),
            display_version: Some("24H2".into()),
            build_number: Some("26100".into()),
            architecture: Some("64-bit".into()),
        },
        partial_degradation_note: None,
    }
}

fn kv_rows(entries: &[DetailEntry]) -> Vec<(&str, &str)> {
    entries
        .iter()
        .filter_map(|e| match e {
            DetailEntry::KeyValue(DetailKvRow { key, value }) => {
                Some((key.as_str(), value.as_str()))
            }
            DetailEntry::VolumeBar(_) => None,
        })
        .collect()
}

#[test]
fn detail_category_order_labels_default_and_stepping() {
    assert_eq!(DetailCategory::default(), DetailCategory::Cpu);
    assert_eq!(
        DetailCategory::ALL,
        [
            DetailCategory::Cpu,
            DetailCategory::Memory,
            DetailCategory::Gpu,
            DetailCategory::MotherboardBios,
            DetailCategory::Storage,
            DetailCategory::Network,
            DetailCategory::Os,
        ]
    );

    let labels: Vec<&str> = DetailCategory::ALL.iter().map(|c| c.label()).collect();
    assert_eq!(
        labels,
        vec![
            "CPU",
            "内存",
            "GPU",
            "主板与 BIOS",
            "存储与卷",
            "网络",
            "系统",
        ]
    );

    // Stepping clamps at ends without wrapping.
    assert_eq!(DetailCategory::Cpu.prev(), DetailCategory::Cpu);
    assert_eq!(DetailCategory::Cpu.next(), DetailCategory::Memory);
    assert_eq!(DetailCategory::Os.prev(), DetailCategory::Network);
    assert_eq!(DetailCategory::Os.next(), DetailCategory::Os);
}

#[test]
fn all_seven_categories_format_fields_in_exact_spec_order() {
    let inv = sample_full_inventory();
    let model = DetailViewModel::from_inventory_state(&InventoryState::Ready(inv));

    // 1. CPU
    let cpu = model.category(DetailCategory::Cpu);
    assert_eq!(cpu.empty_placeholder, None);
    assert_eq!(cpu.sections.len(), 1);
    assert_eq!(
        kv_rows(&cpu.sections[0].entries),
        vec![
            ("型号", "AMD Ryzen 7 7800X3D"),
            ("制造商", "AuthenticAMD"),
            ("核心/线程", "8 核 / 16 线程"),
            ("基础频率", "4.20 GHz"),
            ("架构", "x86_64"),
        ]
    );

    // 2. Memory (total + multi-module)
    let mem = model.category(DetailCategory::Memory);
    assert_eq!(mem.empty_placeholder, None);
    assert_eq!(mem.sections.len(), 2);
    assert_eq!(kv_rows(&mem.sections[0].entries), vec![("总容量", "32 GB")]);
    assert_eq!(mem.sections[1].title.as_deref(), Some("内存模组"));
    assert_eq!(
        kv_rows(&mem.sections[1].entries),
        vec![
            (
                "模组 1",
                "DIMM_A2 · 16 GB · DDR5 · 6000 MT/s · SK Hynix · HMCG78AGBUA081N"
            ),
            (
                "模组 2",
                "DIMM_B2 · 16 GB · DDR5 · 6000 MT/s · HMCG78AGBUA081N"
            ),
        ]
    );

    // 3. GPU (multi-GPU: discrete + integrated, None driver hidden)
    let gpu = model.category(DetailCategory::Gpu);
    assert_eq!(gpu.empty_placeholder, None);
    assert_eq!(gpu.sections.len(), 2);
    assert_eq!(gpu.sections[0].title.as_deref(), Some("GPU 1"));
    assert_eq!(
        kv_rows(&gpu.sections[0].entries),
        vec![
            ("名称", "NVIDIA GeForce RTX 4080 SUPER"),
            ("厂商", "NVIDIA"),
            ("类型", "独立"),
            ("专用显存", "16 GB"),
            ("驱动版本", "566.36"),
        ]
    );
    assert_eq!(gpu.sections[1].title.as_deref(), Some("GPU 2"));
    assert_eq!(
        kv_rows(&gpu.sections[1].entries),
        vec![
            ("名称", "AMD Radeon(TM) Graphics"),
            ("厂商", "AMD"),
            ("类型", "集成"),
            ("专用显存", "0.5 GB"),
        ]
    );

    // 4. Motherboard & BIOS
    let mb = model.category(DetailCategory::MotherboardBios);
    assert_eq!(mb.empty_placeholder, None);
    assert_eq!(mb.sections.len(), 1);
    assert_eq!(
        kv_rows(&mb.sections[0].entries),
        vec![
            ("主板厂商", "ASUSTeK"),
            ("主板型号", "ROG STRIX B650E-F"),
            ("主板版本", "Rev 1.xx"),
            ("BIOS 厂商", "American Megatrends"),
            ("BIOS 版本", "3024"),
            ("BIOS 日期", "2024-08-12"),
        ]
    );

    // 5. Storage & Volumes (physical disks first, then logical volumes)
    let storage = model.category(DetailCategory::Storage);
    assert_eq!(storage.empty_placeholder, None);
    assert_eq!(storage.sections.len(), 2);
    assert_eq!(storage.sections[0].title.as_deref(), Some("物理磁盘"));
    assert_eq!(
        kv_rows(&storage.sections[0].entries),
        vec![
            ("磁盘 1", "Samsung SSD 990 PRO 2TB · NVMe · SSD · 2 TB"),
            ("磁盘 2", "WDC WD40EZAZ · SATA · 4 TB"),
        ]
    );
    assert_eq!(storage.sections[1].title.as_deref(), Some("逻辑卷"));
    assert_eq!(storage.sections[1].entries.len(), 2);

    // 6. Network (multi-NIC: Gbps & Mbps, connected & disconnected)
    let net = model.category(DetailCategory::Network);
    assert_eq!(net.empty_placeholder, None);
    assert_eq!(net.sections.len(), 2);
    assert_eq!(net.sections[0].title.as_deref(), Some("适配器 1"));
    assert_eq!(
        kv_rows(&net.sections[0].entries),
        vec![
            ("名称", "以太网"),
            ("描述", "Intel(R) Ethernet Controller I225-V"),
            ("链路速度", "2.5 Gbps"),
            ("状态", "已连接"),
        ]
    );
    assert_eq!(net.sections[1].title.as_deref(), Some("适配器 2"));
    assert_eq!(
        kv_rows(&net.sections[1].entries),
        vec![
            ("名称", "WLAN"),
            ("描述", "MediaTek Wi-Fi 6E"),
            ("链路速度", "100 Mbps"),
            ("状态", "未连接"),
        ]
    );

    // 7. OS
    let os = model.category(DetailCategory::Os);
    assert_eq!(os.empty_placeholder, None);
    assert_eq!(os.sections.len(), 1);
    assert_eq!(
        kv_rows(&os.sections[0].entries),
        vec![
            ("产品名称", "Windows 11 Pro"),
            ("版本", "24H2"),
            ("内部版本", "26100"),
            ("架构", "64-bit"),
        ]
    );
}

#[test]
fn none_fields_are_omitted_and_empty_categories_show_not_detected_placeholder() {
    let empty_model =
        DetailViewModel::from_inventory_state(&InventoryState::Ready(HardwareInventory::default()));
    for cat in DetailCategory::ALL {
        let content = empty_model.category(cat);
        assert!(content.is_empty(), "{cat:?} must be empty");
        assert!(content.sections.is_empty());
        assert_eq!(content.empty_placeholder, Some(EMPTY_CATEGORY_PLACEHOLDER));
        assert_eq!(EMPTY_CATEGORY_PLACEHOLDER, "未检测到");
    }

    // Partial fields: only physical cores present, blank strings treated as absent, 1 Gbps exact.
    let partial = HardwareInventory {
        cpu: CpuInventory {
            name: Some("   ".into()),
            manufacturer: None,
            physical_cores: Some(6),
            logical_processors: None,
            base_clock_mhz: None,
            architecture: Some("ARM64".into()),
        },
        memory: MemoryInventory {
            total_bytes: None,
            modules: vec![MemoryModuleInfo::default()],
        },
        networks: vec![NetworkAdapterInventory {
            name: "Ethernet".into(),
            description: None,
            link_speed_mbps: Some(1000),
            is_connected: true,
        }],
        ..HardwareInventory::default()
    };
    let model = DetailViewModel::from_inventory(Some(&partial));

    let cpu = model.category(DetailCategory::Cpu);
    assert_eq!(
        kv_rows(&cpu.sections[0].entries),
        vec![("核心/线程", "6 核"), ("架构", "ARM64")]
    );

    // Module with all None fields is omitted -> whole Memory category becomes empty.
    let mem = model.category(DetailCategory::Memory);
    assert!(mem.is_empty());
    assert_eq!(mem.empty_placeholder, Some("未检测到"));

    // Single network adapter omits "适配器 1" header and formats 1000 Mbps -> "1 Gbps".
    let net = model.category(DetailCategory::Network);
    assert_eq!(net.sections.len(), 1);
    assert_eq!(net.sections[0].title, None);
    assert_eq!(
        kv_rows(&net.sections[0].entries),
        vec![
            ("名称", "Ethernet"),
            ("链路速度", "1 Gbps"),
            ("状态", "已连接")
        ]
    );
}

#[test]
fn volume_capacity_bar_handles_zero_capacity_clamping_thresholds_and_gib_tb_units() {
    // 1. Zero capacity -> empty bar (0.0) & "—"
    let zero = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "Z:".into(),
        label: Some("Empty".into()),
        file_system: None,
        total_bytes: 0,
        free_bytes: 0,
    });
    assert_eq!(zero.title, "Z: Empty");
    assert_eq!(zero.usage_label, UNAVAILABLE_DASH);
    assert_eq!(zero.fill_ratio, 0.0);
    assert_eq!(zero.tone, VolumeBarTone::Accent);

    // 2. < 75% -> Accent; integer total omits ".0"
    let normal = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "C:\\".into(),
        label: Some("系统".into()),
        file_system: Some("NTFS".into()),
        total_bytes: 500 * GIB,
        free_bytes: 300 * GIB,
    });
    assert_eq!(normal.title, "C: 系统 · NTFS");
    assert_eq!(normal.usage_label, "已用 200.0 / 500 GB · 剩余 300.0 GB");
    assert!((normal.fill_ratio - 0.4).abs() < 1e-5);
    assert_eq!(normal.tone, VolumeBarTone::Accent);

    // 3. Fractional GiB total keeps 1 decimal, 74.9% stays Accent
    let below_75 = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "E:".into(),
        label: None,
        file_system: Some("exFAT".into()),
        total_bytes: 1000 * GIB + 512 * MIB, // 1000.5 GiB
        free_bytes: 251 * GIB,
    });
    assert_eq!(below_75.title, "E: · exFAT");
    assert_eq!(below_75.tone, VolumeBarTone::Accent);
    assert!(below_75.usage_label.contains("/ 1000.5 GB"));

    // 4. Exact 75% -> Warning (Amber)
    let exact_75 = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "F:".into(),
        label: None,
        file_system: None,
        total_bytes: 400 * GIB,
        free_bytes: 100 * GIB,
    });
    assert_eq!(exact_75.title, "F:");
    assert_eq!(exact_75.tone, VolumeBarTone::Warning);
    assert!((exact_75.fill_ratio - 0.75).abs() < 1e-5);
    assert_eq!(exact_75.usage_label, "已用 300.0 / 400 GB · 剩余 100.0 GB");

    // 5. 89% -> still Warning
    let at_89 = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "G:".into(),
        label: None,
        file_system: None,
        total_bytes: 100 * GIB,
        free_bytes: 11 * GIB,
    });
    assert_eq!(at_89.tone, VolumeBarTone::Warning);

    // 6. Exact 90% -> Danger (Red)
    let exact_90 = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "H:".into(),
        label: None,
        file_system: Some("NTFS".into()),
        total_bytes: 100 * GIB,
        free_bytes: 10 * GIB,
    });
    assert_eq!(exact_90.tone, VolumeBarTone::Danger);
    assert!((exact_90.fill_ratio - 0.90).abs() < 1e-5);

    // 7. >= 1024 GiB uses TB, whole TB omits ".0", fractional TB keeps 1 decimal
    let two_tb = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "D:".into(),
        label: Some("数据".into()),
        file_system: Some("NTFS".into()),
        total_bytes: 2 * TIB,
        free_bytes: 512 * GIB, // 0.5 TB free, 1.5 TB used (75% -> Warning)
    });
    assert_eq!(two_tb.title, "D: 数据 · NTFS");
    assert_eq!(two_tb.usage_label, "已用 1.5 / 2 TB · 剩余 0.5 TB");
    assert_eq!(two_tb.tone, VolumeBarTone::Warning);
    assert!((two_tb.fill_ratio - 0.75).abs() < 1e-5);

    let one_point_five_tb = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "I:".into(),
        label: None,
        file_system: None,
        total_bytes: 1536 * GIB, // 1.5 TiB
        free_bytes: 1536 * GIB,
    });
    assert_eq!(
        one_point_five_tb.usage_label,
        "已用 0.0 / 1.5 TB · 剩余 1.5 TB"
    );
    assert_eq!(one_point_five_tb.fill_ratio, 0.0);
    assert_eq!(one_point_five_tb.tone, VolumeBarTone::Accent);

    // 8. Total in (1023.95 GiB .. 1024 GiB) promotes to "1 TB" (never "1024 GB"),
    //    matching format_detail_capacity_bytes.
    let just_below_1tb = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "K:".into(),
        label: None,
        file_system: Some("NTFS".into()),
        total_bytes: TIB - 1,
        free_bytes: 512 * GIB,
    });
    assert_eq!(just_below_1tb.usage_label, "已用 0.5 / 1 TB · 剩余 0.5 TB");
    assert!(
        !just_below_1tb.usage_label.contains("1024 GB"),
        "must promote to 1 TB instead of 1024 GB: {}",
        just_below_1tb.usage_label
    );

    // 9. Defensive clamp: free_bytes > total_bytes clamps fill_ratio to 0.0 and remaining to total
    let bogus_free = format_volume_bar(&LogicalVolumeInfo {
        mount_point: "J:".into(),
        label: None,
        file_system: None,
        total_bytes: 100 * GIB,
        free_bytes: 150 * GIB,
    });
    assert_eq!(bogus_free.fill_ratio, 0.0);
    assert_eq!(bogus_free.tone, VolumeBarTone::Accent);
    assert_eq!(bogus_free.usage_label, "已用 0.0 / 100 GB · 剩余 100.0 GB");
}

#[test]
fn detail_layout_positions_nav_rail_kv_rows_volume_bars_and_hit_zones() {
    let mut inv = sample_full_inventory();
    // Very long value to prove single-line fixed row height does not expand or wrap.
    inv.cpu.name = Some("AMD Ryzen 9 9950X3D ".repeat(12));
    let model = DetailViewModel::from_inventory(Some(&inv));

    // 1. CPU category layout
    let cpu_layout: DetailLayout = compute_detail_layout(&model, DetailCategory::Cpu);
    assert!((cpu_layout.header_rect.width - DETAIL_WINDOW_WIDTH_DIP).abs() < 1e-3);
    assert!((cpu_layout.nav_rail_rect.width - DETAIL_NAV_RAIL_WIDTH_DIP).abs() < 1e-3);
    assert!((cpu_layout.nav_rail_rect.right() - cpu_layout.content_viewport_rect.x).abs() < 1e-3);
    assert!((cpu_layout.content_viewport_rect.right() - DETAIL_WINDOW_WIDTH_DIP).abs() < 1e-3);
    assert!((cpu_layout.content_viewport_rect.bottom() - cpu_layout.footer.rect.y).abs() < 1e-3);
    assert!((cpu_layout.footer.rect.bottom() - DETAIL_WINDOW_HEIGHT_DIP).abs() < 1e-3);
    assert_eq!(cpu_layout.empty_placeholder, None);

    // 7 nav items in fixed order, non-overlapping, hit-testable.
    assert_eq!(cpu_layout.nav_items.len(), 7);
    for (i, item) in cpu_layout.nav_items.iter().enumerate() {
        assert_eq!(item.category, DetailCategory::ALL[i]);
        assert_eq!(item.label, DetailCategory::ALL[i].label());
        assert_eq!(item.selected, item.category == DetailCategory::Cpu);
        assert!(item.rect.x >= cpu_layout.nav_rail_rect.x);
        assert!(item.rect.right() <= cpu_layout.nav_rail_rect.right());
        assert!(item.rect.y >= cpu_layout.nav_rail_rect.y);
        assert!(item.rect.bottom() <= cpu_layout.nav_rail_rect.bottom());
        if i > 0 {
            assert!(item.rect.y >= cpu_layout.nav_items[i - 1].rect.bottom());
        }
        let cx = item.rect.x + item.rect.width * 0.5;
        let cy = item.rect.y + item.rect.height * 0.5;
        assert_eq!(
            cpu_layout.hit_test(cx, cy),
            DetailHitZone::NavItem(item.category)
        );
        assert_eq!(
            detail_hit_test(cx, cy),
            DetailHitZone::NavItem(item.category)
        );
    }

    // KV rows have fixed height and ~120 DIP key column even with an ultra-long value.
    let kv_items: Vec<_> = cpu_layout
        .items
        .iter()
        .filter_map(|item| match item {
            DetailLayoutItem::KeyValue(row) => Some(row),
            _ => None,
        })
        .collect();
    assert_eq!(kv_items.len(), 5);
    for (i, row) in kv_items.iter().enumerate() {
        assert!((row.row_rect.height - DETAIL_KV_ROW_HEIGHT_DIP).abs() < 1e-3);
        assert!((row.key_rect.width - DETAIL_KV_KEY_WIDTH_DIP).abs() < 1e-3);
        assert!((DETAIL_KV_KEY_WIDTH_DIP - 120.0).abs() <= 10.0);
        assert!(row.value_rect.x > row.key_rect.right());
        assert!(row.value_rect.right() <= cpu_layout.content_viewport_rect.right());
        assert!(row.value_rect.width > 100.0);
        if i > 0 {
            assert!(row.row_rect.y >= kv_items[i - 1].row_rect.bottom());
        }
    }

    // 2. Storage category layout: physical disk KV rows precede volume bars, and bar fill widths match ratio.
    let storage_layout = compute_detail_layout(&model, DetailCategory::Storage);
    assert!(storage_layout.content_height_dip > 0.0);
    let mut first_disk_y = None;
    let mut first_vol_y = None;
    let mut volume_bars = Vec::new();
    for item in &storage_layout.items {
        match item {
            DetailLayoutItem::KeyValue(row) => {
                first_disk_y.get_or_insert(row.row_rect.y);
            }
            DetailLayoutItem::VolumeBar(bar) => {
                first_vol_y.get_or_insert(bar.row_rect.y);
                volume_bars.push(bar);
            }
            _ => {}
        }
    }
    assert!(
        first_disk_y.unwrap() < first_vol_y.unwrap(),
        "physical disks must be laid out above logical volumes"
    );
    assert_eq!(volume_bars.len(), 2);
    for bar in &volume_bars {
        assert!(bar.title_rect.bottom() <= bar.track_rect.y);
        assert!(bar.track_rect.bottom() <= bar.label_rect.y);
        let expected_fill_w = bar.track_rect.width * bar.fill_ratio;
        assert!((bar.fill_rect.width - expected_fill_w).abs() < 1e-3);
    }

    // 3. Empty category shows centered "未检测到" placeholder.
    let empty_model = DetailViewModel::from_inventory(None);
    let empty_layout = compute_detail_layout(&empty_model, DetailCategory::Gpu);
    assert!(empty_layout.items.is_empty());
    let ph = empty_layout
        .empty_placeholder
        .as_ref()
        .expect("empty category must have placeholder");
    assert_eq!(ph.text, "未检测到");
    assert!(ph.rect.x >= empty_layout.content_viewport_rect.x);
    assert!(ph.rect.right() <= empty_layout.content_viewport_rect.right());
    assert!(ph.rect.y >= empty_layout.content_viewport_rect.y);
    assert!(ph.rect.bottom() <= empty_layout.content_viewport_rect.bottom());

    // 4. DetailScene carries theme, selected_category, and layout cleanly.
    let scene = DetailScene::from_inventory_state(
        ResolvedTheme::Light,
        &InventoryState::Ready(inv),
        DetailCategory::Storage,
    );
    assert_eq!(scene.theme, ResolvedTheme::Light);
    assert_eq!(scene.selected_category, DetailCategory::Storage);
    assert_eq!(*scene.layout, storage_layout);
}

// ---------------------------------------------------------------------------
// Slice 4: Host category switching (click & Up/Down), reopen default CPU,
// and notify_inventory() redraw semantics (open vs closed vs render-paused)
// ---------------------------------------------------------------------------

struct MutableSlot<T>(Mutex<T>);

impl<T: Clone + Send + Sync + 'static> MutableSlot<T> {
    fn new(initial: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(initial)))
    }

    fn set(&self, value: T) {
        *self.0.lock().unwrap() = value;
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for MutableSlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

enum HostCmd {
    Wakeup(WakeupMessage),
    Menu(MenuCommand),
    DetailLeftClick { x_dip: f32, y_dip: f32 },
    DetailKeyDown { vkey: u16 },
    SessionLock { locked: bool },
    Inspect(Box<dyn FnOnce(&HostController) + Send>),
}

struct CmdPoster {
    tx: Mutex<mpsc::Sender<HostCmd>>,
}

impl WakeupPoster for CmdPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(HostCmd::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct ContentFakeBackend {
    rx: mpsc::Receiver<HostCmd>,
    tx: mpsc::Sender<HostCmd>,
    poster: Arc<CmdPoster>,
    rendered_detail_scenes: Arc<Mutex<Vec<DetailScene>>>,
}

impl ContentFakeBackend {
    fn new() -> (Self, Arc<Mutex<Vec<DetailScene>>>) {
        let (tx, rx) = mpsc::channel();
        let poster = Arc::new(CmdPoster {
            tx: Mutex::new(tx.clone()),
        });
        let rendered_detail_scenes = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                rx,
                tx,
                poster,
                rendered_detail_scenes: Arc::clone(&rendered_detail_scenes),
            },
            rendered_detail_scenes,
        )
    }

    fn sender(&self) -> mpsc::Sender<HostCmd> {
        self.tx.clone()
    }
}

impl HostBackend for ContentFakeBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        Ok(WindowInfo {
            placement: PixelRect {
                x: 1616,
                y: 16,
                width: 288,
                height: 160,
            },
            dpi: 96,
        })
    }

    fn init_renderer(&mut self, _window: &WindowInfo) -> Result<(), UiError> {
        Ok(())
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        vec![MonitorDescriptor {
            device_path: r"\\?\DISPLAY#PRIMARY".into(),
            is_primary: true,
            work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
            dpi: 96,
        }]
    }

    fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {}

    fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
        self.rendered_detail_scenes
            .lock()
            .unwrap()
            .push(scene.clone());
        Ok(())
    }

    fn system_is_light_theme(&self) -> bool {
        false
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        while let Ok(cmd) = self.rx.recv_timeout(Duration::from_secs(3)) {
            let exit = match cmd {
                HostCmd::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                HostCmd::Menu(command) => dispatch_menu_command(self, controller, command),
                HostCmd::DetailLeftClick { x_dip, y_dip } => {
                    dispatch_detail_left_click(self, controller, x_dip, y_dip)
                }
                HostCmd::DetailKeyDown { vkey } => dispatch_detail_key_down(self, controller, vkey),
                HostCmd::SessionLock { locked } => dispatch_session_lock(self, controller, locked),
                HostCmd::Inspect(f) => {
                    f(controller);
                    false
                }
            };
            if exit {
                break;
            }
        }
    }

    fn destroy_renderer(&mut self) {}

    fn destroy_windows(&mut self) {}
}

fn inspect_host<T: Send + 'static>(
    tx: &mpsc::Sender<HostCmd>,
    f: impl FnOnce(&HostController) -> T + Send + 'static,
) -> T {
    let (res_tx, res_rx) = mpsc::channel();
    tx.send(HostCmd::Inspect(Box::new(move |ctrl| {
        let _ = res_tx.send(f(ctrl));
    })))
    .unwrap();
    res_rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

#[test]
fn nav_click_and_arrow_keys_switch_categories_and_reopen_defaults_to_cpu() {
    let (backend, rendered) = ContentFakeBackend::new();
    let tx = backend.sender();
    let snapshot_slot = MutableSlot::new(None);
    let inv_slot = MutableSlot::new(InventoryState::Ready(sample_full_inventory()));

    let mut worker = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snapshot_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Open Detail View -> defaults to CPU.
                tx.send(HostCmd::Menu(MenuCommand::OpenDetailView)).unwrap();
                let (selected, storage_center) = inspect_host(&tx, |c| {
                    let scene = c.detail_scene().expect("detail open");
                    let storage_item = scene
                        .layout
                        .nav_items
                        .iter()
                        .find(|n| n.category == DetailCategory::Storage)
                        .unwrap();
                    (
                        c.detail_selected_category(),
                        (
                            storage_item.rect.x + storage_item.rect.width * 0.5,
                            storage_item.rect.y + storage_item.rect.height * 0.5,
                        ),
                    )
                });
                assert_eq!(selected, Some(DetailCategory::Cpu));

                // Up arrow at Cpu is a clamped no-op (no redundant redraw).
                tx.send(HostCmd::DetailKeyDown { vkey: VK_UP_CODE })
                    .unwrap();
                assert_eq!(
                    inspect_host(&tx, |c| c.detail_selected_category()),
                    Some(DetailCategory::Cpu)
                );

                // Down arrow moves Cpu -> Memory -> Gpu.
                tx.send(HostCmd::DetailKeyDown { vkey: VK_DOWN_CODE })
                    .unwrap();
                assert_eq!(
                    inspect_host(&tx, |c| c.detail_selected_category()),
                    Some(DetailCategory::Memory)
                );
                tx.send(HostCmd::DetailKeyDown { vkey: VK_DOWN_CODE })
                    .unwrap();
                assert_eq!(
                    inspect_host(&tx, |c| c.detail_selected_category()),
                    Some(DetailCategory::Gpu)
                );

                // Up arrow moves Gpu -> Memory.
                tx.send(HostCmd::DetailKeyDown { vkey: VK_UP_CODE })
                    .unwrap();
                assert_eq!(
                    inspect_host(&tx, |c| c.detail_selected_category()),
                    Some(DetailCategory::Memory)
                );

                // Clicking Storage nav item switches to Storage.
                tx.send(HostCmd::DetailLeftClick {
                    x_dip: storage_center.0,
                    y_dip: storage_center.1,
                })
                .unwrap();
                assert_eq!(
                    inspect_host(&tx, |c| c.detail_selected_category()),
                    Some(DetailCategory::Storage)
                );

                // Clicking Storage again is a no-op (no redundant redraw).
                tx.send(HostCmd::DetailLeftClick {
                    x_dip: storage_center.0,
                    y_dip: storage_center.1,
                })
                .unwrap();

                // Close with Esc and reopen -> must reset to Cpu.
                tx.send(HostCmd::DetailKeyDown {
                    vkey: VK_ESCAPE_CODE,
                })
                .unwrap();
                assert!(!inspect_host(&tx, |c| c.is_detail_open()));

                tx.send(HostCmd::Menu(MenuCommand::OpenDetailView)).unwrap();
                assert_eq!(
                    inspect_host(&tx, |c| c.detail_selected_category()),
                    Some(DetailCategory::Cpu)
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    let categories_rendered: Vec<DetailCategory> = rendered
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.selected_category)
        .collect();
    assert_eq!(
        categories_rendered,
        vec![
            DetailCategory::Cpu,     // initial open
            DetailCategory::Memory,  // Down
            DetailCategory::Gpu,     // Down
            DetailCategory::Memory,  // Up
            DetailCategory::Storage, // Click Storage
            DetailCategory::Cpu,     // Reopen resets to CPU
        ]
    );
}

#[test]
fn notify_inventory_redraws_only_while_open_and_unpaused_and_silently_updates_when_closed() {
    let (backend, rendered) = ContentFakeBackend::new();
    let tx = backend.sender();
    let snapshot_slot = MutableSlot::new(None);
    let inv_slot = MutableSlot::new(InventoryState::Loading);
    let inv_slot_writer = Arc::clone(&inv_slot);

    let mut worker = None;
    let res =
        run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            snapshot_slot,
            inv_slot,
            |handle| {
                let h = handle.clone();
                worker =
                    Some(thread::spawn(move || {
                        // 1. Closed: notify_inventory updates latest_inventory WITHOUT any detail redraw.
                        let mut inv_v1 = sample_full_inventory();
                        inv_v1.cpu.name = Some("CPU-V1".into());
                        inv_slot_writer.set(InventoryState::Ready(inv_v1.clone()));
                        h.notify_inventory();

                        // Synchronize with UI thread via inspect.
                        assert!(!inspect_host(&tx, |c| c.is_detail_open()));

                        // 2. Open Detail View -> immediately renders CPU-V1 (proving closed wakeup stored it).
                        tx.send(HostCmd::Menu(MenuCommand::OpenDetailView)).unwrap();
                        let open_cpu_val = inspect_host(&tx, |c| {
                            c.detail_scene().unwrap().layout.items.iter().find_map(
                                |item| match item {
                                    DetailLayoutItem::KeyValue(r) if r.key == "型号" => {
                                        Some(r.value.clone())
                                    }
                                    _ => None,
                                },
                            )
                        });
                        assert_eq!(open_cpu_val.as_deref(), Some("CPU-V1"));

                        // 3. Open & unpaused: notify_inventory with updated CPU triggers redraw.
                        let mut inv_v2 = inv_v1.clone();
                        inv_v2.cpu.name = Some("CPU-V2".into());
                        inv_slot_writer.set(InventoryState::Ready(inv_v2.clone()));
                        h.notify_inventory();

                        let v2_cpu_val = inspect_host(&tx, |c| {
                            c.detail_scene().unwrap().layout.items.iter().find_map(
                                |item| match item {
                                    DetailLayoutItem::KeyValue(r) if r.key == "型号" => {
                                        Some(r.value.clone())
                                    }
                                    _ => None,
                                },
                            )
                        });
                        assert_eq!(v2_cpu_val.as_deref(), Some("CPU-V2"));

                        // 4. Open & Render Paused: notify_inventory updates scene in memory but does NOT redraw.
                        tx.send(HostCmd::SessionLock { locked: true }).unwrap();
                        let mut inv_v3 = inv_v2;
                        inv_v3.cpu.name = Some("CPU-V3".into());
                        inv_slot_writer.set(InventoryState::Ready(inv_v3));
                        h.notify_inventory();
                        assert!(inspect_host(&tx, |c| c.is_render_paused()));

                        // 5. Unlock (exit Render Pause) -> renders CPU-V3 once.
                        tx.send(HostCmd::SessionLock { locked: false }).unwrap();
                        assert!(!inspect_host(&tx, |c| c.is_render_paused()));

                        h.request_exit();
                    }));
            },
            |_| {},
        );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    let cpu_models_rendered: Vec<String> = rendered
        .lock()
        .unwrap()
        .iter()
        .map(|scene| {
            scene
                .layout
                .items
                .iter()
                .find_map(|item| match item {
                    DetailLayoutItem::KeyValue(r) if r.key == "型号" => Some(r.value.clone()),
                    _ => None,
                })
                .unwrap_or_default()
        })
        .collect();

    assert_eq!(
        cpu_models_rendered,
        vec![
            "CPU-V1".to_owned(), // initial open (closed wakeup did NOT render)
            "CPU-V2".to_owned(), // live notify_inventory while open
            "CPU-V3".to_owned(), // rendered on Render Pause exit (not during pause)
        ]
    );
}
