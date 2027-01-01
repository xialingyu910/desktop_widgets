#![cfg(feature = "test-support")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, DisplayAnchor, EdgeAnchor, GpuDescriptor,
    InventoryState, MetricSnapshot, MetricValue, NicDescriptor, OpacityPreset, RefreshInterval,
    ThemeMode, UiEvent,
};
use desktop_ui::test_support::{
    COMPACT_CARD_DEFAULT_HEIGHT_DIP, COMPACT_CARD_WIDTH_DIP, CompactScene, EMBEDDED_ICON_SIZES,
    FALLBACK_INSET_DIP, HostBackend, HostController, MenuCommand, MenuEntry, MetricCategory,
    MonitorDescriptor, PixelRect, RenderError, RendererBackendKind, ResolvedTheme,
    TRAY_RETRY_COUNT, TRAY_RETRY_INTERVAL_MS, ThemePalette, TrayNotice, TrayState, TrayTransition,
    WakeupMessage, WakeupPoster, WindowInfo, WorkAreaRect, add_or_refresh_tray_icon,
    build_icon_dib_resource, build_menu, dip_to_px, dispatch_end_session, dispatch_menu_command,
    dispatch_setting_change, dispatch_taskbar_created, dispatch_tray_left_click,
    dispatch_tray_retry_tick, dispatch_wakeup, encode_utf16_fixed, fallback_placement_rect,
    init_tray_with_retries, resolve_theme, run_host_with_backend, select_d3d_device_with_fallback,
    select_embedded_icon_size,
};
use desktop_ui::{StateReadSlot, UiError, UiWakeupHandle};

// ---------------------------------------------------------------------------
// Slice 1-3: Theme, Fallback Placement, Renderer Device Fallback
// ---------------------------------------------------------------------------

#[test]
fn theme_resolution_follows_mode_and_system_preference() {
    assert_eq!(resolve_theme(ThemeMode::Dark, true), ResolvedTheme::Dark);
    assert_eq!(resolve_theme(ThemeMode::Light, false), ResolvedTheme::Light);
    assert_eq!(resolve_theme(ThemeMode::System, false), ResolvedTheme::Dark);
    assert_eq!(resolve_theme(ThemeMode::System, true), ResolvedTheme::Light);
}

#[test]
fn opacity_preset_applies_only_to_card_background_fill() {
    let dark = ThemePalette::for_theme(ResolvedTheme::Dark);
    let light = ThemePalette::for_theme(ResolvedTheme::Light);

    assert!((dark.text_primary.a - 1.0).abs() < f32::EPSILON);
    assert!((light.text_primary.a - 1.0).abs() < f32::EPSILON);

    for (preset, expected_alpha) in [
        (OpacityPreset::Opaque100, 1.00),
        (OpacityPreset::Alpha85, 0.85),
        (OpacityPreset::Alpha70, 0.70),
        (OpacityPreset::Alpha50, 0.50),
        (OpacityPreset::Alpha30, 0.30),
    ] {
        let bg_dark = dark.card_background(preset);
        assert!((bg_dark.a - expected_alpha).abs() < 1e-6);
        assert!((bg_dark.r - dark.card_rgb.r).abs() < 1e-6);
        assert!((bg_dark.g - dark.card_rgb.g).abs() < 1e-6);
        assert!((bg_dark.b - dark.card_rgb.b).abs() < 1e-6);

        let bg_light = light.card_background(preset);
        assert!((bg_light.a - expected_alpha).abs() < 1e-6);
        assert!((bg_light.r - light.card_rgb.r).abs() < 1e-6);
        assert!((bg_light.g - light.card_rgb.g).abs() < 1e-6);
        assert!((bg_light.b - light.card_rgb.b).abs() < 1e-6);
    }
}

#[test]
fn fallback_placement_places_288_dip_card_at_top_right_with_16_dip_inset() {
    assert!((COMPACT_CARD_WIDTH_DIP - 288.0).abs() < f32::EPSILON);
    assert!((FALLBACK_INSET_DIP - 16.0).abs() < f32::EPSILON);

    let wa_96 = WorkAreaRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let rect_96 = fallback_placement_rect(
        wa_96,
        COMPACT_CARD_WIDTH_DIP,
        COMPACT_CARD_DEFAULT_HEIGHT_DIP,
        96,
    );
    assert_eq!(
        rect_96,
        PixelRect {
            x: 1616,
            y: 16,
            width: 288,
            height: dip_to_px(COMPACT_CARD_DEFAULT_HEIGHT_DIP, 96),
        }
    );

    let wa_144 = WorkAreaRect {
        left: 0,
        top: 60,
        right: 2560,
        bottom: 1440,
    };
    let rect_144 = fallback_placement_rect(wa_144, COMPACT_CARD_WIDTH_DIP, 200.0, 144);
    assert_eq!(
        rect_144,
        PixelRect {
            x: 2104,
            y: 84,
            width: 432,
            height: 300,
        }
    );
}

#[test]
fn fallback_placement_clamps_inside_tiny_work_area() {
    let tiny = WorkAreaRect {
        left: 100,
        top: 50,
        right: 300,
        bottom: 180,
    };
    let rect = fallback_placement_rect(tiny, COMPACT_CARD_WIDTH_DIP, 200.0, 96);
    assert_eq!(rect.x, 100);
    assert_eq!(rect.y, 50);
    assert_eq!(rect.width, 288);
    assert_eq!(rect.height, 200);
}

#[test]
fn renderer_device_selection_uses_hardware_when_available() {
    let mut attempts = Vec::new();
    let result = select_d3d_device_with_fallback(|kind| {
        attempts.push(kind);
        Ok::<&str, &str>("hw-device")
    });

    let (device, kind) = result.expect("hardware should succeed");
    assert_eq!(device, "hw-device");
    assert_eq!(kind, RendererBackendKind::Hardware);
    assert_eq!(attempts, vec![RendererBackendKind::Hardware]);
}

#[test]
fn renderer_device_selection_falls_back_to_warp_when_hardware_fails() {
    let mut attempts = Vec::new();
    let result = select_d3d_device_with_fallback(|kind| {
        attempts.push(kind);
        match kind {
            RendererBackendKind::Hardware => Err("DXGI_ERROR_UNSUPPORTED"),
            RendererBackendKind::Warp => Ok("warp-device"),
        }
    });

    let (device, kind) = result.expect("WARP fallback should succeed");
    assert_eq!(device, "warp-device");
    assert_eq!(kind, RendererBackendKind::Warp);
    assert_eq!(
        attempts,
        vec![RendererBackendKind::Hardware, RendererBackendKind::Warp]
    );
}

