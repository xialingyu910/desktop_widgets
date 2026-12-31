#![cfg(feature = "test-support")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, InventoryState, MetricSnapshot, MetricValue,
    OpacityPreset, ThemeMode,
};
use desktop_ui::test_support::{
    COMPACT_CARD_DEFAULT_HEIGHT_DIP, COMPACT_CARD_WIDTH_DIP, CompactScene, FALLBACK_INSET_DIP,
    HostBackend, HostController, PixelRect, RendererBackendKind, ResolvedTheme, ThemePalette,
    WakeupMessage, WakeupPoster, WindowInfo, WorkAreaRect, dip_to_px, dispatch_wakeup,
    fallback_placement_rect, resolve_theme, run_host_with_backend, select_d3d_device_with_fallback,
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
    posted_messages: Arc<Mutex<Vec<WakeupMessage>>>,
    tray_cleanups: Arc<AtomicUsize>,
}

struct FakeBackend {
    fail_window_init: Option<String>,
    fail_renderer_init: Option<String>,
    system_is_light: bool,
    log: FakeBackendLog,
    rx: mpsc::Receiver<WakeupMessage>,
    poster: Arc<ChannelPoster>,
}

impl FakeBackend {
    fn new() -> (Self, FakeBackendLog) {
        let (tx, rx) = mpsc::channel();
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
                system_is_light: false,
                log: log.clone(),
                rx,
                poster,
            },
            log,
        )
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
        Ok(())
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), UiError> {
        self.log.steps.lock().unwrap().push("render_frame");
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

    fn system_is_light_theme(&self) -> bool {
        self.system_is_light
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        self.log.steps.lock().unwrap().push("enter_loop");
        while let Ok(msg) = self.rx.recv_timeout(Duration::from_secs(2)) {
            if dispatch_wakeup(self, controller, msg) {
                break;
            }
        }
        self.log.steps.lock().unwrap().push("exit_loop");
    }

    fn destroy_renderer(&mut self) {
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
    // Note: destroy_renderer happens strictly before destroy_windows.
    assert_eq!(
        *log.steps.lock().unwrap(),
        vec![
            "init_windows",
            "init_renderer",
            "render_frame",
            "show_compact_no_activate",
            "on_ready",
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
