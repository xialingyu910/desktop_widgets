#![cfg(feature = "test-support")]

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuInventory, HardwareInventory, InventoryState, LogicalVolumeInfo,
    MemoryInventory, MemoryModuleInfo, MetricSnapshot, StorageInventory,
};
use desktop_ui::test_support::{
    CompactScene, DETAIL_SCROLL_PAGE_RATIO, DETAIL_SCROLL_WHEEL_STEP_DIP,
    DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP, DETAIL_SCROLLBAR_WIDTH_DIP, DetailCategory,
    DetailHitZone, DetailScene, DetailViewModel, HostBackend, HostController, MenuCommand,
    MonitorDescriptor, PixelRect, RenderError, VK_DOWN_CODE, VK_ESCAPE_CODE, VK_NEXT_CODE,
    VK_PRIOR_CODE, VK_UP_CODE, WHEEL_DELTA, WakeupMessage, WakeupPoster, WindowInfo,
    clamp_scroll_offset, compute_detail_layout, compute_detail_layout_with_scroll,
    dispatch_detail_key_down, dispatch_detail_left_click, dispatch_detail_mouse_wheel,
    dispatch_menu_command, dispatch_session_lock, dispatch_wakeup, run_host_with_backend,
    scroll_delta_from_wheel, scroll_page_step,
};
use desktop_ui::{StateReadSlot, UiError};

const GIB: u64 = 1024 * 1024 * 1024;

fn compact_cpu_inventory() -> HardwareInventory {
    HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 7 7800X3D".into()),
            manufacturer: Some("AuthenticAMD".into()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            base_clock_mhz: Some(4200),
            architecture: Some("x86_64".into()),
        },
        ..HardwareInventory::default()
    }
}

fn overflow_memory_inventory(module_count: usize) -> HardwareInventory {
    let modules = (0..module_count)
        .map(|i| MemoryModuleInfo {
            slot: Some(format!("DIMM_{}", i + 1)),
            manufacturer: Some("SK Hynix".into()),
            part_number: Some(format!("PART-{i:03}")),
            capacity_bytes: Some(16 * GIB),
            speed_mhz: Some(6000),
            memory_type: Some("DDR5".into()),
        })
        .collect();
    HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 9 9950X".into()),
            ..CpuInventory::default()
        },
        memory: MemoryInventory {
            total_bytes: Some(module_count as u64 * 16 * GIB),
            modules,
        },
        ..HardwareInventory::default()
    }
}

fn overflow_volumes_inventory(volume_count: usize) -> HardwareInventory {
    let volumes = (0..volume_count)
        .map(|i| LogicalVolumeInfo {
            mount_point: format!("{}:\\", (b'C' + (i as u8 % 20)) as char),
            label: Some(format!("卷 {}", i + 1)),
            file_system: Some("NTFS".into()),
            total_bytes: 500 * GIB,
            free_bytes: 200 * GIB,
        })
        .collect();
    HardwareInventory {
        storage: StorageInventory {
            disks: Vec::new(),
            volumes,
        },
        ..HardwareInventory::default()
    }
}

#[test]
fn non_overflow_category_has_zero_max_scroll_and_no_scrollbar() {
    let inv = compact_cpu_inventory();
    let model = DetailViewModel::from_state(&InventoryState::Ready(inv), None);

    let layout = compute_detail_layout(&model, DetailCategory::Cpu);
    assert_eq!(layout.max_scroll_dip, 0.0);
    assert_eq!(layout.scroll_offset_dip, 0.0);
    assert!(layout.scrollbar.is_none());

    // Even if a caller passes a positive, negative, or non-finite offset, it clamps to 0.0.
    for requested in [120.0, -50.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let scrolled = compute_detail_layout_with_scroll(&model, DetailCategory::Cpu, requested);
        assert_eq!(scrolled.max_scroll_dip, 0.0);
        assert_eq!(scrolled.scroll_offset_dip, 0.0);
        assert!(scrolled.scrollbar.is_none());
    }

    // Whole-page Loading and Error placeholders never overflow.
    let loading = DetailViewModel::from_state(&InventoryState::Loading, None);
    let loading_layout = compute_detail_layout_with_scroll(&loading, DetailCategory::Cpu, 100.0);
    assert_eq!(loading_layout.max_scroll_dip, 0.0);
    assert_eq!(loading_layout.scroll_offset_dip, 0.0);
    assert!(loading_layout.scrollbar.is_none());

    let error = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: None,
            reason: "WMI timeout".into(),
        },
        None,
    );
    let error_layout = compute_detail_layout_with_scroll(&error, DetailCategory::Cpu, 100.0);
    assert_eq!(error_layout.max_scroll_dip, 0.0);
    assert_eq!(error_layout.scroll_offset_dip, 0.0);
    assert!(error_layout.scrollbar.is_none());
}

