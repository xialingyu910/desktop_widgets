#![cfg(feature = "test-support")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, DiskMetrics, GpuMetrics, InventoryState, MemoryMetrics,
    MetricSnapshot, MetricValue, MetricVisibility, NetworkMetrics, UiEvent, WindowLayer,
};
use desktop_ui::test_support::{
    COMPACT_CARD_WIDTH_DIP, CompactHitZone, CompactScene, HostBackend, HostController,
    IoPillContent, IoPillKind, PixelRect, RenderError, RingKind, UNAVAILABLE_DASH, WakeupMessage,
    WakeupPoster, WindowInfo, compute_compact_layout, dispatch_wakeup, format_frequency_ghz,
    format_memory_gb, format_percent, format_temperature_celsius, format_throughput_bytes_per_sec,
    format_vram_gb, run_host_with_backend, sanitize_percent_fraction, unavailable_reason,
};
use desktop_ui::{StateReadSlot, UiError};

// ---------------------------------------------------------------------------
// Slice 1: Pure formatting rules (`format.rs`)
// ---------------------------------------------------------------------------

#[test]
fn throughput_uses_1024_base_caps_at_mb_per_sec_and_formats_precision() {
    assert_eq!(format_throughput_bytes_per_sec(0), "0 B/s");
    assert_eq!(format_throughput_bytes_per_sec(5), "5 B/s");
    assert_eq!(format_throughput_bytes_per_sec(512), "512 B/s");
    assert_eq!(format_throughput_bytes_per_sec(1023), "1023 B/s");

    // 1024 B/s -> 1.0 KB/s (< 10 keeps 1 decimal)
    assert_eq!(format_throughput_bytes_per_sec(1024), "1.0 KB/s");
    assert_eq!(format_throughput_bytes_per_sec(3_584), "3.5 KB/s");
    // 9.96 KB/s rounds to 10 -> integer, never "10.0 KB/s"
    assert_eq!(format_throughput_bytes_per_sec(10_199), "10 KB/s");
    assert_eq!(format_throughput_bytes_per_sec(10 * 1024), "10 KB/s");
    assert_eq!(format_throughput_bytes_per_sec(512 * 1024), "512 KB/s");
    assert_eq!(format_throughput_bytes_per_sec(1023 * 1024), "1023 KB/s");
    // 1023.999 KB/s rounds to 1024 KB/s -> promotes cleanly to 1.0 MB/s
    assert_eq!(format_throughput_bytes_per_sec(1024 * 1024 - 1), "1.0 MB/s");

    // MB/s: < 10 keeps 1 decimal, >= 10 integer, capped at MB/s (never GB/s)
    assert_eq!(format_throughput_bytes_per_sec(1024 * 1024), "1.0 MB/s");
    assert_eq!(format_throughput_bytes_per_sec(3_565_158), "3.4 MB/s");
    assert_eq!(
        format_throughput_bytes_per_sec(10_443_817), // ~9.96 MiB/s -> 10 MB/s
        "10 MB/s"
    );
    assert_eq!(format_throughput_bytes_per_sec(18 * 1024 * 1024), "18 MB/s");
    assert_eq!(
        format_throughput_bytes_per_sec(1250 * 1024 * 1024),
        "1250 MB/s"
    );
    let large = format_throughput_bytes_per_sec(10_240 * 1024 * 1024);
    assert_eq!(large, "10240 MB/s");
    assert!(!large.contains("GB/s"));
}

#[test]
fn memory_formats_as_used_tenths_slash_total_gb() {
    const GIB: u64 = 1024 * 1024 * 1024;
    let used_14_2 = (14.2 * GIB as f64).round() as u64;
    assert_eq!(format_memory_gb(used_14_2, 32 * GIB), "14.2 / 32 GB");

    let total_15_8 = (15.8 * GIB as f64).round() as u64;
    assert_eq!(format_memory_gb(used_14_2, total_15_8), "14.2 / 15.8 GB");

    assert_eq!(format_memory_gb(0, 16 * GIB), "0.0 / 16 GB");
}

