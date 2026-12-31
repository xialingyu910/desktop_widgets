//! Independent black-box module acceptance tests for `desktop_ui` (Part 1/2, #16 / #49).
//!
//! Covers gaps identified against the 4-dimensional `/test-module` verification matrix:
//! 1. Functional stories & edge boundaries (Part 1 scope: `详细 ↗` no-op hook, no `ResetPositionToPrimary` event)
//! 2. Provided contract invariants (`C-04@v1`)
//! 3. Declared error modes (`C-04@v1`)
//! 4. Consumed contract fault handling (`C-05@v1`)
//!
//! Default-feature tests run under `cargo test -p desktop_ui` and `cargo test --workspace`.
//! Headless fault-injection and pure-logic boundary tests run under
//! `cargo test -p desktop_ui --features test-support`.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::thread;

use contracts::{
    AppConfig, AutostartStatus, DisplayAnchor, EdgeAnchor, HardwareInventory, InventoryState,
    MetricSnapshot, OpacityPreset, RefreshInterval, ThemeMode, UiEvent, WindowLayer,
};
use desktop_ui::{DesktopUiHost, StateReadSlot, UiError, UiWakeupHandle};

// ===========================================================================
// Section 1: Default-feature `C-04@v1` Public Entrypoint Acceptance Tests
// ===========================================================================

struct OverwriteSlot<T>(Mutex<T>);