#[test]
fn overflow_categories_compute_max_scroll_and_clamp_extreme_and_non_finite_offsets() {
    let mem_inv = overflow_memory_inventory(16);
    let mem_model = DetailViewModel::from_state(&InventoryState::Ready(mem_inv), None);
    let base = compute_detail_layout_with_scroll(&mem_model, DetailCategory::Memory, 0.0);

    let expected_max = base.content_height_dip - base.content_viewport_rect.height;
    assert!(
        expected_max > 0.0,
        "16 memory modules must overflow viewport"
    );
    assert!((base.max_scroll_dip - expected_max).abs() < 1e-4);
    assert_eq!(base.scroll_offset_dip, 0.0);
    assert!(base.scrollbar.is_some());

    // Negative clamps to 0.0.
    let neg = compute_detail_layout_with_scroll(&mem_model, DetailCategory::Memory, -999.0);
    assert_eq!(neg.scroll_offset_dip, 0.0);

    // Beyond max clamps to exact max_scroll_dip.
    let over = compute_detail_layout_with_scroll(&mem_model, DetailCategory::Memory, 99_999.0);
    assert_eq!(over.scroll_offset_dip, base.max_scroll_dip);

    // Non-finite inputs (NaN / +inf / -inf) fall back safely to 0.0.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let layout = compute_detail_layout_with_scroll(&mem_model, DetailCategory::Memory, bad);
        assert_eq!(layout.scroll_offset_dip, 0.0);
        assert_eq!(clamp_scroll_offset(bad, base.max_scroll_dip), 0.0);
    }

    // Multiple logical volumes also overflow and increase max_scroll when banners shrink viewport.
    let mut vol_inv = overflow_volumes_inventory(8);
    let no_banner = compute_detail_layout_with_scroll(
        &DetailViewModel::from_state(&InventoryState::Ready(vol_inv.clone()), None),
        DetailCategory::Storage,
        0.0,
    );
    assert!(no_banner.max_scroll_dip > 0.0);
    assert!(no_banner.scrollbar.is_some());

    vol_inv.partial_degradation_note = Some("部分硬件字段不可用".into());
    let one_banner = compute_detail_layout_with_scroll(
        &DetailViewModel::from_state(&InventoryState::Ready(vol_inv.clone()), None),
        DetailCategory::Storage,
        0.0,
    );
    let two_banners = compute_detail_layout_with_scroll(
        &DetailViewModel::from_state(
            &InventoryState::Failed {
                cached: Some(vol_inv),
                reason: "刷新失败".into(),
            },
            None,
        ),
        DetailCategory::Storage,
        0.0,
    );

    assert!(one_banner.content_viewport_rect.height < no_banner.content_viewport_rect.height);
    assert!(two_banners.content_viewport_rect.height < one_banner.content_viewport_rect.height);
    assert!(one_banner.max_scroll_dip > no_banner.max_scroll_dip);
    assert!(two_banners.max_scroll_dip > one_banner.max_scroll_dip);
}