#[test]
fn percentage_formats_integer_clamped_and_sanitizes_non_finite() {
    assert_eq!(format_percent(0.0), "0%");
    assert_eq!(format_percent(42.4), "42%");
    assert_eq!(format_percent(42.6), "43%");
    assert_eq!(format_percent(100.0), "100%");
    assert_eq!(format_percent(135.0), "100%");
    assert_eq!(format_percent(-10.0), "0%");
    assert_eq!(format_percent(f32::NAN), "0%");
    assert_eq!(format_percent(f32::INFINITY), "0%");
    assert_eq!(format_percent(f32::NEG_INFINITY), "0%");

    assert!((sanitize_percent_fraction(50.0) - 0.5).abs() < 1e-6);
    assert_eq!(sanitize_percent_fraction(f32::NAN), 0.0);
    assert_eq!(sanitize_percent_fraction(150.0), 1.0);
    assert_eq!(sanitize_percent_fraction(-5.0), 0.0);
}

#[test]
fn secondary_metrics_hide_silently_when_unavailable_and_never_return_na() {
    const GIB: u64 = 1024 * 1024 * 1024;

    assert_eq!(
        format_frequency_ghz(&MetricValue::Available(4.2)),
        Some("4.2 GHz".to_owned())
    );
    assert_eq!(format_frequency_ghz(&MetricValue::Unsupported), None);
    assert_eq!(
        format_frequency_ghz(&MetricValue::PermissionRestricted),
        None
    );
    assert_eq!(
        format_frequency_ghz(&MetricValue::Available(f32::NAN)),
        None
    );

    assert_eq!(
        format_temperature_celsius(&MetricValue::Available(62.4)),
        Some("62°C".to_owned())
    );
    assert_eq!(format_temperature_celsius(&MetricValue::Unsupported), None);
    assert_eq!(
        format_temperature_celsius(&MetricValue::PermissionRestricted),
        None
    );
    assert_eq!(
        format_temperature_celsius(&MetricValue::Available(f32::INFINITY)),
        None
    );

    assert_eq!(
        format_vram_gb(
            &MetricValue::Available((4.2 * GIB as f64).round() as u64),
            &MetricValue::Available(12 * GIB),
        ),
        Some("4.2 / 12 GB".to_owned())
    );
    assert_eq!(
        format_vram_gb(&MetricValue::Unsupported, &MetricValue::Available(12 * GIB)),
        None
    );
    assert_eq!(
        format_vram_gb(
            &MetricValue::Available(4 * GIB),
            &MetricValue::PermissionRestricted,
        ),
        None
    );
    assert_eq!(
        format_vram_gb(&MetricValue::Available(0), &MetricValue::Available(0)),
        None
    );
}

#[test]
fn primary_unavailability_uses_em_dash_and_localized_reasons() {
    assert_eq!(UNAVAILABLE_DASH, "—");
    assert_eq!(unavailable_reason(&MetricValue::Available(1u32)), None);
    assert_eq!(
        unavailable_reason(&MetricValue::<u32>::Unsupported),
        Some("不支持")
    );
    assert_eq!(
        unavailable_reason(&MetricValue::<u32>::PermissionRestricted),
        Some("无权限")
    );
}

// ---------------------------------------------------------------------------
// Slice 2: Compact View pure layout engine (`compact_layout.rs`)
// ---------------------------------------------------------------------------

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

fn full_snapshot() -> MetricSnapshot {
    MetricSnapshot {
        cpu: MetricValue::Available(CpuMetrics {
            usage_percent: 38.4,
            frequency_ghz: MetricValue::Available(4.2),
        }),
        memory: MetricValue::Available(MemoryMetrics {
            usage_percent: 44.5,
            used_bytes: (14.2 * GIB as f64).round() as u64,
            total_bytes: 32 * GIB,
        }),
        gpu: MetricValue::Available(GpuMetrics {
            active_gpu_id: Some("gpu-0".into()),
            active_gpu_name: Some("RTX 4070".into()),
            usage_percent: MetricValue::Available(61.2),
            vram_used_bytes: MetricValue::Available((4.2 * GIB as f64).round() as u64),
            vram_total_bytes: MetricValue::Available(12 * GIB),
            temperature_celsius: MetricValue::Available(62.0),
        }),
        disk: MetricValue::Available(DiskMetrics {
            read_bytes_per_sec: 18 * MIB,
            write_bytes_per_sec: (3.4 * MIB as f64).round() as u64,
        }),
        network: MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1250 * MIB,
            upload_bytes_per_sec: 512 * 1024,
        }),
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    }
}