#[test]
fn renderer_device_selection_maps_double_failure_to_renderer_init_failed() {
    let result = select_d3d_device_with_fallback::<(), _, _>(|kind| match kind {
        RendererBackendKind::Hardware => Err("hw-boom"),
        RendererBackendKind::Warp => Err("warp-boom"),
    });

    match result {
        Err(UiError::RendererInitFailed(msg)) => {
            assert!(msg.contains("hw-boom"), "missing hw error: {msg}");
            assert!(msg.contains("warp-boom"), "missing warp error: {msg}");
        }
        other => panic!("expected RendererInitFailed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Slice 4: Host Lifecycle, Coalesced Wakeups, Zero Idle Frames, Error Mapping
// ---------------------------------------------------------------------------

struct CountingSlot<T> {
    value: Mutex<T>,
    reads: AtomicUsize,
}

impl<T: Clone> CountingSlot<T> {
    fn new(initial: T) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(initial),
            reads: AtomicUsize::new(0),
        })
    }

    fn set(&self, next: T) {
        *self.value.lock().unwrap() = next;
    }

    fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for CountingSlot<T> {
    fn read_latest(&self) -> T {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.value.lock().unwrap().clone()
    }
}

fn sample_snapshot() -> MetricSnapshot {
    MetricSnapshot {
        cpu: MetricValue::Unsupported,
        memory: MetricValue::Unsupported,
        gpu: MetricValue::Unsupported,
        disk: MetricValue::Unsupported,
        network: MetricValue::Unsupported,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    }
}

struct ChannelPoster {
    tx: Mutex<mpsc::Sender<WakeupMessage>>,
    posted: Arc<Mutex<Vec<WakeupMessage>>>,
    tray_cleanups: Arc<AtomicUsize>,
}

impl WakeupPoster for ChannelPoster {
    fn post(&self, msg: WakeupMessage) {
        self.posted.lock().unwrap().push(msg);
        let _ = self.tx.lock().unwrap().send(msg);
    }

    fn cleanup_tray_best_effort(&self) {
        self.tray_cleanups.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Default)]
struct FakeBackendLog {
    steps: Arc<Mutex<Vec<&'static str>>>,
    rendered_scenes: Arc<Mutex<Vec<CompactScene>>>,
    applied_placements: Arc<Mutex<Vec<(PixelRect, u32)>>>,
    posted_messages: Arc<Mutex<Vec<WakeupMessage>>>,
    tray_cleanups: Arc<AtomicUsize>,
    shown_balloons: Arc<Mutex<Vec<TrayNotice>>>,
    tray_presence_events: Arc<Mutex<Vec<bool>>>,
    taskbar_rechecks: Arc<AtomicUsize>,
}

enum FakeEvent {
    TrayLeftClick,
    MenuCommand(MenuCommand),
    InspectMenu(mpsc::Sender<Vec<MenuEntry>>),
    SettingChange,
    TaskbarCreated,
    TrayRetryTick,
    EndSession { ending: bool },
    EndSessionThenQueuedSnapshot,
}

struct FakeBackend {
    fail_window_init: Option<String>,
    fail_renderer_init: Option<String>,
    fail_tray_init: Option<String>,
    renderer_alive: bool,
    tray_add_outcomes: std::collections::VecDeque<bool>,
    monitors: Vec<MonitorDescriptor>,
    system_is_light: Arc<AtomicBool>,
    log: FakeBackendLog,
    rx: mpsc::Receiver<WakeupMessage>,
    event_rx: mpsc::Receiver<FakeEvent>,
    event_tx: mpsc::Sender<FakeEvent>,
    poster: Arc<ChannelPoster>,
}

impl FakeBackend {
    fn new() -> (Self, FakeBackendLog) {
        let (tx, rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let log = FakeBackendLog::default();
        let poster = Arc::new(ChannelPoster {
            tx: Mutex::new(tx),
            posted: Arc::clone(&log.posted_messages),
            tray_cleanups: Arc::clone(&log.tray_cleanups),
        });
        (
            Self {
                fail_window_init: None,
                fail_renderer_init: None,
                fail_tray_init: None,
                renderer_alive: false,
                tray_add_outcomes: std::collections::VecDeque::new(),
                monitors: Vec::new(),
                system_is_light: Arc::new(AtomicBool::new(false)),
                log: log.clone(),
                rx,
                event_rx,
                event_tx,
                poster,
            },
            log,
        )
    }

    fn event_sender(&self) -> mpsc::Sender<FakeEvent> {
        self.event_tx.clone()
    }

    fn system_light_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.system_is_light)
    }
}

impl HostBackend for FakeBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        self.log.steps.lock().unwrap().push("init_windows");
        if let Some(reason) = &self.fail_window_init {
            return Err(UiError::WindowInitFailed(reason.clone()));
        }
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
        self.log.steps.lock().unwrap().push("init_renderer");
        if let Some(reason) = &self.fail_renderer_init {
            return Err(UiError::RendererInitFailed(reason.clone()));
        }
        self.renderer_alive = true;
        Ok(())
    }

    fn init_tray(&mut self) -> Result<(), UiError> {
        self.log.steps.lock().unwrap().push("init_tray");
        if let Some(reason) = &self.fail_tray_init {
            return Err(UiError::TrayInitFailed(reason.clone()));
        }
        Ok(())
    }

    fn try_add_tray_icon(&mut self) -> Result<(), UiError> {
        self.log.steps.lock().unwrap().push("try_add_tray_icon");
        match self.tray_add_outcomes.pop_front() {
            Some(false) => Err(UiError::TrayInitFailed("simulated add failure".into())),
            _ => Ok(()),
        }
    }

    fn show_tray_balloon(&mut self, notice: &TrayNotice) {
        self.log.steps.lock().unwrap().push("show_tray_balloon");
        self.log.shown_balloons.lock().unwrap().push(notice.clone());
    }

    fn start_tray_retry_timer(&mut self, _interval_ms: u32) {
        self.log
            .steps
            .lock()
            .unwrap()
            .push("start_tray_retry_timer");
    }

    fn stop_tray_retry_timer(&mut self) {
        self.log.steps.lock().unwrap().push("stop_tray_retry_timer");
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        self.monitors.clone()
    }

    fn apply_window_placement(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
        self.log
            .applied_placements
            .lock()
            .unwrap()
            .push((rect, dpi));
        Ok(())
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
        self.log.steps.lock().unwrap().push("render_frame");
        if !self.renderer_alive {
            return Err(RenderError::Fatal(UiError::RendererInitFailed(
                "renderer unavailable during render_frame".into(),
            )));
        }
        self.log.rendered_scenes.lock().unwrap().push(scene.clone());
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {
        self.log
            .steps
            .lock()
            .unwrap()
            .push("show_compact_no_activate");
    }

    fn hide_compact(&mut self) {
        self.log.steps.lock().unwrap().push("hide_compact");
    }

    fn system_is_light_theme(&self) -> bool {
        self.system_is_light.load(Ordering::SeqCst)
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn on_taskbar_created_recheck(&mut self) {
        self.log.taskbar_rechecks.fetch_add(1, Ordering::SeqCst);
    }

    fn on_tray_presence_changed(&mut self, present: bool) {
        self.log.tray_presence_events.lock().unwrap().push(present);
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        self.log.steps.lock().unwrap().push("enter_loop");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if let Ok(msg) = self.rx.try_recv() {
                if dispatch_wakeup(self, controller, msg) {
                    break;
                }
                continue;
            }
            if let Ok(ev) = self.event_rx.try_recv() {
                let should_exit = match ev {
                    FakeEvent::TrayLeftClick => dispatch_tray_left_click(self, controller),
                    FakeEvent::MenuCommand(cmd) => dispatch_menu_command(self, controller, cmd),
                    FakeEvent::InspectMenu(reply) => {
                        let _ = reply.send(build_menu(&controller.menu_state()));
                        false
                    }
                    FakeEvent::SettingChange => dispatch_setting_change(self, controller),
                    FakeEvent::TaskbarCreated => {
                        dispatch_taskbar_created(self, controller);
                        false
                    }
                    FakeEvent::TrayRetryTick => {
                        dispatch_tray_retry_tick(self, controller);
                        false
                    }
                    FakeEvent::EndSession { ending } => {
                        dispatch_end_session(self, controller, ending)
                    }
                    FakeEvent::EndSessionThenQueuedSnapshot => {
                        let quit = dispatch_end_session(self, controller, true);
                        assert!(quit);
                        self.destroy_tray();
                        self.destroy_renderer();
                        // Simulate a queued WM_WAKEUP_SNAPSHOT dispatched before WM_QUIT.
                        let _ = dispatch_wakeup(self, controller, WakeupMessage::Snapshot);
                        true
                    }
                };
                if should_exit {
                    break;
                }
                continue;
            }
            thread::sleep(Duration::from_millis(2));
        }
        self.log.steps.lock().unwrap().push("exit_loop");
    }

    fn destroy_tray(&mut self) {
        self.log.steps.lock().unwrap().push("destroy_tray");
    }

    fn destroy_renderer(&mut self) {
        self.renderer_alive = false;
        self.log.steps.lock().unwrap().push("destroy_renderer");
    }

    fn destroy_windows(&mut self) {
        self.log.steps.lock().unwrap().push("destroy_windows");
    }
}