#[test]
fn overlay_scrollbar_thumb_is_proportional_monotonic_and_bounded_inside_track() {
    let inv = overflow_memory_inventory(16);
    let model = DetailViewModel::from_state(&InventoryState::Ready(inv), None);

    let at_top = compute_detail_layout_with_scroll(&model, DetailCategory::Memory, 0.0);
    let max_scroll = at_top.max_scroll_dip;
    assert!(max_scroll > 50.0);

    let at_mid =
        compute_detail_layout_with_scroll(&model, DetailCategory::Memory, max_scroll * 0.5);
    let at_bottom = compute_detail_layout_with_scroll(&model, DetailCategory::Memory, max_scroll);

    let top_sb = at_top.scrollbar.expect("overflow must show scrollbar");
    let mid_sb = at_mid.scrollbar.expect("overflow must show scrollbar");
    let bot_sb = at_bottom.scrollbar.expect("overflow must show scrollbar");

    // Track sits along the right edge inside content_viewport_rect.
    let vp = at_top.content_viewport_rect;
    assert_eq!(top_sb.track_rect.width, DETAIL_SCROLLBAR_WIDTH_DIP);
    assert!(top_sb.track_rect.x > vp.x + vp.width * 0.9);
    assert!(top_sb.track_rect.right() <= vp.right());
    assert!(top_sb.track_rect.y >= vp.y);
    assert!(top_sb.track_rect.bottom() <= vp.bottom());

    // Thumb width matches track width; height is proportional to viewport/content and >= minimum.
    assert_eq!(top_sb.thumb_rect.width, top_sb.track_rect.width);
    let expected_ratio = vp.height / at_top.content_height_dip;
    let expected_thumb_h =
        (top_sb.track_rect.height * expected_ratio).max(DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP);
    assert!((top_sb.thumb_rect.height - expected_thumb_h).abs() < 1e-3);
    assert!(top_sb.thumb_rect.height < top_sb.track_rect.height);

    // Boundary positions: exact track top at 0.0, exact track bottom at max_scroll_dip.
    assert!((top_sb.thumb_rect.y - top_sb.track_rect.y).abs() < 1e-3);
    assert!((bot_sb.thumb_rect.bottom() - bot_sb.track_rect.bottom()).abs() < 1e-3);

    // Strictly moves downward as scroll offset increases.
    assert!(mid_sb.thumb_rect.y > top_sb.thumb_rect.y);
    assert!(bot_sb.thumb_rect.y > mid_sb.thumb_rect.y);

    // Extreme content enforces the minimum thumb height while staying inside the track.
    let huge = overflow_memory_inventory(250);
    let huge_layout = compute_detail_layout_with_scroll(
        &DetailViewModel::from_state(&InventoryState::Ready(huge), None),
        DetailCategory::Memory,
        0.0,
    );
    let huge_sb = huge_layout
        .scrollbar
        .expect("huge overflow must show scrollbar");
    assert!((huge_sb.thumb_rect.height - DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP).abs() < 1e-3);
    assert!(huge_sb.thumb_rect.bottom() <= huge_sb.track_rect.bottom());

    // Scrollbar is non-draggable: hit-testing the thumb classifies as Body (never HeaderDrag).
    let thumb_cx = top_sb.thumb_rect.x + top_sb.thumb_rect.width * 0.5;
    let thumb_cy = top_sb.thumb_rect.y + top_sb.thumb_rect.height * 0.5;
    assert_eq!(at_top.hit_test(thumb_cx, thumb_cy), DetailHitZone::Body);
}

#[test]
fn scroll_step_helpers_handle_wheel_notches_and_page_steps() {
    assert_eq!(WHEEL_DELTA, 120);
    // Win32 WM_MOUSEWHEEL: negative delta scrolls down (+offset), positive scrolls up (-offset).
    assert_eq!(scroll_delta_from_wheel(0), 0.0);
    assert!((scroll_delta_from_wheel(-WHEEL_DELTA) - DETAIL_SCROLL_WHEEL_STEP_DIP).abs() < 1e-4);
    assert!((scroll_delta_from_wheel(WHEEL_DELTA) + DETAIL_SCROLL_WHEEL_STEP_DIP).abs() < 1e-4);
    // High-resolution half notch scales proportionally.
    assert!(
        (scroll_delta_from_wheel(-WHEEL_DELTA / 2) - DETAIL_SCROLL_WHEEL_STEP_DIP * 0.5).abs()
            < 1e-4
    );

    // Page step keeps reading context (~85% of viewport height) and rejects non-positive/NaN.
    let vp_h = 358.0;
    assert!((scroll_page_step(vp_h) - vp_h * DETAIL_SCROLL_PAGE_RATIO).abs() < 1e-4);
    assert_eq!(scroll_page_step(0.0), 0.0);
    assert_eq!(scroll_page_step(-10.0), 0.0);
    assert_eq!(scroll_page_step(f32::NAN), 0.0);
}