impl<T: Clone> OverwriteSlot<T> {
    fn new(initial: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(initial)))
    }

    fn store(&self, next: T) {
        *self.0.lock().unwrap() = next;
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for OverwriteSlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

#[test]
fn c04_ui_error_display_and_std_error_contract_all_four_variants() {
    let window_err = UiError::WindowInitFailed("CreateWindowExW=5".into());
    let renderer_err = UiError::RendererInitFailed("D3D11CreateDevice=E_FAIL".into());
    let tray_err = UiError::TrayInitFailed("Shell_NotifyIconW=false".into());
    let device_lost_err = UiError::DeviceLostExhausted;

    assert!(window_err.to_string().contains("CreateWindowExW=5"));
    assert!(renderer_err.to_string().contains("D3D11CreateDevice=E_FAIL"));
    assert!(tray_err.to_string().contains("Shell_NotifyIconW=false"));
    assert!(
        device_lost_err.to_string().contains('3'),
        "DeviceLostExhausted Display should describe 3 consecutive failures, got: {device_lost_err}"
    );

    let all: [&dyn Error; 4] = [&window_err, &renderer_err, &tray_err, &device_lost_err];
    for err in all {
        assert!(err.source().is_none());
        assert!(!format!("{err:?}").is_empty());
        assert!(!format!("{err}").is_empty());
    }
}

#[test]
fn c04_state_read_slot_dynamic_dispatch_and_all_inventory_variants() {
    let snap_slot = OverwriteSlot::new(None::<MetricSnapshot>);
    let inv_slot = OverwriteSlot::new(InventoryState::Loading);

    let snap_dyn: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = Arc::clone(&snap_slot) as _;
    let inv_dyn: Arc<dyn StateReadSlot<InventoryState>> = Arc::clone(&inv_slot) as _;

    assert!(snap_dyn.read_latest().is_none());
    assert_eq!(inv_dyn.read_latest(), InventoryState::Loading);

    // Exercise cross-thread Send + Sync reads across all InventoryState variants.
    let inv_writer = Arc::clone(&inv_slot);
    let inv_reader = Arc::clone(&inv_dyn);
    let handle = thread::spawn(move || {
        inv_writer.store(InventoryState::Ready(HardwareInventory::default()));
        assert!(matches!(inv_reader.read_latest(), InventoryState::Ready(_)));

        inv_writer.store(InventoryState::Failed {
            cached: None,
            reason: "WMI timeout".into(),
        });
        assert!(matches!(
            inv_reader.read_latest(),
            InventoryState::Failed { cached: None, .. }
        ));

        inv_writer.store(InventoryState::Failed {
            cached: Some(HardwareInventory::default()),
            reason: "partial degradation".into(),
        });
        assert!(matches!(
            inv_reader.read_latest(),
            InventoryState::Failed {
                cached: Some(_),
                ..
            }
        ));
    });
    handle.join().unwrap();

    // Confirm DesktopUiHost::run_message_loop accepts boxed/trait-object slots and closures
    // matching C-04@v1 exactly without requiring `test-support`.
    type RunMessageLoopFn = fn(
        AppConfig,
        AutostartStatus,
        Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        Arc<dyn StateReadSlot<InventoryState>>,
        fn(UiWakeupHandle),
        fn(UiEvent),
    ) -> Result<(), UiError>;
    let _entrypoint: RunMessageLoopFn = DesktopUiHost::run_message_loop;
}

#[test]
fn c04_consumed_c05_all_config_enums_constructible_for_host_signature() {
    // Verify all C-05@v1 enum variants consumed by desktop_ui are accepted in AppConfig.
    for refresh_interval in [
        RefreshInterval::OneSec,
        RefreshInterval::TwoSec,
        RefreshInterval::FiveSec,
    ] {
        for window_layer in [WindowLayer::Desktop, WindowLayer::AlwaysOnTop] {
            for theme in [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light] {
                for opacity in [
                    OpacityPreset::Opaque100,
                    OpacityPreset::Alpha85,
                    OpacityPreset::Alpha70,
                    OpacityPreset::Alpha50,
                    OpacityPreset::Alpha30,
                ] {
                    for anchor in [
                        EdgeAnchor::None,
                        EdgeAnchor::Left,
                        EdgeAnchor::Right,
                        EdgeAnchor::Top,
                        EdgeAnchor::Bottom,
                        EdgeAnchor::TopLeft,
                        EdgeAnchor::TopRight,
                        EdgeAnchor::BottomLeft,
                        EdgeAnchor::BottomRight,
                    ] {
                        let cfg = AppConfig {
                            refresh_interval,
                            window_layer,
                            theme,
                            opacity,
                            display_anchor: Some(DisplayAnchor {
                                monitor_device_path: r"\\?\DISPLAY#TEST".into(),
                                is_primary: true,
                                offset_x_dip: 0.0,
                                offset_y_dip: 0.0,
                                anchor,
                            }),
                            ..AppConfig::default()
                        };
                        assert_eq!(cfg.theme, theme);
                        assert_eq!(cfg.opacity, opacity);
                    }
                }
            }
        }
    }
}

// ===========================================================================
// Section 2: `test-support` Black-Box Boundary, Invariant & Fault Tests
// ===========================================================================

#[cfg(feature = "test-support")]
mod boundary_and_fault_acceptance {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    use contracts::{
        AppConfig, AutostartStatus, CpuMetrics, DiskMetrics, DisplayAnchor, EdgeAnchor,
        GpuDescriptor, GpuMetrics, HardwareInventory, InventoryState, MemoryMetrics,
        MetricSnapshot, MetricValue, MetricVisibility, MetricsSelection, NetworkMetrics,
        NicDescriptor, OpacityPreset, RefreshInterval, ThemeMode, UiEvent,
    };
    use desktop_ui::test_support::{
        COMPACT_CARD_WIDTH_DIP, CompactHitZone, CompactScene, HostBackend, HostController,
        IoPillContent, MenuCommand, MenuEntry, MenuLocalAction, MenuOutcome, MenuState,
        MonitorDescriptor, PixelRect, RenderError, ResolvedTheme, TRAY_RETRY_COUNT, TrayNotice,
        UNAVAILABLE_DASH, WakeupMessage, WakeupPoster, WindowInfo, anchor_from_rect,
        apply_menu_command, build_menu, compute_compact_layout, dip_to_px, dispatch_compact_click,
        dispatch_menu_command, dispatch_taskbar_created, dispatch_tray_retry_tick, dispatch_wakeup,
        encode_utf16_fixed,
        format_frequency_ghz, format_memory_gb, format_percent, format_temperature_celsius,
        format_throughput_bytes_per_sec, format_vram_gb, px_to_dip, resize_preserving_anchor,
        resolve_placement, run_host_with_backend, sanitize_percent_fraction, snap_drag_rect,
    };
    use desktop_ui::{StateReadSlot, UiError};

    use super::OverwriteSlot;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    // -----------------------------------------------------------------------
    // Harness for headless black-box host verification
    // -----------------------------------------------------------------------

    enum HarnessCmd {
        Wakeup(WakeupMessage),
        Menu(MenuCommand),
        TaskbarCreated,
        TrayRetryTick,
        ClickDetail,
        Barrier(mpsc::Sender<()>),
    }

    struct HarnessPoster {
        tx: Mutex<mpsc::Sender<HarnessCmd>>,
        posts: Arc<AtomicUsize>,
        tray_cleanups: Arc<AtomicUsize>,
    }

    impl WakeupPoster for HarnessPoster {
        fn post(&self, msg: WakeupMessage) {
            self.posts.fetch_add(1, Ordering::SeqCst);
            let _ = self.tx.lock().unwrap().send(HarnessCmd::Wakeup(msg));
        }

        fn cleanup_tray_best_effort(&self) {
            self.tray_cleanups.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone, Default)]
    struct HarnessLog {
        scenes: Arc<Mutex<Vec<CompactScene>>>,
        posts: Arc<AtomicUsize>,
        tray_cleanups: Arc<AtomicUsize>,
        taskbar_rechecks: Arc<AtomicUsize>,
        recreate_attempts: Arc<AtomicUsize>,
        detail_clicks: Arc<AtomicUsize>,
        detail_opens: Arc<AtomicUsize>,
        detail_focuses: Arc<AtomicUsize>,
        detail_closes: Arc<AtomicUsize>,
        destroyed_tray: Arc<AtomicBool>,
        destroyed_renderer: Arc<AtomicBool>,
        destroyed_desktop_layer: Arc<AtomicBool>,
        destroyed_windows: Arc<AtomicBool>,
    }

    struct HarnessBackend {
        rx: mpsc::Receiver<HarnessCmd>,
        tx: mpsc::Sender<HarnessCmd>,
        poster: Arc<HarnessPoster>,
        log: HarnessLog,
        fail_window: Option<String>,
        fail_renderer: Option<String>,
        fail_tray: Option<String>,
        tray_add_outcomes: VecDeque<bool>,
        sync_size_outcomes: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
        recreate_outcomes: Arc<Mutex<VecDeque<Result<(), UiError>>>>,
    }

    impl HarnessBackend {
        fn new() -> (Self, HarnessLog) {
            let (tx, rx) = mpsc::channel();
            let log = HarnessLog::default();
            let poster = Arc::new(HarnessPoster {
                tx: Mutex::new(tx.clone()),
                posts: Arc::clone(&log.posts),
                tray_cleanups: Arc::clone(&log.tray_cleanups),
            });
            (
                Self {
                    rx,
                    tx,
                    poster,
                    log: log.clone(),
                    fail_window: None,
                    fail_renderer: None,
                    fail_tray: None,
                    tray_add_outcomes: VecDeque::new(),
                    sync_size_outcomes: Arc::new(Mutex::new(VecDeque::new())),
                    recreate_outcomes: Arc::new(Mutex::new(VecDeque::new())),
                },
                log,
            )
        }

        fn sender(&self) -> mpsc::Sender<HarnessCmd> {
            self.tx.clone()
        }

        fn sync_size_queue(&self) -> Arc<Mutex<VecDeque<Result<(), RenderError>>>> {
            Arc::clone(&self.sync_size_outcomes)
        }

        fn recreate_queue(&self) -> Arc<Mutex<VecDeque<Result<(), UiError>>>> {
            Arc::clone(&self.recreate_outcomes)
        }
    }

    impl HostBackend for HarnessBackend {
        fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
            if let Some(msg) = &self.fail_window {
                return Err(UiError::WindowInitFailed(msg.clone()));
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
            if let Some(msg) = &self.fail_renderer {
                return Err(UiError::RendererInitFailed(msg.clone()));
            }
            Ok(())
        }

        fn recreate_renderer(&mut self) -> Result<(), UiError> {
            self.log.recreate_attempts.fetch_add(1, Ordering::SeqCst);
            match self.recreate_outcomes.lock().unwrap().pop_front() {
                Some(res) => res,
                None => Ok(()),
            }
        }

        fn init_tray(&mut self) -> Result<(), UiError> {
            if let Some(msg) = &self.fail_tray {
                return Err(UiError::TrayInitFailed(msg.clone()));
            }
            Ok(())
        }

        fn try_add_tray_icon(&mut self) -> Result<(), UiError> {
            match self.tray_add_outcomes.pop_front() {
                Some(false) => Err(UiError::TrayInitFailed("add failed".into())),
                _ => Ok(()),
            }
        }

        fn show_tray_balloon(&mut self, _notice: &TrayNotice) {}

        fn sync_window_size(
            &mut self,
            _width_dip: f32,
            _height_dip: f32,
        ) -> Result<(), RenderError> {
            match self.sync_size_outcomes.lock().unwrap().pop_front() {
                Some(res) => res,
                None => Ok(()),
            }
        }

        fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
            self.log.scenes.lock().unwrap().push(scene.clone());
            Ok(())
        }

        fn show_compact_no_activate(&mut self) {}

        fn open_detail_window(&mut self, _rect: PixelRect, _dpi: u32) -> Result<(), RenderError> {
            self.log.detail_opens.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn focus_detail_window(&mut self) {
            self.log.detail_focuses.fetch_add(1, Ordering::SeqCst);
        }

        fn close_detail_window(&mut self) {
            self.log.detail_closes.fetch_add(1, Ordering::SeqCst);
        }

        fn system_is_light_theme(&self) -> bool {
            false
        }

        fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
            self.poster.clone()
        }

        fn on_taskbar_created_recheck(&mut self) {
            self.log.taskbar_rechecks.fetch_add(1, Ordering::SeqCst);
        }

        fn run_event_loop(&mut self, controller: &mut HostController) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                match self.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(cmd) => {
                        let exit = match cmd {
                            HarnessCmd::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                            HarnessCmd::Menu(m) => dispatch_menu_command(self, controller, m),
                            HarnessCmd::TaskbarCreated => {
                                dispatch_taskbar_created(self, controller)
                            }
                            HarnessCmd::TrayRetryTick => {
                                dispatch_tray_retry_tick(self, controller)
                            }
                            HarnessCmd::ClickDetail => {
                                let btn = controller.scene().layout.footer.detail_button.rect;
                                self.log.detail_clicks.fetch_add(1, Ordering::SeqCst);
                                dispatch_compact_click(
                                    self,
                                    controller,
                                    btn.x + btn.width * 0.5,
                                    btn.y + btn.height * 0.5,
                                )
                            }
                            HarnessCmd::Barrier(done) => {
                                let _ = done.send(());
                                false
                            }
                        };
                        if exit {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }

        fn destroy_tray(&mut self) {
            self.log.destroyed_tray.store(true, Ordering::SeqCst);
        }

        fn destroy_renderer(&mut self) {
            self.log.destroyed_renderer.store(true, Ordering::SeqCst);
        }

        fn destroy_desktop_layer(&mut self) {
            self.log
                .destroyed_desktop_layer
                .store(true, Ordering::SeqCst);
        }

        fn destroy_windows(&mut self) {
            self.log.destroyed_windows.store(true, Ordering::SeqCst);
        }
    }

    fn barrier(tx: &mpsc::Sender<HarnessCmd>) {
        let (done_tx, done_rx) = mpsc::channel();
        tx.send(HarnessCmd::Barrier(done_tx)).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("host failed to reach barrier");
    }

    // -----------------------------------------------------------------------
    // Dimension 1: Functional Stories & Edge Boundaries
    // -----------------------------------------------------------------------

    #[test]
    fn f04_all_five_categories_disabled_renders_valid_footer_only_card_without_panic() {
        let cfg = AppConfig {
            visible_metrics: MetricVisibility {
                cpu: false,
                memory: false,
                gpu: false,
                disk: false,
                network: false,
            },
            ..AppConfig::default()
        };

        let layout = compute_compact_layout(&cfg, None, false);
        assert!((layout.card_width_dip - COMPACT_CARD_WIDTH_DIP).abs() < 1e-3);
        assert!(layout.card_height_dip > 0.0 && layout.card_height_dip.is_finite());
        assert!(layout.rings.is_empty());
        assert!(layout.io_pills.is_empty());
        assert!(!layout.footer.badges.is_empty());

        let btn = layout.footer.detail_button.rect;
        assert!(btn.width > 0.0 && btn.height > 0.0);
        assert!(btn.bottom() <= layout.card_height_dip + 1e-3);
        assert_eq!(
            layout.hit_test(btn.x + btn.width * 0.5, btn.y + btn.height * 0.5),
            CompactHitZone::DetailButton
        );
        for text in layout.all_rendered_texts() {
            assert!(!text.contains("N/A"), "unexpected N/A in {text}");
        }
    }

    #[test]
    fn f08_detail_view_opens_once_focuses_on_repeat_and_reset_never_emits_reset_event() {
        let (backend, log) = HarnessBackend::new();
        let tx = backend.sender();
        let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let emitted_cb = Arc::clone(&emitted);

        let initial_cfg = AppConfig {
            display_anchor: Some(DisplayAnchor {
                monitor_device_path: r"\\?\DISPLAY#EXT".into(),
                is_primary: false,
                offset_x_dip: 30.0,
                offset_y_dip: 40.0,
                anchor: EdgeAnchor::TopLeft,
            }),
            ..AppConfig::default()
        };

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            initial_cfg,
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            OverwriteSlot::new(InventoryState::Loading),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    tx.send(HarnessCmd::ClickDetail).unwrap();
                    tx.send(HarnessCmd::Menu(MenuCommand::OpenDetailView))
                        .unwrap();
                    tx.send(HarnessCmd::Menu(MenuCommand::ResetPositionToPrimary))
                        .unwrap();
                    barrier(&tx);
                    h.request_exit();
                }));
            },
            move |ev| emitted_cb.lock().unwrap().push(ev),
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());

        assert_eq!(log.detail_clicks.load(Ordering::SeqCst), 1);
        assert_eq!(
            log.detail_opens.load(Ordering::SeqCst),
            1,
            "Detail View must open once across button click + repeat menu trigger"
        );
        assert_eq!(
            log.detail_focuses.load(Ordering::SeqCst),
            2,
            "initial open and repeat menu trigger must each focus Detail View once"
        );
        assert_eq!(
            log.detail_closes.load(Ordering::SeqCst),
            1,
            "Detail View must be closed cleanly on exit"
        );

        let events = emitted.lock().unwrap();
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, UiEvent::ResetPositionToPrimary)),
            "must never emit UiEvent::ResetPositionToPrimary"
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, UiEvent::RequestInventoryRefresh | UiEvent::CopyInventorySummary)),
            "opening Detail View must not emit full refresh or copy events"
        );
        assert_eq!(events.len(), 2, "expected RequestVolumeRefresh + ConfigChanged, got {events:?}");
        assert_eq!(
            events[0],
            UiEvent::RequestVolumeRefresh,
            "opening Detail View must emit RequestVolumeRefresh once (not on repeat focus)"
        );
        assert!(
            matches!(&events[1], UiEvent::ConfigChanged(cfg) if cfg.display_anchor.is_none()),
            "reset position should clear anchor via ConfigChanged, got {events:?}"
        );
    }

    #[test]
    fn f13_all_five_opacity_presets_and_three_themes_round_trip_through_host() {
        let (backend, log) = HarnessBackend::new();
        let tx = backend.sender();
        let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let emitted_cb = Arc::clone(&emitted);

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            AppConfig::default(), // ThemeMode::System, OpacityPreset::Alpha85
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            OverwriteSlot::new(InventoryState::Loading),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    for preset in [
                        OpacityPreset::Opaque100,
                        OpacityPreset::Alpha70,
                        OpacityPreset::Alpha50,
                        OpacityPreset::Alpha30,
                        OpacityPreset::Alpha85,
                    ] {
                        tx.send(HarnessCmd::Menu(MenuCommand::SetOpacity(preset)))
                            .unwrap();
                    }
                    for theme in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
                        tx.send(HarnessCmd::Menu(MenuCommand::SetTheme(theme)))
                            .unwrap();
                    }
                    barrier(&tx);
                    h.request_exit();
                }));
            },
            move |ev| emitted_cb.lock().unwrap().push(ev),
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());

        let scenes = log.scenes.lock().unwrap();
        // Initial(Alpha85) + 5 opacity changes + Light + Dark (System resolves to Dark -> no extra scene change).
        let opacities: Vec<OpacityPreset> = scenes.iter().take(6).map(|s| s.opacity).collect();
        assert_eq!(
            opacities,
            vec![
                OpacityPreset::Alpha85,
                OpacityPreset::Opaque100,
                OpacityPreset::Alpha70,
                OpacityPreset::Alpha50,
                OpacityPreset::Alpha30,
                OpacityPreset::Alpha85,
            ]
        );
        assert!(scenes.iter().any(|s| s.theme == ResolvedTheme::Light));
        assert!(scenes.iter().any(|s| s.theme == ResolvedTheme::Dark));

        // 5 opacity changes + 3 theme changes = 8 ConfigChanged events.
        let events = emitted.lock().unwrap();
        assert_eq!(events.len(), 8);
    }

    #[test]
    fn f20_all_three_refresh_intervals_and_autostart_statuses_round_trip_through_host() {
        let (backend, _log) = HarnessBackend::new();
        let tx = backend.sender();
        let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let emitted_cb = Arc::clone(&emitted);

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            OverwriteSlot::new(InventoryState::Loading),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    for interval in [
                        RefreshInterval::TwoSec,
                        RefreshInterval::FiveSec,
                        RefreshInterval::OneSec,
                    ] {
                        tx.send(HarnessCmd::Menu(MenuCommand::SetRefreshInterval(interval)))
                            .unwrap();
                    }
                    // Disabled -> ToggleAutostart(true)
                    tx.send(HarnessCmd::Menu(MenuCommand::ToggleAutostart))
                        .unwrap();
                    // Transition to Enabled -> ToggleAutostart(false)
                    h.notify_autostart(AutostartStatus::Enabled);
                    barrier(&tx);
                    tx.send(HarnessCmd::Menu(MenuCommand::ToggleAutostart))
                        .unwrap();
                    // Transition to DisabledBySystem -> ToggleAutostart(true)
                    h.notify_autostart(AutostartStatus::DisabledBySystem);
                    barrier(&tx);
                    tx.send(HarnessCmd::Menu(MenuCommand::ToggleAutostart))
                        .unwrap();
                    barrier(&tx);
                    h.request_exit();
                }));
            },
            move |ev| emitted_cb.lock().unwrap().push(ev),
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());

        let events = emitted.lock().unwrap();
        assert_eq!(events.len(), 6);
        assert!(matches!(
            &events[0],
            UiEvent::ConfigChanged(c) if c.refresh_interval == RefreshInterval::TwoSec
        ));
        assert!(matches!(
            &events[1],
            UiEvent::ConfigChanged(c) if c.refresh_interval == RefreshInterval::FiveSec
        ));
        assert!(matches!(
            &events[2],
            UiEvent::ConfigChanged(c) if c.refresh_interval == RefreshInterval::OneSec
        ));
        assert_eq!(events[3], UiEvent::ToggleAutostart(true));
        assert_eq!(events[4], UiEvent::ToggleAutostart(false));
        assert_eq!(events[5], UiEvent::ToggleAutostart(true));
    }

    // -----------------------------------------------------------------------
    // Dimension 2: Provided Contract Invariants (`C-04@v1`)
    // -----------------------------------------------------------------------

    #[test]
    fn i03_i04_multithreaded_wakeup_storm_coalesces_and_survives_concurrent_cleanup() {
        let (backend, log) = HarnessBackend::new();
        let snap_slot = OverwriteSlot::new(None::<MetricSnapshot>);
        let inv_slot = OverwriteSlot::new(InventoryState::Loading);

        let snap_writer = Arc::clone(&snap_slot);
        let mut workers = Vec::new();
        let mut saved_handle = None;

        let res = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
            inv_slot,
            |handle| {
                saved_handle = Some(handle.clone());
                // Spawn 4 background threads bursting 200 total wakeups concurrently.
                for tid in 0..4u32 {
                    let h = handle.clone();
                    let s = Arc::clone(&snap_writer);
                    workers.push(thread::spawn(move || {
                        for iter in 0..50u32 {
                            s.store(Some(MetricSnapshot {
                                cpu: MetricValue::Available(CpuMetrics {
                                    usage_percent: ((tid * 10 + iter) % 100) as f32,
                                    frequency_ghz: MetricValue::Unsupported,
                                }),
                                memory: MetricValue::Unsupported,
                                gpu: MetricValue::Unsupported,
                                disk: MetricValue::Unsupported,
                                network: MetricValue::Unsupported,
                                available_gpus: Vec::new(),
                                available_nics: Vec::new(),
                            }));
                            h.notify_snapshot();
                            if iter % 10 == 0 {
                                h.notify_inventory();
                                h.notify_autostart(AutostartStatus::Enabled);
                                h.show_tray_notice("Stress", "Coalesced");
                            }
                        }
                        h.cleanup_tray_best_effort();
                    }));
                }

                // Wait for worker threads from a coordinator thread before exiting cleanly.
                let h_exit = handle.clone();
                let join_handles = std::mem::take(&mut workers);
                workers.push(thread::spawn(move || {
                    for w in join_handles {
                        w.join().unwrap();
                    }
                    thread::sleep(Duration::from_millis(30));
                    h_exit.request_exit();
                }));
            },
            |_| {},
        );
        for w in workers {
            w.join().unwrap();
        }
        assert!(res.is_ok());

        // 4 threads called cleanup_tray_best_effort() cleanly from non-UI threads.
        assert_eq!(log.tray_cleanups.load(Ordering::SeqCst), 4);
        // Post-exit calls across cloned handle remain safe no-ops.
        let handle = saved_handle.unwrap();
        handle.cleanup_tray_best_effort();
        assert_eq!(log.tray_cleanups.load(Ordering::SeqCst), 5);
        handle.notify_snapshot();
        handle.request_exit();
    }

    #[test]
    fn i07_taskbar_created_exhausted_retries_and_later_recovery_rechecks_desktop_layer() {
        let (mut backend, log) = HarnessBackend::new();
        // First TaskbarCreated fails + 5 retry ticks fail -> 6 failed adds;
        // Second TaskbarCreated succeeds immediately.
        backend
            .tray_add_outcomes
            .extend([false, false, false, false, false, false, true]);
        let tx = backend.sender();

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            OverwriteSlot::new(InventoryState::Loading),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    tx.send(HarnessCmd::TaskbarCreated).unwrap();
                    for _ in 0..=TRAY_RETRY_COUNT {
                        tx.send(HarnessCmd::TrayRetryTick).unwrap();
                    }
                    // Second explorer restart recovers immediately and rechecks desktop layer again.
                    tx.send(HarnessCmd::TaskbarCreated).unwrap();
                    barrier(&tx);
                    h.request_exit();
                }));
            },
            |_| {},
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());
        assert_eq!(log.taskbar_rechecks.load(Ordering::SeqCst), 2);
    }

    // -----------------------------------------------------------------------
    // Dimension 3: Declared Error Modes (`C-04@v1`)
    // -----------------------------------------------------------------------

    #[test]
    fn e01_e02_e03_all_startup_error_modes_clean_up_without_invoking_on_ready() {
        // E-01: WindowInitFailed
        {
            let (mut backend, log) = HarnessBackend::new();
            backend.fail_window = Some("bad class".into());
            let ready = Arc::new(AtomicBool::new(false));
            let ready_cb = Arc::clone(&ready);
            let err = run_host_with_backend(
                backend,
                AppConfig::default(),
                AutostartStatus::Disabled,
                OverwriteSlot::new(None),
                OverwriteSlot::new(InventoryState::Loading),
                move |_| ready_cb.store(true, Ordering::SeqCst),
                |_| {},
            )
            .expect_err("expected WindowInitFailed");
            assert!(matches!(err, UiError::WindowInitFailed(ref s) if s.contains("bad class")));
            assert!(!ready.load(Ordering::SeqCst));
            assert!(!log.destroyed_windows.load(Ordering::SeqCst));
        }

        // E-02: RendererInitFailed
        {
            let (mut backend, log) = HarnessBackend::new();
            backend.fail_renderer = Some("no adapter".into());
            let ready = Arc::new(AtomicBool::new(false));
            let ready_cb = Arc::clone(&ready);
            let err = run_host_with_backend(
                backend,
                AppConfig::default(),
                AutostartStatus::Disabled,
                OverwriteSlot::new(None),
                OverwriteSlot::new(InventoryState::Loading),
                move |_| ready_cb.store(true, Ordering::SeqCst),
                |_| {},
            )
            .expect_err("expected RendererInitFailed");
            assert!(matches!(err, UiError::RendererInitFailed(ref s) if s.contains("no adapter")));
            assert!(!ready.load(Ordering::SeqCst));
            assert!(log.destroyed_windows.load(Ordering::SeqCst));
        }

        // E-03: TrayInitFailed
        {
            let (mut backend, log) = HarnessBackend::new();
            backend.fail_tray = Some("shell dead".into());
            let ready = Arc::new(AtomicBool::new(false));
            let ready_cb = Arc::clone(&ready);
            let err = run_host_with_backend(
                backend,
                AppConfig::default(),
                AutostartStatus::Disabled,
                OverwriteSlot::new(None),
                OverwriteSlot::new(InventoryState::Loading),
                move |_| ready_cb.store(true, Ordering::SeqCst),
                |_| {},
            )
            .expect_err("expected TrayInitFailed");
            assert!(matches!(err, UiError::TrayInitFailed(ref s) if s.contains("shell dead")));
            assert!(!ready.load(Ordering::SeqCst));
            assert!(log.destroyed_renderer.load(Ordering::SeqCst));
            assert!(log.destroyed_windows.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn e04_device_lost_during_sync_window_size_recovers_and_exhausts_at_three_consecutive() {
        let (backend, log) = HarnessBackend::new();
        let sync_q = backend.sync_size_queue();
        let recreate_q = backend.recreate_queue();
        let snap_slot = OverwriteSlot::new(None::<MetricSnapshot>);
        let snap_bg = Arc::clone(&snap_slot);

        let mut worker = None;
        let err = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
            OverwriteSlot::new(InventoryState::Loading),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    // Inject DeviceLost during height resize (sync_window_size), followed by 3 recreate failures.
                    sync_q
                        .lock()
                        .unwrap()
                        .push_back(Err(RenderError::DeviceLost(
                            "DXGI_ERROR_DEVICE_REMOVED during resize".into(),
                        )));
                    {
                        let mut rq = recreate_q.lock().unwrap();
                        rq.push_back(Err(UiError::RendererInitFailed("attempt 1".into())));
                        rq.push_back(Err(UiError::RendererInitFailed("attempt 2".into())));
                        rq.push_back(Err(UiError::RendererInitFailed("attempt 3".into())));
                    }
                    // Moving from skeleton (0 sub-lines) to full CPU+GPU sub-lines changes card height
                    // and invokes sync_window_size.
                    snap_bg.store(Some(MetricSnapshot {
                        cpu: MetricValue::Available(CpuMetrics {
                            usage_percent: 50.0,
                            frequency_ghz: MetricValue::Available(4.0),
                        }),
                        memory: MetricValue::Unsupported,
                        gpu: MetricValue::Available(GpuMetrics {
                            active_gpu_id: Some("g0".into()),
                            active_gpu_name: Some("GPU".into()),
                            usage_percent: MetricValue::Available(40.0),
                            vram_used_bytes: MetricValue::Available(2 * GIB),
                            vram_total_bytes: MetricValue::Available(8 * GIB),
                            temperature_celsius: MetricValue::Available(55.0),
                        }),
                        disk: MetricValue::Unsupported,
                        network: MetricValue::Unsupported,
                        available_gpus: Vec::new(),
                        available_nics: Vec::new(),
                    }));
                    h.notify_snapshot();
                }));
            },
            |_| {},
        )
        .expect_err("3 consecutive failures during resize must return DeviceLostExhausted");

        worker.unwrap().join().unwrap();
        assert!(matches!(err, UiError::DeviceLostExhausted));
        assert_eq!(log.recreate_attempts.load(Ordering::SeqCst), 3);
        assert!(log.destroyed_tray.load(Ordering::SeqCst));
        assert!(log.destroyed_renderer.load(Ordering::SeqCst));
        assert!(log.destroyed_desktop_layer.load(Ordering::SeqCst));
        assert!(log.destroyed_windows.load(Ordering::SeqCst));
    }

    // -----------------------------------------------------------------------
    // Dimension 4: Consumed Contract Fault Handling (`C-05@v1`)
    // -----------------------------------------------------------------------

    #[test]
    fn b02_exhaustive_mixed_primary_and_secondary_metric_value_combinations() {
        // Test partial GPU states:
        // Case 1: GPU usage Available, VRAM half-available (used Available, total Unsupported), temp PermissionRestricted.
        let snap_partial_gpu = MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: 25.0,
                frequency_ghz: MetricValue::PermissionRestricted,
            }),
            memory: MetricValue::Available(MemoryMetrics {
                usage_percent: 50.0,
                used_bytes: 8 * GIB,
                total_bytes: 16 * GIB,
            }),
            gpu: MetricValue::Available(GpuMetrics {
                active_gpu_id: Some("gpu-0".into()),
                active_gpu_name: Some("Integrated".into()),
                usage_percent: MetricValue::Available(12.0),
                vram_used_bytes: MetricValue::Available(2 * GIB),
                vram_total_bytes: MetricValue::Unsupported,
                temperature_celsius: MetricValue::PermissionRestricted,
            }),
            disk: MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 1024,
                write_bytes_per_sec: 2048,
            }),
            network: MetricValue::PermissionRestricted,
            available_gpus: Vec::new(),
            available_nics: Vec::new(),
        };
        let layout1 = compute_compact_layout(&AppConfig::default(), Some(&snap_partial_gpu), false);
        assert_eq!(layout1.rings[0].primary_text, "25%");
        assert!(layout1.rings[0].sub_lines.is_empty());
        assert_eq!(layout1.rings[2].primary_text, "12%");
        // Partial VRAM and PermissionRestricted temp must silently hide (no N/A, no partial garbage).
        assert!(layout1.rings[2].sub_lines.is_empty());
        assert_eq!(
            layout1.io_pills[1].content,
            IoPillContent::Unavailable {
                primary: UNAVAILABLE_DASH,
                reason: Some("无权限"),
            }
        );

        // Case 2: GPU outer Available, but inner usage_percent PermissionRestricted while VRAM + temp Available.
        let snap_gpu_usage_restricted = MetricSnapshot {
            cpu: MetricValue::Unsupported,
            memory: MetricValue::PermissionRestricted,
            gpu: MetricValue::Available(GpuMetrics {
                active_gpu_id: Some("gpu-0".into()),
                active_gpu_name: Some("dGPU".into()),
                usage_percent: MetricValue::PermissionRestricted,
                vram_used_bytes: MetricValue::Available(4 * GIB),
                vram_total_bytes: MetricValue::Available(12 * GIB),
                temperature_celsius: MetricValue::Available(68.0),
            }),
            disk: MetricValue::Unsupported,
            network: MetricValue::Available(NetworkMetrics {
                download_bytes_per_sec: 10 * MIB,
                upload_bytes_per_sec: 5 * MIB,
            }),
            available_gpus: Vec::new(),
            available_nics: Vec::new(),
        };
        let layout2 = compute_compact_layout(
            &AppConfig::default(),
            Some(&snap_gpu_usage_restricted),
            false,
        );
        assert_eq!(layout2.rings[0].primary_text, UNAVAILABLE_DASH);
        assert_eq!(layout2.rings[1].primary_text, UNAVAILABLE_DASH);
        assert_eq!(layout2.rings[2].primary_text, UNAVAILABLE_DASH);
        assert_eq!(layout2.rings[2].progress, None);
        // Network remains live and unaffected by the other 4 degraded categories!
        assert_eq!(
            layout2.io_pills[1].content,
            IoPillContent::Rates {
                first_prefix: "↓",
                first_value: "10 MB/s".into(),
                second_prefix: "↑",
                second_value: "5.0 MB/s".into(),
            }
        );
        for text in layout1
            .all_rendered_texts()
            .into_iter()
            .chain(layout2.all_rendered_texts())
        {
            assert!(!text.contains("N/A"), "must never emit N/A, got: {text}");
        }
    }

    #[test]
    fn b03_extreme_and_non_finite_numeric_readings_never_panic_or_render_nan_or_inf() {
        // Direct formatter stress on extreme / non-finite values.
        let max_rate = format_throughput_bytes_per_sec(u64::MAX);
        assert!(max_rate.ends_with("MB/s"), "got {max_rate}");
        assert!(!max_rate.contains("NaN") && !max_rate.contains("inf"));

        for (used, total) in [(0, 0), (32 * GIB, 16 * GIB), (u64::MAX, u64::MAX), (u64::MAX, 0)] {
            let mem = format_memory_gb(used, total);
            assert!(mem.ends_with("GB"), "unexpected memory format: {mem}");
            assert!(!mem.contains("NaN") && !mem.contains("inf"));
        }

        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -100.0, 0.0] {
            let pct = format_percent(bad);
            assert!(!pct.contains("NaN") && !pct.contains("inf") && !pct.starts_with('-'));
            let frac = sanitize_percent_fraction(bad);
            assert!((0.0..=1.0).contains(&frac) && frac.is_finite());
        }
        assert_eq!(format_frequency_ghz(&MetricValue::Available(f32::NEG_INFINITY)), None);
        assert_eq!(format_frequency_ghz(&MetricValue::Available(-3.5)), None);
        if let Some(zero_freq) = format_frequency_ghz(&MetricValue::Available(0.0)) {
            assert!(
                !zero_freq.contains("NaN")
                    && !zero_freq.contains("inf")
                    && !zero_freq.starts_with('-'),
                "unexpected zero frequency format: {zero_freq}"
            );
        }
        assert_eq!(format_temperature_celsius(&MetricValue::Available(f32::NAN)), None);
        assert_eq!(
            format_temperature_celsius(&MetricValue::Available(f32::NEG_INFINITY)),
            None
        );
        assert_eq!(
            format_vram_gb(&MetricValue::Available(u64::MAX), &MetricValue::Available(0)),
            None
        );

        // Full layout with pathological extreme snapshot must stay finite & clean.
        let extreme = MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: f32::NAN,
                frequency_ghz: MetricValue::Available(f32::INFINITY),
            }),
            memory: MetricValue::Available(MemoryMetrics {
                usage_percent: f32::INFINITY,
                used_bytes: u64::MAX,
                total_bytes: 0,
            }),
            gpu: MetricValue::Available(GpuMetrics {
                active_gpu_id: Some("gpu-x".into()),
                active_gpu_name: Some("Extreme GPU".into()),
                usage_percent: MetricValue::Available(f32::NEG_INFINITY),
                vram_used_bytes: MetricValue::Available(u64::MAX),
                vram_total_bytes: MetricValue::Available(u64::MAX),
                temperature_celsius: MetricValue::Available(f32::NAN),
            }),
            disk: MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: u64::MAX,
                write_bytes_per_sec: 0,
            }),
            network: MetricValue::Available(NetworkMetrics {
                download_bytes_per_sec: 0,
                upload_bytes_per_sec: u64::MAX,
            }),
            available_gpus: Vec::new(),
            available_nics: Vec::new(),
        };

        let layout = compute_compact_layout(&AppConfig::default(), Some(&extreme), false);
        assert!(layout.card_height_dip.is_finite() && layout.card_height_dip > 0.0);
        for ring in &layout.rings {
            if let Some(p) = ring.progress {
                assert!(
                    (0.0..=1.0).contains(&p) && p.is_finite(),
                    "progress out of [0,1]: {p}"
                );
            }
        }
        for text in layout.all_rendered_texts() {
            assert!(!text.contains("NaN"), "rendered NaN: {text}");
            assert!(!text.contains("inf"), "rendered inf: {text}");
            assert!(!text.contains("N/A"), "rendered N/A: {text}");
        }
    }

    #[test]
    fn b04_stale_gpu_and_nic_selection_and_unicode_names_handled_safely_in_menu() {
        let gpus = vec![GpuDescriptor {
            id: "gpu-live".into(),
            name: "RTX 5090 🚀 显卡（主）".into(),
            is_discrete: true,
        }];
        let nics = vec![NicDescriptor {
            id: "nic-live".into(),
            name: "以太网 10GbE 🌐".into(),
            is_active: true,
        }];

        // Stale selection IDs that no longer exist in current snapshot.
        let stale_state = MenuState {
            config: AppConfig {
                selection: MetricsSelection {
                    gpu_id: Some("gpu-removed-999".into()),
                    nic_id: Some("nic-removed-999".into()),
                },
                ..AppConfig::default()
            },
            autostart: AutostartStatus::Disabled,
            compact_visible: true,
            available_gpus: &gpus,
            available_nics: &nics,
        };

        let entries = build_menu(&stale_state);
        assert!(!entries.is_empty());

        // Switching back to Auto from a stale ID must emit ConfigChanged with None.
        let reset_gpu = apply_menu_command(&stale_state, MenuCommand::SelectGpu(None));
        assert_eq!(reset_gpu.events.len(), 1);
        assert_eq!(reset_gpu.new_config.as_ref().unwrap().selection.gpu_id, None);

        let reset_nic = apply_menu_command(&stale_state, MenuCommand::SelectNic(None));
        assert_eq!(reset_nic.events.len(), 1);
        assert_eq!(reset_nic.new_config.as_ref().unwrap().selection.nic_id, None);

        // Selecting Unicode-named live GPU succeeds cleanly.
        let pick_unicode =
            apply_menu_command(&stale_state, MenuCommand::SelectGpu(Some("gpu-live".into())));
        assert_eq!(
            pick_unicode.new_config.as_ref().unwrap().selection.gpu_id.as_deref(),
            Some("gpu-live")
        );
        assert_eq!(pick_unicode.local_action, MenuLocalAction::None);

        // Stale selection with completely empty available lists must also not panic.
        let empty_lists_state = MenuState {
            available_gpus: &[],
            available_nics: &[],
            ..stale_state
        };
        let empty_entries = build_menu(&empty_lists_state);
        assert!(empty_entries.iter().any(|e| matches!(
            e,
            MenuEntry::Submenu { label, children } if label == "GPU" && children.len() == 1
        )));
    }

    #[test]
    fn b06_b07_empty_monitors_negative_coords_and_extreme_dpis_never_panic() {
        let primary = MonitorDescriptor {
            device_path: r"\\?\DISPLAY#PRIMARY".into(),
            is_primary: true,
            work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
            dpi: 96,
        };
        let high_dpi_neg = MonitorDescriptor {
            device_path: r"\\?\DISPLAY#HIDPI_NEG".into(),
            is_primary: false,
            work_area_px: PixelRect::from_ltrb(-3840, -2160, 0, 0),
            dpi: 240, // 250% scaling
        };
        let zero_dpi = MonitorDescriptor {
            device_path: r"\\?\DISPLAY#ZERO_DPI".into(),
            is_primary: false,
            work_area_px: PixelRect::from_ltrb(1920, 0, 3840, 1080),
            dpi: 0,
        };

        // 1. Empty monitor list must never panic on any placement function.
        let empty_resolved = resolve_placement(&[], None, (COMPACT_CARD_WIDTH_DIP, 180.0));
        assert!(empty_resolved.is_fallback);
        assert!(empty_resolved.rect_px.width > 0 && empty_resolved.rect_px.height > 0);
        let empty_snap = snap_drag_rect(
            &[],
            PixelRect {
                x: 50,
                y: 50,
                width: 288,
                height: 180,
            },
            false,
        );
        assert_eq!(empty_snap.anchor, EdgeAnchor::None);
        assert!(anchor_from_rect(&[], empty_snap.rect_px, EdgeAnchor::None).is_none());
        let empty_resized = resize_preserving_anchor(
            &[],
            empty_resolved.rect_px,
            None,
            true,
            (COMPACT_CARD_WIDTH_DIP, 220.0),
        );
        assert!(empty_resized.rect_px.height > 0);

        // 2. Zero-DPI monitor descriptor and DIP<->px conversions guard against division by zero.
        let monitors = vec![primary, high_dpi_neg, zero_dpi];
        let zero_dpi_anchor = DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#ZERO_DPI".into(),
            is_primary: false,
            offset_x_dip: 16.0,
            offset_y_dip: 16.0,
            anchor: EdgeAnchor::TopLeft,
        };
        let resolved_zero =
            resolve_placement(&monitors, Some(&zero_dpi_anchor), (COMPACT_CARD_WIDTH_DIP, 180.0));
        assert!(resolved_zero.dpi >= 1);
        assert!(resolved_zero.rect_px.width > 0);
        assert_eq!(dip_to_px(288.0, 240), 720);
        assert!((px_to_dip(720, 240) - 288.0).abs() < 1e-3);
        assert!(px_to_dip(288, 0).is_finite());
    }

    #[test]
    fn b07_non_finite_and_extreme_display_anchor_offsets_clamp_without_overflow() {
        let primary = MonitorDescriptor {
            device_path: r"\\?\DISPLAY#PRIMARY".into(),
            is_primary: true,
            work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
            dpi: 96,
        };
        let high_dpi_neg = MonitorDescriptor {
            device_path: r"\\?\DISPLAY#HIDPI_NEG".into(),
            is_primary: false,
            work_area_px: PixelRect::from_ltrb(-3840, -2160, 0, 0),
            dpi: 240,
        };
        let monitors = vec![primary, high_dpi_neg];

        // TOML 1.0 permits `nan`, `inf`, `-inf`, and large floats in `config.toml`;
        // DisplayAnchor clamping must sanitize and never panic with integer overflow.
        for edge in [
            EdgeAnchor::None,
            EdgeAnchor::Left,
            EdgeAnchor::Right,
            EdgeAnchor::Top,
            EdgeAnchor::Bottom,
            EdgeAnchor::TopLeft,
            EdgeAnchor::TopRight,
            EdgeAnchor::BottomLeft,
            EdgeAnchor::BottomRight,
        ] {
            for (ox, oy) in [
                (f32::NAN, f32::NAN),
                (f32::INFINITY, f32::NEG_INFINITY),
                (1e9, -1e9),
            ] {
                let anchor = DisplayAnchor {
                    monitor_device_path: r"\\?\DISPLAY#HIDPI_NEG".into(),
                    is_primary: false,
                    offset_x_dip: ox,
                    offset_y_dip: oy,
                    anchor: edge,
                };
                let resolved =
                    resolve_placement(&monitors, Some(&anchor), (COMPACT_CARD_WIDTH_DIP, 180.0));
                assert!(!resolved.is_fallback);
                assert_eq!(resolved.dpi, 240);
                // Must stay clamped within [-3840, 0) x [-2160, 0).
                assert!(
                    resolved.rect_px.x >= -3840 && resolved.rect_px.right() <= 0,
                    "edge={edge:?} ({ox},{oy}) escaped X bounds: {:?}",
                    resolved.rect_px
                );
                assert!(
                    resolved.rect_px.y >= -2160 && resolved.rect_px.bottom() <= 0,
                    "edge={edge:?} ({ox},{oy}) escaped Y bounds: {:?}",
                    resolved.rect_px
                );
            }
        }
    }

    #[test]
    fn b11_all_inventory_state_variants_cause_zero_compact_repaints_in_part1() {
        let (backend, log) = HarnessBackend::new();
        let tx = backend.sender();
        let inv_slot = OverwriteSlot::new(InventoryState::Loading);
        let inv_bg = Arc::clone(&inv_slot);

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            Arc::clone(&inv_slot) as Arc<dyn StateReadSlot<InventoryState>>,
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    for state in [
                        InventoryState::Loading,
                        InventoryState::Ready(HardwareInventory::default()),
                        InventoryState::Failed {
                            cached: None,
                            reason: "timeout".into(),
                        },
                        InventoryState::Failed {
                            cached: Some(HardwareInventory::default()),
                            reason: "wmi hung".into(),
                        },
                    ] {
                        inv_bg.store(state);
                        h.notify_inventory();
                        barrier(&tx);
                    }
                    h.request_exit();
                }));
            },
            |_| {},
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());

        // Only the single initial skeleton frame; inventory updates never trigger Compact View repaints.
        assert_eq!(log.scenes.lock().unwrap().len(), 1);
    }

    #[test]
    fn b12_tray_notice_utf16_fixed_buffer_boundaries_empty_long_cjk_and_interior_nul() {
        // Empty string -> NUL-terminated zero buffer.
        let empty: [u16; 64] = encode_utf16_fixed("");
        assert_eq!(empty[0], 0);
        assert!(empty.iter().all(|&u| u == 0));

        // Long CJK + emoji exceeding Win32 NOTIFYICONDATAW szInfoTitle (64) & szInfo (256).
        let long_title = "桌面监控控件通知🚀".repeat(20);
        let title_buf: [u16; 64] = encode_utf16_fixed(&long_title);
        assert_eq!(title_buf[63], 0, "szInfoTitle must be NUL-terminated");
        let title_len = title_buf.iter().position(|&u| u == 0).unwrap();
        assert!(
            String::from_utf16(&title_buf[..title_len]).is_ok(),
            "truncated szInfoTitle must remain valid UTF-16 without orphan surrogates"
        );

        let long_body = "配置已备份到 config.toml.bak ⚠️ ".repeat(30);
        let body_buf: [u16; 256] = encode_utf16_fixed(&long_body);
        assert_eq!(body_buf[255], 0, "szInfo must be NUL-terminated");
        let body_len = body_buf.iter().position(|&u| u == 0).unwrap();
        assert!(
            String::from_utf16(&body_buf[..body_len]).is_ok(),
            "truncated szInfo must remain valid UTF-16 without orphan surrogates"
        );

        // Interior NUL does not cause panics or out-of-bounds writes, and buffer stays NUL-terminated.
        let interior_nul: [u16; 16] = encode_utf16_fixed("hello\0world");
        assert_eq!(interior_nul[15], 0);
        assert!(String::from_utf16(&interior_nul).is_ok());
    }

    #[test]
    fn menu_outcome_sanity_check_no_spurious_events_for_unchanged_commands() {
        let state = MenuState {
            config: AppConfig::default(),
            autostart: AutostartStatus::Enabled,
            compact_visible: true,
            available_gpus: &[],
            available_nics: &[],
        };
        assert_eq!(
            apply_menu_command(&state, MenuCommand::SetTheme(ThemeMode::System)),
            MenuOutcome {
                new_config: None,
                events: Vec::new(),
                local_action: MenuLocalAction::None,
            }
        );
        assert_eq!(
            apply_menu_command(&state, MenuCommand::SetOpacity(OpacityPreset::Alpha85)),
            MenuOutcome {
                new_config: None,
                events: Vec::new(),
                local_action: MenuLocalAction::None,
            }
        );
    }
}