#[test]
fn window_init_failure_returns_error_without_calling_renderer_or_on_ready() {
    let (mut backend, log) = FakeBackend::new();
    backend.fail_window_init = Some("CreateWindowExW failed".into());

    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let ready_called = Arc::new(AtomicBool::new(false));
    let ready_flag = Arc::clone(&ready_called);

    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |_| {
            ready_flag.store(true, Ordering::SeqCst);
        },
        |_| {},
    )
    .expect_err("window init should fail");

    assert!(matches!(err, UiError::WindowInitFailed(ref s) if s.contains("CreateWindowExW")));
    assert!(!ready_called.load(Ordering::SeqCst));
    assert_eq!(*log.steps.lock().unwrap(), vec!["init_windows"]);
}

#[test]
fn renderer_init_failure_destroys_windows_and_never_calls_on_ready() {
    let (mut backend, log) = FakeBackend::new();
    backend.fail_renderer_init = Some("no D3D11 device".into());

    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let ready_called = Arc::new(AtomicBool::new(false));
    let ready_flag = Arc::clone(&ready_called);

    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |_| {
            ready_flag.store(true, Ordering::SeqCst);
        },
        |_| {},
    )
    .expect_err("renderer init should fail");

    assert!(matches!(err, UiError::RendererInitFailed(ref s) if s.contains("no D3D11 device")));
    assert!(!ready_called.load(Ordering::SeqCst));
    assert_eq!(
        *log.steps.lock().unwrap(),
        vec!["init_windows", "init_renderer", "destroy_windows"]
    );
}

#[test]
fn on_ready_runs_on_ui_thread_after_init_and_sync_exit_tears_down_cleanly() {
    let (backend, log) = FakeBackend::new();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let ui_thread_id = thread::current().id();
    let log_steps = Arc::clone(&log.steps);
    let mut late_handle: Option<UiWakeupHandle> = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            assert_eq!(thread::current().id(), ui_thread_id);
            log_steps.lock().unwrap().push("on_ready");
            late_handle = Some(handle.clone());
            handle.request_exit();
        },
        |_| {},
    );

    assert!(res.is_ok());
    // Note: destroy_tray and destroy_renderer happen strictly before destroy_windows.
    assert_eq!(
        *log.steps.lock().unwrap(),
        vec![
            "init_windows",
            "init_renderer",
            "init_tray",
            "render_frame",
            "show_compact_no_activate",
            "on_ready",
            "destroy_tray",
            "destroy_renderer",
            "destroy_windows",
        ]
    );

    // Late calls on a cloned handle after teardown are safe no-ops and post nothing.
    let posted_before = log.posted_messages.lock().unwrap().len();
    let handle = late_handle.expect("on_ready should have provided handle");
    handle.notify_snapshot();
    handle.notify_inventory();
    handle.notify_autostart(AutostartStatus::Enabled);
    handle.show_tray_notice("t", "b");
    handle.reveal_compact_view();
    handle.request_exit();
    assert_eq!(log.posted_messages.lock().unwrap().len(), posted_before);

    // cleanup_tray_best_effort remains callable safely even after exit.
    handle.cleanup_tray_best_effort();
    assert_eq!(log.tray_cleanups.load(Ordering::SeqCst), 1);
}

#[test]
fn burst_notify_snapshot_coalesces_to_single_redraw_and_reads_latest_slot() {
    let (backend, log) = FakeBackend::new();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let snap_slot_bg = Arc::clone(&snap_slot);
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            // Burst 10 notifications BEFORE entering the message loop so they all coalesce.
            snap_slot_bg.set(Some(sample_snapshot()));
            for _ in 0..10 {
                handle.notify_snapshot();
            }
            // Non-rendering wakeups must NOT trigger extra Compact View frames.
            handle.notify_inventory();
            handle.notify_autostart(AutostartStatus::Enabled);
            handle.show_tray_notice("Notice", "Body");

            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Give the UI thread a brief moment to process queued wakeups, then exit.
                thread::sleep(Duration::from_millis(20));
                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // Initial frame (1) + coalesced snapshot burst (1) = exactly 2 frames total!
    assert_eq!(log.rendered_scenes.lock().unwrap().len(), 2);
    // Initial snapshot read (1) + coalesced snapshot read (1) = 2 reads total!
    assert_eq!(snap_slot.read_count(), 2);

    // Only ONE Snapshot message was posted across the 10 burst calls.
    let snapshot_posts = log
        .posted_messages
        .lock()
        .unwrap()
        .iter()
        .filter(|m| matches!(m, WakeupMessage::Snapshot))
        .count();
    assert_eq!(snapshot_posts, 1);
}