struct MemorySlot<T>(Mutex<T>);

impl<T: Clone + Send + Sync> MemorySlot<T> {
    fn new(value: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(value)))
    }

    fn set(&self, value: T) {
        *self.0.lock().unwrap() = value;
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for MemorySlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

enum ScriptEvent {
    Wakeup(WakeupMessage),
    Menu(MenuCommand),
    DetailLeftClick(f32, f32),
    DetailKeyDown(u16),
    DetailMouseWheel(i16),
    SessionLock(bool),
    InjectNextDetailDeviceLost,
    Inspect(Box<dyn FnOnce(&HostController) + Send>),
}

struct ChannelPoster(mpsc::Sender<ScriptEvent>);

impl WakeupPoster for ChannelPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.0.send(ScriptEvent::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

#[derive(Default)]
struct ScrollLog {
    detail_scenes: Vec<DetailScene>,
    compact_renders: usize,
    recreates: usize,
}

struct ScrollFakeBackend {
    rx: mpsc::Receiver<ScriptEvent>,
    poster: Arc<ChannelPoster>,
    log: Arc<Mutex<ScrollLog>>,
    fail_next_detail_device_lost: bool,
}

impl ScrollFakeBackend {
    fn new() -> (Self, mpsc::Sender<ScriptEvent>, Arc<Mutex<ScrollLog>>) {
        let (tx, rx) = mpsc::channel();
        let log = Arc::new(Mutex::new(ScrollLog::default()));
        let backend = Self {
            rx,
            poster: Arc::new(ChannelPoster(tx.clone())),
            log: Arc::clone(&log),
            fail_next_detail_device_lost: false,
        };
        (backend, tx, log)
    }
}

impl HostBackend for ScrollFakeBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        Ok(WindowInfo {
            placement: PixelRect {
                x: 0,
                y: 0,
                width: 288,
                height: 160,
            },
            dpi: 96,
        })
    }

    fn init_renderer(&mut self, _window: &WindowInfo) -> Result<(), UiError> {
        Ok(())
    }

    fn recreate_renderer(&mut self) -> Result<(), UiError> {
        self.log.lock().unwrap().recreates += 1;
        Ok(())
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        vec![MonitorDescriptor {
            device_path: "DISPLAY1".into(),
            work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
            dpi: 96,
            is_primary: true,
        }]
    }

    fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
        self.log.lock().unwrap().compact_renders += 1;
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {}

    fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
        if self.fail_next_detail_device_lost {
            self.fail_next_detail_device_lost = false;
            return Err(RenderError::DeviceLost(
                "simulated detail scroll device lost".into(),
            ));
        }
        self.log.lock().unwrap().detail_scenes.push(scene.clone());
        Ok(())
    }

    fn system_is_light_theme(&self) -> bool {
        false
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        while let Ok(ev) = self.rx.recv_timeout(Duration::from_secs(5)) {
            let quit = match ev {
                ScriptEvent::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                ScriptEvent::Menu(cmd) => dispatch_menu_command(self, controller, cmd),
                ScriptEvent::DetailLeftClick(x, y) => {
                    dispatch_detail_left_click(self, controller, x, y)
                }
                ScriptEvent::DetailKeyDown(vkey) => {
                    dispatch_detail_key_down(self, controller, vkey)
                }
                ScriptEvent::DetailMouseWheel(delta) => {
                    dispatch_detail_mouse_wheel(self, controller, delta)
                }
                ScriptEvent::SessionLock(locked) => dispatch_session_lock(self, controller, locked),
                ScriptEvent::InjectNextDetailDeviceLost => {
                    self.fail_next_detail_device_lost = true;
                    false
                }
                ScriptEvent::Inspect(f) => {
                    f(controller);
                    false
                }
            };
            if quit {
                break;
            }
        }
    }

    fn destroy_renderer(&mut self) {}
    fn destroy_windows(&mut self) {}
}