#[test]
fn ring_columns_divide_content_width_equally_for_1_2_and_3_visible_categories() {
    let snap = full_snapshot();

    // 3 visible ring categories -> 3 equal columns
    let cfg3 = AppConfig::default();
    let layout3 = compute_compact_layout(&cfg3, Some(&snap), false);
    assert!((layout3.card_width_dip - COMPACT_CARD_WIDTH_DIP).abs() < 1e-3);
    assert_eq!(layout3.rings.len(), 3);
    assert_eq!(layout3.rings[0].kind, RingKind::Cpu);
    assert_eq!(layout3.rings[1].kind, RingKind::Memory);
    assert_eq!(layout3.rings[2].kind, RingKind::Gpu);
    let w3 = layout3.rings[0].tile_rect.width;
    for tile in &layout3.rings {
        assert!((tile.tile_rect.width - w3).abs() < 1e-3);
        assert!((tile.tile_rect.y - layout3.rings[0].tile_rect.y).abs() < 1e-3);
    }
    assert!(layout3.rings[0].tile_rect.right() < layout3.rings[1].tile_rect.x);
    assert!(layout3.rings[1].tile_rect.right() < layout3.rings[2].tile_rect.x);

    // 2 visible ring categories -> 2 equal columns spanning the same total content width
    let mut cfg2 = AppConfig::default();
    cfg2.visible_metrics.gpu = false;
    let layout2 = compute_compact_layout(&cfg2, Some(&snap), false);
    assert_eq!(layout2.rings.len(), 2);
    assert_eq!(layout2.rings[0].kind, RingKind::Cpu);
    assert_eq!(layout2.rings[1].kind, RingKind::Memory);
    assert!((layout2.rings[0].tile_rect.width - layout2.rings[1].tile_rect.width).abs() < 1e-3);
    assert!(layout2.rings[0].tile_rect.width > w3);
    assert!((layout2.rings[1].tile_rect.right() - layout3.rings[2].tile_rect.right()).abs() < 1e-3);

    // 1 visible ring category -> 1 full-width column
    let mut cfg1 = AppConfig::default();
    cfg1.visible_metrics.memory = false;
    cfg1.visible_metrics.gpu = false;
    let layout1 = compute_compact_layout(&cfg1, Some(&snap), false);
    assert_eq!(layout1.rings.len(), 1);
    assert_eq!(layout1.rings[0].kind, RingKind::Cpu);
    assert!((layout1.rings[0].tile_rect.right() - layout3.rings[2].tile_rect.right()).abs() < 1e-3);
    assert!((layout1.rings[0].tile_rect.x - layout3.rings[0].tile_rect.x).abs() < 1e-3);

    // 0 visible ring categories -> ring section omitted and height shrinks
    let mut cfg0 = AppConfig::default();
    cfg0.visible_metrics.cpu = false;
    cfg0.visible_metrics.memory = false;
    cfg0.visible_metrics.gpu = false;
    let layout0 = compute_compact_layout(&cfg0, Some(&snap), false);
    assert!(layout0.rings.is_empty());
    assert!(layout0.card_height_dip < layout1.card_height_dip);
}