#[test]
fn idle_host_produces_zero_extra_frames_between_init_and_exit() {
    let (backend, log) = FakeBackend::new();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            theme: ThemeMode::Light,
            opacity: OpacityPreset::Alpha50,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            worker = Some(thread::spawn(move || {
                thread::sleep(Duration::from_millis(30));
                handle.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 1, "zero idle frames after initial card frame");
    assert_eq!(scenes[0].width_dip, COMPACT_CARD_WIDTH_DIP);
    assert_eq!(scenes[0].theme, ResolvedTheme::Light);
    assert_eq!(scenes[0].opacity, OpacityPreset::Alpha50);
    assert_eq!(snap_slot.read_count(), 1);
}

struct ReentrantNotifySlot {
    reads: AtomicUsize,
    wakeup_slot: Mutex<Option<UiWakeupHandle>>,
}

impl StateReadSlot<Option<MetricSnapshot>> for ReentrantNotifySlot {
    fn read_latest(&self) -> Option<MetricSnapshot> {
        let count = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        // On the first wakeup read (count == 2), simulate a concurrent producer publishing a
        // newer snapshot before the UI thread finishes handling the current wakeup.
        if count == 2
            && let Some(handle) = self.wakeup_slot.lock().unwrap().clone()
        {
            handle.notify_snapshot();
        }
        let mut snap = sample_snapshot();
        snap.cpu = MetricValue::Available(CpuMetrics {
            usage_percent: (count as f32) * 10.0,
            frequency_ghz: MetricValue::Unsupported,
        });
        Some(snap)
    }
}

#[test]
fn snapshot_update_arriving_during_slot_read_is_not_lost() {
    let (backend, log) = FakeBackend::new();
    let snap_slot = Arc::new(ReentrantNotifySlot {
        reads: AtomicUsize::new(0),
        wakeup_slot: Mutex::new(None),
    });
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let slot_for_ready = Arc::clone(&snap_slot);
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            *slot_for_ready.wakeup_slot.lock().unwrap() = Some(handle.clone());
            handle.notify_snapshot();

            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                thread::sleep(Duration::from_millis(30));
                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // Initial frame (1) + first wakeup (2) + follow-up wakeup posted during read #2 (3).
    assert_eq!(snap_slot.reads.load(Ordering::SeqCst), 3);
    assert_eq!(log.rendered_scenes.lock().unwrap().len(), 3);
}

// ---------------------------------------------------------------------------
// Slice 5 (#43): Embedded Icon Resource & Pure Tray State Machine
// ---------------------------------------------------------------------------

#[test]
fn embedded_icon_dib_resource_is_well_formed_for_all_standard_sizes() {
    assert_eq!(EMBEDDED_ICON_SIZES, &[16, 20, 24, 32]);
    assert_eq!(select_embedded_icon_size(12), 16);
    assert_eq!(select_embedded_icon_size(16), 16);
    assert_eq!(select_embedded_icon_size(20), 20);
    assert_eq!(select_embedded_icon_size(24), 24);
    assert_eq!(select_embedded_icon_size(28), 32);
    assert_eq!(select_embedded_icon_size(48), 32);

    for &size in EMBEDDED_ICON_SIZES {
        let bytes = build_icon_dib_resource(size);
        let xor_len = (size * size * 4) as usize;
        let and_stride = (size.div_ceil(32) * 4) as usize;
        let and_len = and_stride * size as usize;
        assert_eq!(bytes.len(), 40 + xor_len + and_len);

        // BITMAPINFOHEADER checks: biSize=40, biWidth=size, biHeight=size*2, biPlanes=1, biBitCount=32.
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 40);
        assert_eq!(
            i32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            size as i32
        );
        assert_eq!(
            i32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            (size * 2) as i32
        );
        assert_eq!(u16::from_le_bytes(bytes[12..14].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(bytes[14..16].try_into().unwrap()), 32);

        // Verify the icon has both opaque foreground pixels and transparent corner pixels.
        let xor_pixels = &bytes[40..40 + xor_len];
        let (pixel_chunks, remainder) = xor_pixels.as_chunks::<4>();
        assert!(remainder.is_empty());
        let opaque_count = pixel_chunks.iter().filter(|px| px[3] == 255).count();
        let transparent_count = pixel_chunks.iter().filter(|px| px[3] == 0).count();
        assert!(
            opaque_count > 0,
            "icon {size}x{size} must contain visible pixels"
        );
        assert!(
            transparent_count > 0,
            "icon {size}x{size} must have rounded transparent corners"
        );
    }
}

#[test]
fn encode_utf16_fixed_nul_terminates_and_never_splits_surrogate_pairs() {
    let exact: [u16; 4] = encode_utf16_fixed("abc");
    assert_eq!(exact, ['a' as u16, 'b' as u16, 'c' as u16, 0]);

    let truncated: [u16; 4] = encode_utf16_fixed("abcdef");
    assert_eq!(truncated, ['a' as u16, 'b' as u16, 'c' as u16, 0]);

    // Emoji U+1F680 takes 2 UTF-16 code units; buffer of 3 leaves 2 units before NUL -> fits.
    let fits_emoji: [u16; 3] = encode_utf16_fixed("🚀");
    assert_eq!(fits_emoji[2], 0);
    assert_eq!(String::from_utf16(&fits_emoji[..2]).unwrap(), "🚀");

    // Prefix 'a' + emoji (3 units) in buffer of 3 (max 2 units before NUL) must NOT leave orphan high surrogate.
    let no_split: [u16; 3] = encode_utf16_fixed("a🚀");
    assert_eq!(no_split, ['a' as u16, 0, 0]);
}

#[test]
fn startup_tray_init_retries_5_times_at_500ms_and_returns_tray_init_failed_when_exhausted() {
    assert_eq!(TRAY_RETRY_COUNT, 5);
    assert_eq!(TRAY_RETRY_INTERVAL_MS, 500);

    // Immediate success -> 0 sleeps, 1 attempt.
    let mut attempts = 0u32;
    let mut sleeps = Vec::new();
    let ok = init_tray_with_retries(
        || {
            attempts += 1;
            Ok::<(), &str>(())
        },
        |d| sleeps.push(d),
    );
    assert!(ok.is_ok());
    assert_eq!(attempts, 1);
    assert!(sleeps.is_empty());

    // Fails initial + 2 retries, succeeds on 3rd retry -> 4 attempts, 3 sleeps of 500ms.
    attempts = 0;
    sleeps.clear();
    let ok_retry = init_tray_with_retries(
        || {
            attempts += 1;
            if attempts < 4 {
                Err("shell busy")
            } else {
                Ok(())
            }
        },
        |d| sleeps.push(d),
    );
    assert!(ok_retry.is_ok());
    assert_eq!(attempts, 4);
    assert_eq!(sleeps, vec![Duration::from_millis(500); 3]);

    // Fails initial + all 5 retries -> 6 attempts, 5 sleeps of 500ms, returns TrayInitFailed.
    attempts = 0;
    sleeps.clear();
    let err = init_tray_with_retries(
        || {
            attempts += 1;
            Err::<(), _>("tray unavailable")
        },
        |d| sleeps.push(d),
    )
    .expect_err("all retries failed should return TrayInitFailed");
    assert_eq!(attempts, 6);
    assert_eq!(sleeps, vec![Duration::from_millis(500); 5]);
    assert!(matches!(err, UiError::TrayInitFailed(ref s) if s.contains("tray unavailable")));
}

#[test]
fn tray_state_buffers_only_latest_notice_while_absent_flushes_on_recovery_and_discards_on_exit() {
    let mut tray = TrayState::new();
    assert!(!tray.is_present());
    tray.mark_startup_ready();
    assert!(tray.is_present());

    // While present, notices deliver immediately without buffering.
    let immediate = tray.enqueue_notice(TrayNotice {
        title: "A".into(),
        body: "1".into(),
    });
    assert_eq!(
        immediate,
        Some(TrayNotice {
            title: "A".into(),
            body: "1".into(),
        })
    );
    assert!(tray.pending_notice().is_none());

    // TaskbarCreated where immediate rebuild fails -> tray absent, starts 5x500ms retry timer.
    let lost = tray.on_taskbar_created(false);
    assert_eq!(
        lost,
        TrayTransition {
            start_retry_timer: true,
            stop_retry_timer: false,
            flush_notice: None,
            retries_exhausted: false,
            presence_changed: true,
        }
    );
    assert!(!tray.is_present());
    assert!(tray.retry_timer_active());

    // Notices sent while tray is absent retain ONLY the latest notice.
    assert!(
        tray.enqueue_notice(TrayNotice {
            title: "Old".into(),
            body: "superseded".into(),
        })
        .is_none()
    );
    assert!(
        tray.enqueue_notice(TrayNotice {
            title: "Latest".into(),
            body: "kept".into(),
        })
        .is_none()
    );
    assert_eq!(
        tray.pending_notice(),
        Some(&TrayNotice {
            title: "Latest".into(),
            body: "kept".into(),
        })
    );

    // 4 failed retry ticks keep timer running; 5th failed tick stops timer & waits for next TaskbarCreated.
    for _ in 0..4 {
        let tick = tray.on_retry_timer_tick(false);
        assert_eq!(tick, TrayTransition::default());
        assert!(tray.retry_timer_active());
        assert!(!tray.is_present());
    }
    let exhausted = tray.on_retry_timer_tick(false);
    assert_eq!(
        exhausted,
        TrayTransition {
            start_retry_timer: false,
            stop_retry_timer: true,
            flush_notice: None,
            retries_exhausted: true,
            presence_changed: false,
        }
    );
    assert!(!tray.retry_timer_active());
    assert!(!tray.is_present());

    // Next TaskbarCreated succeeds immediately -> tray recovers and flushes ONLY the latest notice.
    let recovered = tray.on_taskbar_created(true);
    assert_eq!(
        recovered,
        TrayTransition {
            start_retry_timer: false,
            stop_retry_timer: false,
            flush_notice: Some(TrayNotice {
                title: "Latest".into(),
                body: "kept".into(),
            }),
            retries_exhausted: false,
            presence_changed: true,
        }
    );
    assert!(tray.is_present());
    assert!(tray.pending_notice().is_none());

    // Buffered notice is discarded on exit.
    let _ = tray.on_taskbar_created(false);
    assert!(
        tray.enqueue_notice(TrayNotice {
            title: "DropMe".into(),
            body: "exiting".into(),
        })
        .is_none()
    );
    tray.on_exit();
    assert!(tray.pending_notice().is_none());
    assert!(!tray.is_present());
    assert!(!tray.retry_timer_active());
}

// ---------------------------------------------------------------------------
// Slice 6 (#43): Host Integration — TrayInitFailed, TaskbarCreated, Hidden Mode,
// Non-Optimistic Autostart, Exit vs request_exit vs WM_ENDSESSION
// ---------------------------------------------------------------------------

#[test]
fn tray_init_failure_tears_down_renderer_and_windows_without_calling_on_ready() {
    let (mut backend, log) = FakeBackend::new();
    backend.fail_tray_init = Some("Shell_NotifyIconW failed".into());

    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let ready_called = Arc::new(AtomicBool::new(false));
    let ready_flag = Arc::clone(&ready_called);

    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        move |_| {
            ready_flag.store(true, Ordering::SeqCst);
        },
        |_| {},
    )
    .expect_err("tray init should fail");

    assert!(matches!(err, UiError::TrayInitFailed(ref s) if s.contains("Shell_NotifyIconW")));
    assert!(!ready_called.load(Ordering::SeqCst));
    assert_eq!(
        *log.steps.lock().unwrap(),
        vec![
            "init_windows",
            "init_renderer",
            "init_tray",
            "destroy_renderer",
            "destroy_windows",
        ]
    );
}

#[test]
fn hidden_compact_view_skips_rendering_and_renders_latest_scene_on_reshow() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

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
                // Hide via tray left-click.
                events_tx.send(FakeEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(20));

                // Publish two distinct snapshots while hidden -> must produce ZERO renders!
                let mut snap1 = sample_snapshot();
                snap1.cpu = MetricValue::Available(CpuMetrics {
                    usage_percent: 33.0,
                    frequency_ghz: MetricValue::Unsupported,
                });
                snap_bg.set(Some(snap1));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(20));

                let mut snap2 = sample_snapshot();
                snap2.cpu = MetricValue::Available(CpuMetrics {
                    usage_percent: 77.0,
                    frequency_ghz: MetricValue::Unsupported,
                });
                snap_bg.set(Some(snap2));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(20));

                // Re-show via tray left-click -> must render latest (77%) once and show without activating!
                events_tx.send(FakeEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(20));

                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // Hidden state is NOT persisted (no ConfigChanged emitted).
    assert!(emitted.lock().unwrap().is_empty());

    // Exactly 2 rendered scenes: initial skeleton + re-show frame with 77% CPU.
    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 2, "hidden snapshots must skip rendering");
    assert_eq!(scenes[1].layout.rings[0].primary_text, "77%");

    let steps = log.steps.lock().unwrap();
    let hide_idx = steps
        .iter()
        .position(|&s| s == "hide_compact")
        .expect("hide_compact must be called");
    let second_render_idx = steps
        .iter()
        .enumerate()
        .filter(|(_, s)| **s == "render_frame")
        .nth(1)
        .map(|(i, _)| i)
        .expect("re-show must trigger second render_frame");
    let second_show_idx = steps
        .iter()
        .enumerate()
        .filter(|(_, s)| **s == "show_compact_no_activate")
        .nth(1)
        .map(|(i, _)| i)
        .expect("re-show must call show_compact_no_activate");
    assert!(hide_idx < second_render_idx);
    assert!(
        second_render_idx < second_show_idx,
        "fresh scene must render before show_compact_no_activate"
    );
}