fn nav_item_center(scene: &DetailScene, cat: DetailCategory) -> (f32, f32) {
    let nav = scene
        .layout
        .nav_items
        .iter()
        .find(|n| n.category == cat)
        .expect("nav item must exist");
    (
        nav.rect.x + nav.rect.width * 0.5,
        nav.rect.y + nav.rect.height * 0.5,
    )
}

#[test]
fn host_non_overflow_scroll_is_noop_with_zero_redundant_renders() {
    let (backend, tx, log) = ScrollFakeBackend::new();
    let snap_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = MemorySlot::new(None);
    let inv_slot = MemorySlot::new(InventoryState::Ready(compact_cpu_inventory()));

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |wakeup| {
            thread::spawn(move || {
                tx.send(ScriptEvent::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                tx.send(ScriptEvent::DetailMouseWheel(-WHEEL_DELTA))
                    .unwrap();
                tx.send(ScriptEvent::DetailMouseWheel(WHEEL_DELTA)).unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_NEXT_CODE)).unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_PRIOR_CODE)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                    let layout = &c.detail_scene().unwrap().layout;
                    assert_eq!(layout.max_scroll_dip, 0.0);
                    assert!(layout.scrollbar.is_none());
                })))
                .unwrap();
                wakeup.request_exit();
            });
        },
        |_| {},
    );
    assert!(res.is_ok());

    // Exactly 1 initial detail render; wheel and PageDown/PageUp triggered 0 redundant renders.
    let guard = log.lock().unwrap();
    assert_eq!(guard.detail_scenes.len(), 1);
    assert_eq!(guard.detail_scenes[0].layout.scroll_offset_dip, 0.0);
}