#[test]
fn io_pills_layout_side_by_side_when_both_visible_and_full_width_when_one_visible() {
    let snap = full_snapshot();

    // Both Disk and Network visible -> side-by-side 2 equal columns
    let cfg_both = AppConfig::default();
    let both = compute_compact_layout(&cfg_both, Some(&snap), false);
    assert_eq!(both.io_pills.len(), 2);
    assert_eq!(both.io_pills[0].kind, IoPillKind::Disk);
    assert_eq!(both.io_pills[1].kind, IoPillKind::Network);
    assert!(!both.io_pills[0].is_full_width);
    assert!(!both.io_pills[1].is_full_width);
    assert!((both.io_pills[0].rect.y - both.io_pills[1].rect.y).abs() < 1e-3);
    assert!((both.io_pills[0].rect.width - both.io_pills[1].rect.width).abs() < 1e-3);
    assert!(both.io_pills[0].rect.right() < both.io_pills[1].rect.x);
    assert_eq!(
        both.io_pills[0].content,
        IoPillContent::Rates {
            first_prefix: "R",
            first_value: "18 MB/s".into(),
            second_prefix: "W",
            second_value: "3.4 MB/s".into(),
        }
    );
    assert_eq!(
        both.io_pills[1].content,
        IoPillContent::Rates {
            first_prefix: "↓",
            first_value: "1250 MB/s".into(),
            second_prefix: "↑",
            second_value: "512 KB/s".into(),
        }
    );

    // Only Disk visible -> single full-width pill
    let mut cfg_disk = AppConfig::default();
    cfg_disk.visible_metrics.network = false;
    let disk_only = compute_compact_layout(&cfg_disk, Some(&snap), false);
    assert_eq!(disk_only.io_pills.len(), 1);
    assert_eq!(disk_only.io_pills[0].kind, IoPillKind::Disk);
    assert!(disk_only.io_pills[0].is_full_width);
    assert!((disk_only.io_pills[0].rect.x - both.io_pills[0].rect.x).abs() < 1e-3);
    assert!((disk_only.io_pills[0].rect.right() - both.io_pills[1].rect.right()).abs() < 1e-3);

    // Only Network visible -> single full-width pill
    let mut cfg_net = AppConfig::default();
    cfg_net.visible_metrics.disk = false;
    let net_only = compute_compact_layout(&cfg_net, Some(&snap), false);
    assert_eq!(net_only.io_pills.len(), 1);
    assert_eq!(net_only.io_pills[0].kind, IoPillKind::Network);
    assert!(net_only.io_pills[0].is_full_width);
    assert!((net_only.io_pills[0].rect.width - disk_only.io_pills[0].rect.width).abs() < 1e-3);

    // Neither visible -> IO section omitted and card height collapses
    let mut cfg_none = AppConfig::default();
    cfg_none.visible_metrics.disk = false;
    cfg_none.visible_metrics.network = false;
    let no_io = compute_compact_layout(&cfg_none, Some(&snap), false);
    assert!(no_io.io_pills.is_empty());
    assert!(no_io.card_height_dip < disk_only.card_height_dip);
    assert!(disk_only.card_height_dip < both.card_height_dip);
}

#[test]
fn secondary_unavailable_metrics_collapse_without_empty_slots_or_na() {
    let cfg = AppConfig {
        visible_metrics: MetricVisibility {
            cpu: true,
            memory: false,
            gpu: true,
            disk: false,
            network: false,
        },
        ..AppConfig::default()
    };

    let with_all_secondary = full_snapshot();
    let layout_full = compute_compact_layout(&cfg, Some(&with_all_secondary), false);
    assert_eq!(layout_full.rings[0].sub_lines, vec!["4.2 GHz"]);
    assert_eq!(layout_full.rings[1].sub_lines, vec!["4.2 / 12 GB", "62°C"]);

    // Drop GPU temperature -> GPU drops from 2 sub-lines to 1, card height collapses!
    let mut no_temp = full_snapshot();
    if let MetricValue::Available(ref mut gpu) = no_temp.gpu {
        gpu.temperature_celsius = MetricValue::Unsupported;
    }
    let layout_no_temp = compute_compact_layout(&cfg, Some(&no_temp), false);
    assert_eq!(layout_no_temp.rings[1].sub_lines, vec!["4.2 / 12 GB"]);
    assert!(layout_no_temp.card_height_dip < layout_full.card_height_dip);

    // Drop GPU VRAM and CPU frequency -> 0 sub-lines across the row, height collapses further!
    let mut no_secondary = no_temp.clone();
    if let MetricValue::Available(ref mut cpu) = no_secondary.cpu {
        cpu.frequency_ghz = MetricValue::PermissionRestricted;
    }
    if let MetricValue::Available(ref mut gpu) = no_secondary.gpu {
        gpu.vram_used_bytes = MetricValue::Unsupported;
        gpu.vram_total_bytes = MetricValue::Unsupported;
    }
    let layout_no_secondary = compute_compact_layout(&cfg, Some(&no_secondary), false);
    assert!(layout_no_secondary.rings[0].sub_lines.is_empty());
    assert!(layout_no_secondary.rings[1].sub_lines.is_empty());
    assert!(layout_no_secondary.card_height_dip < layout_no_temp.card_height_dip);

    for layout in [&layout_full, &layout_no_temp, &layout_no_secondary] {
        for text in layout.all_rendered_texts() {
            assert!(
                !text.contains("N/A"),
                "layout must never contain N/A, found: {text}"
            );
        }
    }
}