#[test]
fn host_taskbar_created_recovers_tray_flushes_latest_notice_and_notifies_hooks() {
    let (mut backend, log) = FakeBackend::new();
    // Immediate TaskbarCreated add fails -> retry #1 fails -> retry #2 succeeds!
    backend.tray_add_outcomes.extend([false, false, true]);
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Explorer restarts; immediate NIM_ADD fails -> tray absent.
                events_tx.send(FakeEvent::TaskbarCreated).unwrap();
                thread::sleep(Duration::from_millis(20));

                // Two notices arrive while tray is absent -> only latest must be retained.
                h.show_tray_notice("First", "stale");
                thread::sleep(Duration::from_millis(15));
                h.show_tray_notice("Second", "fresh");
                thread::sleep(Duration::from_millis(15));

                // Retry tick #1 fails, retry tick #2 succeeds -> flushes "Second" only!
                events_tx.send(FakeEvent::TrayRetryTick).unwrap();
                thread::sleep(Duration::from_millis(15));
                events_tx.send(FakeEvent::TrayRetryTick).unwrap();
                thread::sleep(Duration::from_millis(20));

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    assert_eq!(log.taskbar_rechecks.load(Ordering::SeqCst), 1);
    assert_eq!(*log.tray_presence_events.lock().unwrap(), vec![false, true]);
    assert_eq!(
        *log.shown_balloons.lock().unwrap(),
        vec![TrayNotice {
            title: "Second".into(),
            body: "fresh".into(),
        }]
    );
}

#[test]
fn buffered_tray_notice_is_discarded_when_host_exits_while_tray_is_absent() {
    let (mut backend, log) = FakeBackend::new();
    backend.tray_add_outcomes.push_back(false);
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                events_tx.send(FakeEvent::TaskbarCreated).unwrap();
                thread::sleep(Duration::from_millis(15));
                h.show_tray_notice("Buffered", "should be discarded");
                thread::sleep(Duration::from_millis(15));
                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());
    assert!(log.shown_balloons.lock().unwrap().is_empty());
}