#[test]
fn host_overflow_wheel_and_page_keys_clamp_skip_redundant_redraws_and_ignore_scrollbar_clicks() {
    let (backend, tx, log) = ScrollFakeBackend::new();
    let snap_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = MemorySlot::new(None);
    let mut inv = overflow_memory_inventory(16);
    inv.storage = overflow_volumes_inventory(8).storage;
    let inv_slot = MemorySlot::new(InventoryState::Ready(inv));

    let observed_max = Arc::new(Mutex::new(0.0f32));
    let observed_max_inner = Arc::clone(&observed_max);
    let log_for_thread = Arc::clone(&log);

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |wakeup| {
            thread::spawn(move || {
                // Open -> defaults to CPU, switch to Memory via Down Arrow.
                tx.send(ScriptEvent::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_DOWN_CODE)).unwrap();

                // At top (0.0), wheel up & PageUp must be no-ops.
                tx.send(ScriptEvent::DetailMouseWheel(WHEEL_DELTA)).unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_PRIOR_CODE)).unwrap();

                let count_after_noop_top = Arc::new(Mutex::new(0usize));
                let count_clone = Arc::clone(&count_after_noop_top);
                let log_ref = Arc::clone(&log_for_thread);
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    assert_eq!(c.detail_selected_category(), Some(DetailCategory::Memory));
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                    let max_s = c.detail_scene().unwrap().layout.max_scroll_dip;
                    assert!(max_s > DETAIL_SCROLL_WHEEL_STEP_DIP * 2.0);
                    *observed_max_inner.lock().unwrap() = max_s;
                    *count_clone.lock().unwrap() = log_ref.lock().unwrap().detail_scenes.len();
                })))
                .unwrap();

                // Scroll down 1 notch -> advances by DETAIL_SCROLL_WHEEL_STEP_DIP.
                tx.send(ScriptEvent::DetailMouseWheel(-WHEEL_DELTA))
                    .unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    let off = c.detail_scroll_offset_dip().unwrap();
                    assert!((off - DETAIL_SCROLL_WHEEL_STEP_DIP).abs() < 1e-3);
                    let sb = c.detail_scene().unwrap().layout.scrollbar.unwrap();
                    assert!(sb.thumb_rect.y > sb.track_rect.y);
                })))
                .unwrap();

                // Clicking directly on the scrollbar thumb must NOT drag or change scroll offset.
                let (coord_tx, coord_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let sb = c.detail_scene().unwrap().layout.scrollbar.unwrap();
                    let _ = coord_tx.send((
                        sb.thumb_rect.x + sb.thumb_rect.width * 0.5,
                        sb.thumb_rect.y + sb.thumb_rect.height * 0.5,
                        c.detail_scroll_offset_dip().unwrap(),
                    ));
                })))
                .unwrap();
                let (sx, sy, off_before_click) = coord_rx.recv().unwrap();
                let renders_before_click = log_for_thread.lock().unwrap().detail_scenes.len();
                tx.send(ScriptEvent::DetailLeftClick(sx, sy)).unwrap();
                let (done_tx, done_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    assert_eq!(c.detail_scroll_offset_dip(), Some(off_before_click));
                    let _ = done_tx.send(());
                })))
                .unwrap();
                done_rx.recv().unwrap();
                assert_eq!(
                    log_for_thread.lock().unwrap().detail_scenes.len(),
                    renders_before_click
                );

                // PageDown advances by ~85% of viewport height (clamped to max_scroll_dip).
                tx.send(ScriptEvent::DetailKeyDown(VK_NEXT_CODE)).unwrap();
                // Extreme wheel down clamps to exact max_scroll_dip.
                tx.send(ScriptEvent::DetailMouseWheel(i16::MIN)).unwrap();
                let (bot_tx, bot_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let layout = &c.detail_scene().unwrap().layout;
                    assert_eq!(c.detail_scroll_offset_dip(), Some(layout.max_scroll_dip));
                    let sb = layout.scrollbar.unwrap();
                    assert!((sb.thumb_rect.bottom() - sb.track_rect.bottom()).abs() < 1e-3);
                    let _ = bot_tx.send(());
                })))
                .unwrap();
                bot_rx.recv().unwrap();

                // At bottom, further wheel down and PageDown must trigger 0 redundant renders.
                let renders_at_bottom = log_for_thread.lock().unwrap().detail_scenes.len();
                tx.send(ScriptEvent::DetailMouseWheel(-WHEEL_DELTA))
                    .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_NEXT_CODE)).unwrap();
                let (bot2_tx, bot2_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |_| {
                    let _ = bot2_tx.send(());
                })))
                .unwrap();
                bot2_rx.recv().unwrap();
                assert_eq!(
                    log_for_thread.lock().unwrap().detail_scenes.len(),
                    renders_at_bottom
                );

                // PageUp scrolls back up; extreme wheel up clamps to exact 0.0.
                tx.send(ScriptEvent::DetailKeyDown(VK_PRIOR_CODE)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    let off = c.detail_scroll_offset_dip().unwrap();
                    let max_s = c.detail_scene().unwrap().layout.max_scroll_dip;
                    assert!(off < max_s);
                })))
                .unwrap();
                tx.send(ScriptEvent::DetailMouseWheel(i16::MAX)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                })))
                .unwrap();

                // Sanity check: top no-op didn't add extra renders beyond open + switch to Memory.
                assert_eq!(*count_after_noop_top.lock().unwrap(), 2);

                wakeup.request_exit();
            });
        },
        |_| {},
    );
    assert!(res.is_ok());
    assert!(*observed_max.lock().unwrap() > 0.0);
}