#[test]
fn primary_unavailable_categories_show_em_dash_and_localized_reason() {
    let snap = MetricSnapshot {
        cpu: MetricValue::PermissionRestricted,
        memory: MetricValue::Unsupported,
        gpu: MetricValue::Available(GpuMetrics {
            active_gpu_id: None,
            active_gpu_name: None,
            usage_percent: MetricValue::Unsupported,
            vram_used_bytes: MetricValue::Unsupported,
            vram_total_bytes: MetricValue::Unsupported,
            temperature_celsius: MetricValue::Unsupported,
        }),
        disk: MetricValue::PermissionRestricted,
        network: MetricValue::Unsupported,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    };

    let layout = compute_compact_layout(&AppConfig::default(), Some(&snap), false);

    assert_eq!(layout.rings[0].primary_text, UNAVAILABLE_DASH);
    assert_eq!(layout.rings[0].progress, None);
    assert_eq!(layout.rings[0].sub_lines, vec!["无权限"]);

    assert_eq!(layout.rings[1].primary_text, UNAVAILABLE_DASH);
    assert_eq!(layout.rings[1].progress, None);
    assert_eq!(layout.rings[1].sub_lines, vec!["不支持"]);

    assert_eq!(layout.rings[2].primary_text, UNAVAILABLE_DASH);
    assert_eq!(layout.rings[2].progress, None);
    assert_eq!(layout.rings[2].sub_lines, vec!["不支持"]);

    assert_eq!(
        layout.io_pills[0].content,
        IoPillContent::Unavailable {
            primary: UNAVAILABLE_DASH,
            reason: Some("无权限"),
        }
    );
    assert_eq!(
        layout.io_pills[1].content,
        IoPillContent::Unavailable {
            primary: UNAVAILABLE_DASH,
            reason: Some("不支持"),
        }
    );

    for text in layout.all_rendered_texts() {
        assert!(!text.contains("N/A"), "unexpected N/A in {text}");
    }
}

#[test]
fn none_snapshot_renders_skeleton_immediately_with_em_dash_and_no_error_reasons() {
    let layout = compute_compact_layout(&AppConfig::default(), None, false);

    assert_eq!(layout.rings.len(), 3);
    for tile in &layout.rings {
        assert_eq!(tile.primary_text, UNAVAILABLE_DASH);
        assert_eq!(tile.progress, None);
        assert!(tile.sub_lines.is_empty());
    }

    assert_eq!(layout.io_pills.len(), 2);
    for pill in &layout.io_pills {
        assert_eq!(
            pill.content,
            IoPillContent::Unavailable {
                primary: UNAVAILABLE_DASH,
                reason: None,
            }
        );
    }

    for text in layout.all_rendered_texts() {
        assert!(!text.contains("N/A"));
    }
}