#[test]
fn menu_exit_emits_exit_requested_without_self_destroying_and_autostart_is_non_optimistic() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::DisabledBySystem,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Click autostart twice BEFORE notify_autostart arrives: both must emit ToggleAutostart(true)
                // because UI never optimistically flips autostart!
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleAutostart))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleAutostart))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // Now app notifies Enabled -> next click emits ToggleAutostart(false).
                h.notify_autostart(AutostartStatus::Enabled);
                thread::sleep(Duration::from_millis(15));
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleAutostart))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // OpenLogsDir and Exit via menu.
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::OpenLogsDir))
                    .unwrap();
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::Exit))
                    .unwrap();
                thread::sleep(Duration::from_millis(30));

                // Loop must STILL be alive after MenuCommand::Exit (we can still deliver a notice!).
                h.show_tray_notice("StillAlive", "waiting for request_exit");
                thread::sleep(Duration::from_millis(20));

                // Only now app calls request_exit().
                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    assert_eq!(
        *emitted.lock().unwrap(),
        vec![
            UiEvent::ToggleAutostart(true),
            UiEvent::ToggleAutostart(true),
            UiEvent::ToggleAutostart(false),
            UiEvent::OpenLogsDir,
            UiEvent::ExitRequested,
        ]
    );
    // Confirms the loop stayed running after MenuCommand::Exit and processed the subsequent notice!
    assert_eq!(
        *log.shown_balloons.lock().unwrap(),
        vec![TrayNotice {
            title: "StillAlive".into(),
            body: "waiting for request_exit".into(),
        }]
    );
}

#[test]
fn wm_endsession_emits_exit_requested_and_tears_down_immediately_without_request_exit() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |_handle| {
            worker = Some(thread::spawn(move || {
                // Cancelled shutdown (wparam == 0) must be ignored.
                events_tx
                    .send(FakeEvent::EndSession { ending: false })
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // Real session end (wparam != 0) must emit ExitRequested and immediately tear down.
                events_tx
                    .send(FakeEvent::EndSession { ending: true })
                    .unwrap();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());
    assert_eq!(*emitted.lock().unwrap(), vec![UiEvent::ExitRequested]);

    let steps = log.steps.lock().unwrap();
    assert!(steps.contains(&"destroy_tray"));
    assert!(steps.contains(&"destroy_renderer"));
    assert!(steps.contains(&"destroy_windows"));
}

#[test]
fn reveal_compact_view_while_hidden_renders_latest_scene_and_shows() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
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
                events_tx.send(FakeEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(15));

                let mut snap = sample_snapshot();
                snap.cpu = MetricValue::Available(CpuMetrics {
                    usage_percent: 58.0,
                    frequency_ghz: MetricValue::Unsupported,
                });
                snap_bg.set(Some(snap));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(15));

                // reveal_compact_view must unhide, render 58%, and show without activating.
                h.reveal_compact_view();
                thread::sleep(Duration::from_millis(20));

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 2);
    assert_eq!(scenes[1].layout.rings[0].primary_text, "58%");
}

#[test]
fn menu_state_from_build_menu_reflects_disabled_by_system_and_visibility() {
    let menu = build_menu(&desktop_ui::test_support::MenuState {
        config: AppConfig::default(),
        autostart: AutostartStatus::DisabledBySystem,
        compact_visible: false,
        available_gpus: &[],
        available_nics: &[],
    });
    assert!(!menu.is_empty());
}

// ---------------------------------------------------------------------------
// Slice 7 (#44): Display Settings Menu Host Integration & WM_SETTINGCHANGE
// ---------------------------------------------------------------------------