#[test]
fn host_category_switch_and_reopen_reset_scroll_offset_to_zero() {
    let (backend, tx, _log) = ScrollFakeBackend::new();
    let snap_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = MemorySlot::new(None);
    let mut inv = overflow_memory_inventory(16);
    inv.storage = overflow_volumes_inventory(8).storage;
    let inv_slot = MemorySlot::new(InventoryState::Ready(inv));

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |wakeup| {
            thread::spawn(move || {
                // Open -> switch to Memory (Down Arrow) -> scroll down.
                tx.send(ScriptEvent::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                tx.send(ScriptEvent::DetailMouseWheel(-WHEEL_DELTA * 2))
                    .unwrap();
                let (nav_tx, nav_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    assert!(c.detail_scroll_offset_dip().unwrap() > 0.0);
                    let storage_pt =
                        nav_item_center(c.detail_scene().unwrap(), DetailCategory::Storage);
                    let _ = nav_tx.send(storage_pt);
                })))
                .unwrap();
                let (sx, sy) = nav_rx.recv().unwrap();

                // Click Storage nav item -> scroll resets to 0.0 even though Storage also overflows.
                tx.send(ScriptEvent::DetailLeftClick(sx, sy)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert_eq!(c.detail_selected_category(), Some(DetailCategory::Storage));
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                    assert!(c.detail_scene().unwrap().layout.max_scroll_dip > 0.0);
                })))
                .unwrap();

                // Scroll Storage down, then switch via Up Arrow -> resets to 0.0.
                tx.send(ScriptEvent::DetailKeyDown(VK_NEXT_CODE)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert!(c.detail_scroll_offset_dip().unwrap() > 0.0);
                })))
                .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_UP_CODE)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert_eq!(
                        c.detail_selected_category(),
                        Some(DetailCategory::MotherboardBios)
                    );
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                })))
                .unwrap();

                // Switch back to Storage via Down Arrow, scroll down, close via Esc, reopen -> CPU & 0.0.
                tx.send(ScriptEvent::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_NEXT_CODE)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert!(c.detail_scroll_offset_dip().unwrap() > 0.0);
                })))
                .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_ESCAPE_CODE)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert!(!c.is_detail_open());
                    assert_eq!(c.detail_scroll_offset_dip(), None);
                })))
                .unwrap();

                tx.send(ScriptEvent::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(|c| {
                    assert_eq!(c.detail_selected_category(), Some(DetailCategory::Cpu));
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                })))
                .unwrap();

                wakeup.request_exit();
            });
        },
        |_| {},
    );
    assert!(res.is_ok());
}

#[test]
fn host_shrinking_inventory_clamps_active_scroll_offset_and_hides_scrollbar_when_no_overflow() {
    let (backend, tx, _log) = ScrollFakeBackend::new();
    let snap_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = MemorySlot::new(None);
    let mut initial_inv = overflow_memory_inventory(20);
    initial_inv.partial_degradation_note = Some("部分硬件字段不可用".into());
    let inv_slot = MemorySlot::new(InventoryState::Failed {
        cached: Some(initial_inv),
        reason: "刷新超时".into(),
    });
    let inv_slot_bg = Arc::clone(&inv_slot);

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |wakeup| {
            thread::spawn(move || {
                // Open -> switch to Memory -> scroll to very bottom (with 2 banners active).
                tx.send(ScriptEvent::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                tx.send(ScriptEvent::DetailMouseWheel(i16::MIN)).unwrap();

                let (max_tx, max_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let layout = &c.detail_scene().unwrap().layout;
                    assert_eq!(layout.banners.len(), 2);
                    assert_eq!(c.detail_scroll_offset_dip(), Some(layout.max_scroll_dip));
                    let _ = max_tx.send(layout.max_scroll_dip);
                })))
                .unwrap();
                let max_with_banners = max_rx.recv().unwrap();

                // Clearing both banners enlarges viewport -> shrinks max_scroll_dip -> clamps offset.
                inv_slot_bg.set(InventoryState::Ready(overflow_memory_inventory(20)));
                wakeup.notify_inventory();
                let (nb_tx, nb_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let layout = &c.detail_scene().unwrap().layout;
                    assert!(layout.banners.is_empty());
                    assert!(layout.max_scroll_dip < max_with_banners);
                    assert_eq!(c.detail_scroll_offset_dip(), Some(layout.max_scroll_dip));
                    let _ = nb_tx.send(layout.max_scroll_dip);
                })))
                .unwrap();
                let max_20 = nb_rx.recv().unwrap();

                // Shrink to 12 modules (still overflows, smaller max_scroll_dip) -> offset clamps down.
                inv_slot_bg.set(InventoryState::Ready(overflow_memory_inventory(12)));
                wakeup.notify_inventory();
                let (mid_tx, mid_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let layout = &c.detail_scene().unwrap().layout;
                    assert!(layout.max_scroll_dip > 0.0);
                    assert!(layout.max_scroll_dip < max_20);
                    assert_eq!(c.detail_scroll_offset_dip(), Some(layout.max_scroll_dip));
                    assert!(layout.scrollbar.is_some());
                    let _ = mid_tx.send(());
                })))
                .unwrap();
                mid_rx.recv().unwrap();

                // Shrink to 1 module (no longer overflows) -> offset clamps to 0.0, scrollbar disappears.
                inv_slot_bg.set(InventoryState::Ready(overflow_memory_inventory(1)));
                wakeup.notify_inventory();
                let (end_tx, end_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let layout = &c.detail_scene().unwrap().layout;
                    assert_eq!(layout.max_scroll_dip, 0.0);
                    assert_eq!(c.detail_scroll_offset_dip(), Some(0.0));
                    assert!(layout.scrollbar.is_none());
                    let _ = end_tx.send(());
                })))
                .unwrap();
                end_rx.recv().unwrap();

                wakeup.request_exit();
            });
        },
        |_| {},
    );
    assert!(res.is_ok());
}