#[test]
fn footer_badges_reflect_window_state_independently_and_detail_button_hit_tests() {
    // Desktop, unlocked, not click-through
    let cfg_default = AppConfig::default();
    let l1 = compute_compact_layout(&cfg_default, None, false);
    assert_eq!(l1.footer.badges.len(), 1);
    assert_eq!(l1.footer.badges[0].label, "贴桌面");
    assert!(!l1.footer.badges[0].is_warning);
    assert_eq!(l1.footer.detail_button.label, "详细 ↗");

    // AlwaysOnTop + locked + click-through (badges remain non-overlapping with detail button)
    let cfg_all = AppConfig {
        window_layer: WindowLayer::AlwaysOnTop,
        locked: true,
        click_through: true,
        ..AppConfig::default()
    };
    let l2 = compute_compact_layout(&cfg_all, None, true);
    assert_eq!(l2.footer.badges.len(), 3);
    assert_eq!(l2.footer.badges[0].label, "置顶");
    assert!(!l2.footer.badges[0].is_warning);
    assert_eq!(l2.footer.badges[1].label, "锁定");
    assert!(!l2.footer.badges[1].is_warning);
    assert_eq!(l2.footer.badges[2].label, "穿透");
    assert!(l2.footer.badges[2].is_warning);
    assert!(
        l2.footer.badges[2].rect.right() < l2.footer.detail_button.rect.x,
        "footer badges must not overlap detail button"
    );

    // Click-through suspended (effective_click_through = false even when config.click_through = true)
    let l3 = compute_compact_layout(&cfg_all, None, false);
    assert_eq!(l3.footer.badges.len(), 2);
    assert!(l3.footer.badges.iter().all(|b| b.label != "穿透"));

    // Hit testing on detail button vs card body vs outside
    let btn = l2.footer.detail_button.rect;
    assert_eq!(
        l2.hit_test(btn.x + btn.width * 0.5, btn.y + btn.height * 0.5),
        CompactHitZone::DetailButton
    );
    assert_eq!(l2.hit_test(20.0, 20.0), CompactHitZone::CardBody);
    assert_eq!(l2.hit_test(-1.0, 10.0), CompactHitZone::Outside);
    assert_eq!(
        l2.hit_test(10.0, l2.card_height_dip + 1.0),
        CompactHitZone::Outside
    );
}

// ---------------------------------------------------------------------------
// Slice 3: Host scene integration, unchanged-snapshot redraw skip, resize, detail hook
// ---------------------------------------------------------------------------

struct TestSlot<T> {
    value: Mutex<T>,
    reads: AtomicUsize,
}

impl<T: Clone> TestSlot<T> {
    fn new(initial: T) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(initial),
            reads: AtomicUsize::new(0),
        })
    }

    fn set(&self, next: T) {
        *self.value.lock().unwrap() = next;
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for TestSlot<T> {
    fn read_latest(&self) -> T {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.value.lock().unwrap().clone()
    }
}

struct TestPoster {
    tx: Mutex<mpsc::Sender<WakeupMessage>>,
}

impl WakeupPoster for TestPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(msg);
    }

    fn cleanup_tray_best_effort(&self) {}
}

#[derive(Clone, Default)]
struct RecordingLog {
    scenes: Arc<Mutex<Vec<CompactScene>>>,
    resizes: Arc<Mutex<Vec<(f32, f32)>>>,
    detail_clicks_observed: Arc<AtomicUsize>,
}

struct RecordingBackend {
    log: RecordingLog,
    rx: mpsc::Receiver<WakeupMessage>,
    poster: Arc<TestPoster>,
    click_detail_once: bool,
}

impl RecordingBackend {
    fn new() -> (Self, RecordingLog) {
        let (tx, rx) = mpsc::channel();
        let log = RecordingLog::default();
        let poster = Arc::new(TestPoster { tx: Mutex::new(tx) });
        (
            Self {
                log: log.clone(),
                rx,
                poster,
                click_detail_once: false,
            },
            log,
        )
    }
}

impl HostBackend for RecordingBackend {
    fn init_windows(&mut self, config: &AppConfig) -> Result<WindowInfo, UiError> {
        let initial_layout = compute_compact_layout(config, None, config.click_through);
        Ok(WindowInfo {
            placement: PixelRect {
                x: 1616,
                y: 16,
                width: COMPACT_CARD_WIDTH_DIP as i32,
                height: initial_layout.card_height_dip.round() as i32,
            },
            dpi: 96,
        })
    }

    fn init_renderer(&mut self, _window: &WindowInfo) -> Result<(), UiError> {
        Ok(())
    }