#[test]
fn menu_toggle_metric_updates_layout_height_preserves_anchor_redraws_and_emits_config_changed() {
    let (mut backend, log) = FakeBackend::new();
    backend.monitors = vec![MonitorDescriptor {
        device_path: r"\\?\DISPLAY#PRIMARY#1".into(),
        is_primary: true,
        work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
        dpi: 96,
    }];
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let initial_config = AppConfig {
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#PRIMARY#1".into(),
            is_primary: true,
            offset_x_dip: 20.0,
            offset_y_dip: 24.0,
            anchor: EdgeAnchor::BottomRight,
        }),
        ..AppConfig::default()
    };

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        initial_config,
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Hide Disk (2 IO pills -> 1 full-width pill, height changes).
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleMetric(
                        MetricCategory::Disk,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // Hide Network (1 IO pill -> 0 IO pills, height shrinks again).
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleMetric(
                        MetricCategory::Network,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // Hide CPU and Memory leaving ONLY GPU visible.
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleMetric(
                        MetricCategory::Cpu,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleMetric(
                        MetricCategory::Memory,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // Defensively attempt to hide the last visible category (GPU) -> no-op!
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::ToggleMetric(
                        MetricCategory::Gpu,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(20));

                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // Initial frame + 4 effective metric toggles = 5 rendered scenes (last-category attempt produced 0).
    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 5);
    assert_eq!(scenes[0].layout.io_pills.len(), 2);
    assert_eq!(scenes[1].layout.io_pills.len(), 1);
    assert_eq!(scenes[2].layout.io_pills.len(), 0);
    assert!(
        scenes[1].height_dip < scenes[0].height_dip,
        "2-col IO pills to 1 full-width pill must shrink height"
    );
    assert!(
        scenes[2].height_dip < scenes[1].height_dip,
        "removing IO section must shrink height"
    );
    assert_eq!(scenes[4].layout.rings.len(), 1);

    // Every applied placement must keep the BottomRight anchor pinned at (1920 - 20, 1040 - 24).
    let placements = log.applied_placements.lock().unwrap();
    assert!(placements.len() >= 3);
    for (rect, dpi) in placements.iter() {
        assert_eq!(*dpi, 96);
        assert_eq!(
            rect.right(),
            1900,
            "BottomRight right edge must stay pinned"
        );
        assert_eq!(
            rect.bottom(),
            1016,
            "BottomRight bottom edge must stay pinned"
        );
    }

    // Exactly 4 ConfigChanged events (1 per effective toggle, 0 for rejected last category).
    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 4);
    match &events[3] {
        UiEvent::ConfigChanged(cfg) => {
            assert!(!cfg.visible_metrics.cpu);
            assert!(!cfg.visible_metrics.memory);
            assert!(cfg.visible_metrics.gpu);
            assert!(!cfg.visible_metrics.disk);
            assert!(!cfg.visible_metrics.network);
        }
        other => panic!("expected ConfigChanged, got {other:?}"),
    }
}

#[test]
fn host_menu_gpu_nic_refresh_and_opacity_reflect_snapshot_and_emit_one_event_per_change() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let snap_bg = Arc::clone(&snap_slot);
    let menu_before = Arc::new(Mutex::new(Vec::<MenuEntry>::new()));
    let menu_after = Arc::new(Mutex::new(Vec::<MenuEntry>::new()));
    let menu_before_bg = Arc::clone(&menu_before);
    let menu_after_bg = Arc::clone(&menu_after);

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
                // 1. Inspect menu before first snapshot arrives.
                let (tx1, rx1) = mpsc::channel();
                events_tx.send(FakeEvent::InspectMenu(tx1)).unwrap();
                *menu_before_bg.lock().unwrap() = rx1.recv().unwrap();

                // 2. Publish snapshot with 2 GPUs & 2 NICs.
                let mut snap = sample_snapshot();
                snap.available_gpus = vec![
                    GpuDescriptor {
                        id: "gpu-0".into(),
                        name: "NVIDIA RTX 4080".into(),
                        is_discrete: true,
                    },
                    GpuDescriptor {
                        id: "gpu-1".into(),
                        name: "AMD Radeon Graphics".into(),
                        is_discrete: false,
                    },
                ];
                snap.available_nics = vec![
                    NicDescriptor {
                        id: "nic-0".into(),
                        name: "Intel I225-V".into(),
                        is_active: true,
                    },
                    NicDescriptor {
                        id: "nic-1".into(),
                        name: "Wi-Fi 6E".into(),
                        is_active: true,
                    },
                ];
                snap_bg.set(Some(snap));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(20));

                // Inspect menu after snapshot arrives -> should list discovered devices.
                let (tx2, rx2) = mpsc::channel();
                events_tx.send(FakeEvent::InspectMenu(tx2)).unwrap();
                *menu_after_bg.lock().unwrap() = rx2.recv().unwrap();

                // 3. Apply display settings with duplicate no-op clicks interspersed.
                let cmds = [
                    MenuCommand::SelectGpu(Some("gpu-0".into())), // #1
                    MenuCommand::SelectGpu(Some("gpu-0".into())), // no-op
                    MenuCommand::SelectGpu(None),                 // #2
                    MenuCommand::SelectNic(Some("nic-1".into())), // #3
                    MenuCommand::SelectNic(Some("nic-1".into())), // no-op
                    MenuCommand::SelectNic(None),                 // #4
                    MenuCommand::SetRefreshInterval(RefreshInterval::FiveSec), // #5
                    MenuCommand::SetRefreshInterval(RefreshInterval::FiveSec), // no-op
                    MenuCommand::SetOpacity(OpacityPreset::Alpha30), // #6 (+ redraw)
                    MenuCommand::SetOpacity(OpacityPreset::Alpha30), // no-op
                ];
                for cmd in cmds {
                    events_tx.send(FakeEvent::MenuCommand(cmd)).unwrap();
                    thread::sleep(Duration::from_millis(10));
                }

                thread::sleep(Duration::from_millis(20));
                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let find_sub = |entries: &[MenuEntry], name: &str| -> usize {
        entries
            .iter()
            .find_map(|e| match e {
                MenuEntry::Submenu { label, children } if label == name => Some(children.len()),
                _ => None,
            })
            .expect("submenu missing")
    };
    assert_eq!(find_sub(&menu_before.lock().unwrap(), "GPU"), 1);
    assert_eq!(find_sub(&menu_before.lock().unwrap(), "网卡"), 1);
    assert_eq!(find_sub(&menu_after.lock().unwrap(), "GPU"), 3);
    assert_eq!(find_sub(&menu_after.lock().unwrap(), "网卡"), 3);

    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 6, "expected exactly 6 ConfigChanged events");
    match &events[0] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.selection.gpu_id.as_deref(), Some("gpu-0")),
        other => panic!("unexpected event {other:?}"),
    }
    match &events[1] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.selection.gpu_id, None),
        other => panic!("unexpected event {other:?}"),
    }
    match &events[2] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.selection.nic_id.as_deref(), Some("nic-1")),
        other => panic!("unexpected event {other:?}"),
    }
    match &events[3] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.selection.nic_id, None),
        other => panic!("unexpected event {other:?}"),
    }
    match &events[4] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.refresh_interval, RefreshInterval::FiveSec),
        other => panic!("unexpected event {other:?}"),
    }
    match &events[5] {
        UiEvent::ConfigChanged(cfg) => {
            assert_eq!(cfg.refresh_interval, RefreshInterval::FiveSec);
            assert_eq!(cfg.opacity, OpacityPreset::Alpha30);
            assert_eq!(cfg.selection.gpu_id, None);
            assert_eq!(cfg.selection.nic_id, None);
        }
        other => panic!("unexpected event {other:?}"),
    }

    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.last().unwrap().opacity, OpacityPreset::Alpha30);
}

#[test]
fn setting_change_live_switches_system_theme_and_keeps_dark_light_fixed() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let sys_light = backend.system_light_flag();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            theme: ThemeMode::System,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Spurious WM_SETTINGCHANGE with unchanged OS theme (false) -> 0 redraws.
                events_tx.send(FakeEvent::SettingChange).unwrap();
                thread::sleep(Duration::from_millis(15));

                // 2. OS switches to Light -> immediate redraw to Light (frame #2).
                sys_light.store(true, Ordering::SeqCst);
                events_tx.send(FakeEvent::SettingChange).unwrap();
                thread::sleep(Duration::from_millis(15));

                // 3. Switch user preference to fixed Dark -> redraw Dark (frame #3) + ConfigChanged.
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::SetTheme(
                        ThemeMode::Dark,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // 4. OS flips Dark then Light while user chose Dark -> 0 redraws!
                sys_light.store(false, Ordering::SeqCst);
                events_tx.send(FakeEvent::SettingChange).unwrap();
                thread::sleep(Duration::from_millis(15));
                sys_light.store(true, Ordering::SeqCst);
                events_tx.send(FakeEvent::SettingChange).unwrap();
                thread::sleep(Duration::from_millis(15));

                // 5. Switch user preference to fixed Light -> redraw Light (frame #4) + ConfigChanged.
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::SetTheme(
                        ThemeMode::Light,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // 6. OS flips to Dark while user chose Light -> 0 redraws, but controller tracks OS=Dark!
                sys_light.store(false, Ordering::SeqCst);
                events_tx.send(FakeEvent::SettingChange).unwrap();
                thread::sleep(Duration::from_millis(15));

                // 7. Switch back to System -> immediately resolves to Dark (frame #5) + ConfigChanged.
                events_tx
                    .send(FakeEvent::MenuCommand(MenuCommand::SetTheme(
                        ThemeMode::System,
                    )))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));

                // 8. Hide Compact View, flip OS to Light + WM_SETTINGCHANGE -> 0 redraws while hidden!
                events_tx.send(FakeEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(15));
                sys_light.store(true, Ordering::SeqCst);
                events_tx.send(FakeEvent::SettingChange).unwrap();
                thread::sleep(Duration::from_millis(15));

                // 9. Re-show Compact View -> flushes dirty scene with Light theme (frame #6).
                events_tx.send(FakeEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(20));

                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let themes: Vec<ResolvedTheme> = log
        .rendered_scenes
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.theme)
        .collect();
    assert_eq!(
        themes,
        vec![
            ResolvedTheme::Dark,  // #1 initial (System + OS Dark)
            ResolvedTheme::Light, // #2 WM_SETTINGCHANGE -> OS Light
            ResolvedTheme::Dark,  // #3 menu Dark
            ResolvedTheme::Light, // #4 menu Light
            ResolvedTheme::Dark,  // #5 menu System (tracks OS Dark observed in step 6)
            ResolvedTheme::Light, // #6 re-show after hidden OS Light change
        ]
    );

    // Only the 3 menu theme switches emit ConfigChanged; WM_SETTINGCHANGE emits 0 ConfigChanged!
    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 3);
    assert!(matches!(
        &events[0],
        UiEvent::ConfigChanged(cfg) if cfg.theme == ThemeMode::Dark
    ));
    assert!(matches!(
        &events[1],
        UiEvent::ConfigChanged(cfg) if cfg.theme == ThemeMode::Light
    ));
    assert!(matches!(
        &events[2],
        UiEvent::ConfigChanged(cfg) if cfg.theme == ThemeMode::System
    ));
}