#[test]
fn host_scroll_respects_render_pause_and_recovers_from_device_lost() {
    let (backend, tx, log) = ScrollFakeBackend::new();
    let snap_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = MemorySlot::new(None);
    let inv_slot = MemorySlot::new(InventoryState::Ready(overflow_memory_inventory(16)));
    let log_bg = Arc::clone(&log);

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |wakeup| {
            thread::spawn(move || {
                // Open -> switch to Memory.
                tx.send(ScriptEvent::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_DOWN_CODE)).unwrap();

                // Enter Render Pause -> scroll events update offset without calling render_detail.
                let (sync_tx, sync_rx) = mpsc::channel();
                tx.send(ScriptEvent::SessionLock(true)).unwrap();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    assert!(c.is_render_paused());
                    let _ = sync_tx.send(());
                })))
                .unwrap();
                sync_rx.recv().unwrap();

                let renders_before_pause_scroll = log_bg.lock().unwrap().detail_scenes.len();
                tx.send(ScriptEvent::DetailMouseWheel(-WHEEL_DELTA))
                    .unwrap();
                tx.send(ScriptEvent::DetailKeyDown(VK_NEXT_CODE)).unwrap();
                let (paused_tx, paused_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    let off = c.detail_scroll_offset_dip().unwrap();
                    assert!(off > DETAIL_SCROLL_WHEEL_STEP_DIP);
                    let _ = paused_tx.send(off);
                })))
                .unwrap();
                let expected_paused_offset = paused_rx.recv().unwrap();
                assert_eq!(
                    log_bg.lock().unwrap().detail_scenes.len(),
                    renders_before_pause_scroll,
                    "no render_detail calls allowed during Render Pause"
                );

                // Resume -> renders Detail View at the updated scrolled offset.
                tx.send(ScriptEvent::SessionLock(false)).unwrap();
                let (resumed_tx, resumed_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |c| {
                    assert!(!c.is_render_paused());
                    let _ = resumed_tx.send(());
                })))
                .unwrap();
                resumed_rx.recv().unwrap();

                {
                    let guard = log_bg.lock().unwrap();
                    assert_eq!(guard.detail_scenes.len(), renders_before_pause_scroll + 1);
                    let last = guard.detail_scenes.last().unwrap();
                    assert!((last.layout.scroll_offset_dip - expected_paused_offset).abs() < 1e-3);
                }

                // DeviceLost during a scroll redraw triggers unified recovery (recreate + both views).
                let compact_before = log_bg.lock().unwrap().compact_renders;
                tx.send(ScriptEvent::InjectNextDetailDeviceLost).unwrap();
                tx.send(ScriptEvent::DetailMouseWheel(WHEEL_DELTA)).unwrap();
                let (rec_tx, rec_rx) = mpsc::channel();
                tx.send(ScriptEvent::Inspect(Box::new(move |_| {
                    let _ = rec_tx.send(());
                })))
                .unwrap();
                rec_rx.recv().unwrap();

                {
                    let guard = log_bg.lock().unwrap();
                    assert_eq!(guard.recreates, 1);
                    assert!(guard.compact_renders > compact_before);
                }

                wakeup.request_exit();
            });
        },
        |_| {},
    );
    assert!(res.is_ok());
}