    fn sync_window_size(&mut self, width_dip: f32, height_dip: f32) -> Result<(), RenderError> {
        self.log
            .resizes
            .lock()
            .unwrap()
            .push((width_dip, height_dip));
        Ok(())
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
        self.log.scenes.lock().unwrap().push(scene.clone());
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {}

    fn system_is_light_theme(&self) -> bool {
        false
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        if self.click_detail_once {
            let btn = controller.scene().layout.footer.detail_button.rect;
            if controller.handle_compact_click(btn.x + btn.width * 0.5, btn.y + btn.height * 0.5) {
                self.log
                    .detail_clicks_observed
                    .fetch_add(1, Ordering::SeqCst);
            }
            // Clicking outside button must return false.
            assert!(!controller.handle_compact_click(20.0, 20.0));
        }

        while let Ok(msg) = self.rx.recv_timeout(Duration::from_secs(2)) {
            if dispatch_wakeup(self, controller, msg) {
                break;
            }
        }
    }

    fn destroy_renderer(&mut self) {}

    fn destroy_windows(&mut self) {}
}

#[test]
fn host_renders_skeleton_first_updates_on_change_skips_unchanged_and_resizes() {
    let (mut backend, log) = RecordingBackend::new();
    backend.click_detail_once = true;

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let events: Arc<Mutex<Vec<UiEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);

    let snap_bg = Arc::clone(&snap_slot);
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1) Notify while snapshot is STILL None -> unchanged, must skip redraw!
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                // 2) Publish full snapshot -> changed, must redraw and sync larger height!
                let snap1 = full_snapshot();
                snap_bg.set(Some(snap1.clone()));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                // 3) Notify again with IDENTICAL snapshot -> must skip redraw!
                snap_bg.set(Some(snap1.clone()));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                // 4) Publish a distinct CPU percentage -> must redraw!
                let mut snap2 = snap1;
                if let MetricValue::Available(ref mut cpu) = snap2.cpu {
                    cpu.usage_percent = 77.0;
                }
                snap_bg.set(Some(snap2));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                h.request_exit();
            }));
        },
        move |ev| {
            events_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // 1 initial read + 4 wakeup reads = 5 reads total.
    assert_eq!(snap_slot.reads(), 5);

    // Only 3 rendered frames: initial skeleton (1), snap1 (2), snap2 (3).
    // Both unchanged notifications produced 0 redundant frames!
    let scenes = log.scenes.lock().unwrap();
    assert_eq!(scenes.len(), 3, "unchanged snapshots must skip redraw");
    assert_eq!(scenes[0].layout.rings[0].primary_text, UNAVAILABLE_DASH);
    assert_eq!(scenes[1].layout.rings[0].primary_text, "38%");
    assert_eq!(scenes[2].layout.rings[0].primary_text, "77%");

    // Card height grew when moving from skeleton (0 sub-lines) to full_snapshot (2 sub-lines).
    assert!(scenes[1].height_dip > scenes[0].height_dip);
    assert!((scenes[1].height_dip - scenes[1].layout.card_height_dip).abs() < 1e-3);

    // sync_window_size was called with the updated height before rendering snap1.
    let resizes = log.resizes.lock().unwrap();
    assert!(
        resizes
            .iter()
            .any(|&(_, h)| (h - scenes[1].height_dip).abs() < 1e-3),
        "expected sync_window_size for updated height, got {resizes:?}"
    );

    // Part 1 detail button click hit cleanly and emitted no spurious UiEvent.
    assert_eq!(log.detail_clicks_observed.load(Ordering::SeqCst), 1);
    assert!(events.lock().unwrap().is_empty());
}

#[test]
fn host_skips_redraw_when_only_hidden_metric_changes() {
    let (backend, log) = RecordingBackend::new();

    let mut cfg = AppConfig::default();
    cfg.visible_metrics.disk = false;
    cfg.visible_metrics.network = false;

    let initial = full_snapshot();
    let snap_slot = TestSlot::new(Some(initial.clone()));
    let inv_slot = TestSlot::new(InventoryState::Loading);

    let snap_bg = Arc::clone(&snap_slot);
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let res = run_host_with_backend(
        backend,
        cfg,
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Mutate only hidden disk + network metrics -> visible scene is identical!
                let mut next = initial;
                next.disk = MetricValue::Available(DiskMetrics {
                    read_bytes_per_sec: 999 * MIB,
                    write_bytes_per_sec: 888 * MIB,
                });
                next.network = MetricValue::Available(NetworkMetrics {
                    download_bytes_per_sec: 777 * MIB,
                    upload_bytes_per_sec: 666 * MIB,
                });
                snap_bg.set(Some(next));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));
                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // Initial frame only; hidden-only update caused 0 redundant frames.
    assert_eq!(log.scenes.lock().unwrap().len(), 1);
}