#[test]
fn all_foreground_tokens_stay_opaque_and_alpha30_preserves_contrast_in_both_themes() {
    fn relative_luminance(r: f32, g: f32, b: f32) -> f32 {
        fn lin(c: f32) -> f32 {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast_ratio(l1: f32, l2: f32) -> f32 {
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    let presets = [
        (OpacityPreset::Opaque100, 1.00),
        (OpacityPreset::Alpha85, 0.85),
        (OpacityPreset::Alpha70, 0.70),
        (OpacityPreset::Alpha50, 0.50),
        (OpacityPreset::Alpha30, 0.30),
    ];

    for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
        let base = ThemePalette::for_theme(theme);
        for (preset, expected_bg_alpha) in presets {
            let p = ThemePalette::for_theme_and_opacity(theme, preset);

            // Card background carries the exact configured opacity preset.
            let bg = p.card_background(preset);
            assert!((bg.a - expected_bg_alpha).abs() < 1e-6);
            assert!((bg.r - base.card_rgb.r).abs() < 1e-6);
            assert!((bg.g - base.card_rgb.g).abs() < 1e-6);
            assert!((bg.b - base.card_rgb.b).abs() < 1e-6);

            // Every text, ring, pill dot, and warning badge foreground token remains 100% opaque.
            for (name, token) in [
                ("text_primary", p.text_primary),
                ("text_secondary", p.text_secondary),
                ("text_muted", p.text_muted),
                ("accent_cpu", p.accent_cpu),
                ("accent_memory", p.accent_memory),
                ("accent_gpu", p.accent_gpu),
                ("accent_disk", p.accent_disk),
                ("accent_network", p.accent_network),
                ("accent_primary", p.accent_primary),
                ("warn_amber", p.warn_amber),
            ] {
                assert!(
                    (token.a - 1.0).abs() < f32::EPSILON,
                    "{theme:?}/{preset:?} {name} must remain 100% opaque, got {}",
                    token.a
                );
            }

            // Structural borders/dividers/ring tracks never fade below the base palette.
            assert!(p.card_border.a >= base.card_border.a);
            assert!(p.card_divider.a >= base.card_divider.a);
            assert!(p.ring_track.a >= base.ring_track.a);
            assert!(p.warn_amber_border.a >= base.warn_amber_border.a);
        }

        // At 30% opacity over a mid-gray (0.5, 0.5, 0.5) wallpaper, primary text retains >= 4.5:1
        // contrast, secondary text >= 4.0:1, muted text >= 3.0:1, and border/track are strengthened.
        let p30 = ThemePalette::for_theme_and_opacity(theme, OpacityPreset::Alpha30);
        let bg30 = p30.card_background(OpacityPreset::Alpha30);
        let comp_r = bg30.r * bg30.a + 0.5 * (1.0 - bg30.a);
        let comp_g = bg30.g * bg30.a + 0.5 * (1.0 - bg30.a);
        let comp_b = bg30.b * bg30.a + 0.5 * (1.0 - bg30.a);
        let bg_lum = relative_luminance(comp_r, comp_g, comp_b);

        let primary_cr = contrast_ratio(
            relative_luminance(p30.text_primary.r, p30.text_primary.g, p30.text_primary.b),
            bg_lum,
        );
        let secondary_cr = contrast_ratio(
            relative_luminance(
                p30.text_secondary.r,
                p30.text_secondary.g,
                p30.text_secondary.b,
            ),
            bg_lum,
        );
        let muted_cr = contrast_ratio(
            relative_luminance(p30.text_muted.r, p30.text_muted.g, p30.text_muted.b),
            bg_lum,
        );
        assert!(
            primary_cr >= 4.5,
            "{theme:?} Alpha30 text_primary contrast {primary_cr:.2} < 4.5"
        );
        assert!(
            secondary_cr >= 4.0,
            "{theme:?} Alpha30 text_secondary contrast {secondary_cr:.2} < 4.0"
        );
        assert!(
            muted_cr >= 3.0,
            "{theme:?} Alpha30 text_muted contrast {muted_cr:.2} < 3.0"
        );
        assert!(p30.card_border.a > base.card_border.a);
        assert!(p30.ring_track.a > base.ring_track.a);
    }
}

#[test]
fn end_session_followed_by_queued_snapshot_returns_ok_without_renderer_init_failed() {
    let (backend, log) = FakeBackend::new();
    let events_tx = backend.event_sender();
    let snap_slot = CountingSlot::new(None);
    let snap_bg = Arc::clone(&snap_slot);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |_handle| {
            worker = Some(thread::spawn(move || {
                // Stage a newer snapshot so WakeupMessage::Snapshot would trigger a redraw if unguarded.
                snap_bg.set(Some(sample_snapshot()));
                events_tx
                    .send(FakeEvent::EndSessionThenQueuedSnapshot)
                    .unwrap();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(
        res.is_ok(),
        "queued snapshot after WM_ENDSESSION(TRUE) must be a clean no-op, got {res:?}"
    );
    assert_eq!(*emitted.lock().unwrap(), vec![UiEvent::ExitRequested]);
    assert_eq!(
        log.rendered_scenes.lock().unwrap().len(),
        1,
        "must not render any frame after WM_ENDSESSION(TRUE)"
    );
}

#[test]
fn tray_add_or_refresh_falls_back_to_modify_when_icon_already_registered() {
    // 1. NIM_ADD succeeds immediately -> NIM_MODIFY is never called.
    let mut add_calls = 0;
    let mut modify_calls = 0;
    let ok_add = add_or_refresh_tray_icon(
        || {
            add_calls += 1;
            true
        },
        || {
            modify_calls += 1;
            true
        },
    );
    assert!(ok_add.is_ok());
    assert_eq!(add_calls, 1);
    assert_eq!(modify_calls, 0);

    // 2. NIM_ADD returns FALSE (already registered on TaskbarCreated), NIM_MODIFY succeeds -> Ok(()).
    let mut add_calls = 0;
    let mut modify_calls = 0;
    let ok_modify = add_or_refresh_tray_icon(
        || {
            add_calls += 1;
            false
        },
        || {
            modify_calls += 1;
            true
        },
    );
    assert!(ok_modify.is_ok());
    assert_eq!(add_calls, 1);
    assert_eq!(modify_calls, 1);

    // 3. Both NIM_ADD and NIM_MODIFY fail (shell absent) -> Err.
    let mut add_calls = 0;
    let mut modify_calls = 0;
    let err = add_or_refresh_tray_icon(
        || {
            add_calls += 1;
            false
        },
        || {
            modify_calls += 1;
            false
        },
    );
    assert!(err.is_err());
    assert_eq!(add_calls, 1);
    assert_eq!(modify_calls, 1);
}
