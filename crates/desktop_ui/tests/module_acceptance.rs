//! Independent black-box module acceptance tests for `desktop_ui` (Part 1/2, #16 / #49; Part 2/2, #17 / #58).
//!
//! Covers gaps identified against the 4-dimensional `/test-module` verification matrix:
//! 1. Functional stories & edge boundaries (Part 1 Compact View & Part 2 Detail View)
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
    assert!(
        renderer_err
            .to_string()
            .contains("D3D11CreateDevice=E_FAIL")
    );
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

#[test]
fn c04_part2_detail_view_contract_types_and_events_compile_under_default_features() {
    use contracts::{
        CpuInventory, GpuInventory, LogicalVolumeInfo, MemoryInventory, MemoryModuleInfo,
        MotherboardBiosInventory, NetworkAdapterInventory, OsInventory, PhysicalDiskInfo,
        StorageInventory,
    };

    let full_inventory = HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 7 7800X3D".into()),
            manufacturer: Some("AuthenticAMD".into()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            base_clock_mhz: Some(4200),
            architecture: Some("x86_64".into()),
        },
        memory: MemoryInventory {
            total_bytes: Some(32 * 1024 * 1024 * 1024),
            modules: vec![MemoryModuleInfo {
                slot: Some("DIMM_A2".into()),
                manufacturer: Some("SK Hynix".into()),
                part_number: Some("HMCG78".into()),
                capacity_bytes: Some(16 * 1024 * 1024 * 1024),
                speed_mhz: Some(6000),
                memory_type: Some("DDR5".into()),
            }],
        },
        gpus: vec![GpuInventory {
            name: "NVIDIA GeForce RTX 4080".into(),
            vendor: Some("NVIDIA".into()),
            dedicated_vram_bytes: Some(16 * 1024 * 1024 * 1024),
            driver_version: Some("566.36".into()),
            is_discrete: true,
        }],
        motherboard_bios: MotherboardBiosInventory {
            board_manufacturer: Some("ASUSTeK".into()),
            board_product: Some("ROG B650".into()),
            board_version: Some("1.0".into()),
            bios_vendor: Some("AMI".into()),
            bios_version: Some("3024".into()),
            bios_release_date: Some("2024-08-12".into()),
        },
        storage: StorageInventory {
            disks: vec![PhysicalDiskInfo {
                model: "Samsung 990 PRO".into(),
                interface_type: Some("NVMe".into()),
                media_type: Some("SSD".into()),
                size_bytes: Some(2 * 1024 * 1024 * 1024 * 1024),
            }],
            volumes: vec![LogicalVolumeInfo {
                mount_point: "C:\\".into(),
                label: Some("OS".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 500 * 1024 * 1024 * 1024,
                free_bytes: 200 * 1024 * 1024 * 1024,
            }],
        },
        networks: vec![NetworkAdapterInventory {
            name: "Ethernet".into(),
            description: Some("Intel I225-V".into()),
            link_speed_mbps: Some(2500),
            is_connected: true,
        }],
        os: OsInventory {
            product_name: Some("Windows 11 Pro".into()),
            display_version: Some("24H2".into()),
            build_number: Some("26100".into()),
            architecture: Some("64-bit".into()),
        },
        partial_degradation_note: Some("SMBIOS partial".into()),
    };

    let inv_slot = OverwriteSlot::new(InventoryState::Ready(full_inventory.clone()));
    let inv_dyn: Arc<dyn StateReadSlot<InventoryState>> = Arc::clone(&inv_slot) as _;
    assert_eq!(inv_dyn.read_latest(), InventoryState::Ready(full_inventory));

    // All Part 2 Detail View UiEvents remain part of C-05@v1 consumed by C-04@v1.
    let detail_events = [
        UiEvent::RequestVolumeRefresh,
        UiEvent::RequestInventoryRefresh,
        UiEvent::CopyInventorySummary,
    ];
    assert_eq!(detail_events.len(), 3);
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
        encode_utf16_fixed, format_frequency_ghz, format_memory_gb, format_percent,
        format_temperature_celsius, format_throughput_bytes_per_sec, format_vram_gb, px_to_dip,
        resize_preserving_anchor, resolve_placement, run_host_with_backend,
        sanitize_percent_fraction, snap_drag_rect,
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
                            HarnessCmd::TrayRetryTick => dispatch_tray_retry_tick(self, controller),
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
            !events.iter().any(|ev| matches!(
                ev,
                UiEvent::RequestInventoryRefresh | UiEvent::CopyInventorySummary
            )),
            "opening Detail View must not emit full refresh or copy events"
        );
        assert_eq!(
            events.len(),
            2,
            "expected RequestVolumeRefresh + ConfigChanged, got {events:?}"
        );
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

        for (used, total) in [
            (0, 0),
            (32 * GIB, 16 * GIB),
            (u64::MAX, u64::MAX),
            (u64::MAX, 0),
        ] {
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
        assert_eq!(
            format_frequency_ghz(&MetricValue::Available(f32::NEG_INFINITY)),
            None
        );
        assert_eq!(format_frequency_ghz(&MetricValue::Available(-3.5)), None);
        if let Some(zero_freq) = format_frequency_ghz(&MetricValue::Available(0.0)) {
            assert!(
                !zero_freq.contains("NaN")
                    && !zero_freq.contains("inf")
                    && !zero_freq.starts_with('-'),
                "unexpected zero frequency format: {zero_freq}"
            );
        }
        assert_eq!(
            format_temperature_celsius(&MetricValue::Available(f32::NAN)),
            None
        );
        assert_eq!(
            format_temperature_celsius(&MetricValue::Available(f32::NEG_INFINITY)),
            None
        );
        assert_eq!(
            format_vram_gb(
                &MetricValue::Available(u64::MAX),
                &MetricValue::Available(0)
            ),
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
        assert_eq!(
            reset_gpu.new_config.as_ref().unwrap().selection.gpu_id,
            None
        );

        let reset_nic = apply_menu_command(&stale_state, MenuCommand::SelectNic(None));
        assert_eq!(reset_nic.events.len(), 1);
        assert_eq!(
            reset_nic.new_config.as_ref().unwrap().selection.nic_id,
            None
        );

        // Selecting Unicode-named live GPU succeeds cleanly.
        let pick_unicode = apply_menu_command(
            &stale_state,
            MenuCommand::SelectGpu(Some("gpu-live".into())),
        );
        assert_eq!(
            pick_unicode
                .new_config
                .as_ref()
                .unwrap()
                .selection
                .gpu_id
                .as_deref(),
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
        let resolved_zero = resolve_placement(
            &monitors,
            Some(&zero_dpi_anchor),
            (COMPACT_CARD_WIDTH_DIP, 180.0),
        );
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

// ===========================================================================
// Section 3: Part 2/2 Detail View Black-Box Acceptance Tests (#17 / #58)
// ===========================================================================

#[cfg(feature = "test-support")]
mod detail_view_part2_acceptance {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use contracts::{
        AppConfig, AutostartStatus, CpuInventory, DisplayAnchor, EdgeAnchor, GpuInventory,
        HardwareInventory, InventoryState, LogicalVolumeInfo, MemoryInventory, MemoryModuleInfo,
        MotherboardBiosInventory, NetworkAdapterInventory, OpacityPreset, OsInventory,
        PhysicalDiskInfo, StorageInventory, UiEvent,
    };
    use desktop_ui::UiError;
    use desktop_ui::test_support::{
        CompactScene, DETAIL_KV_ROW_HEIGHT_DIP, DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP,
        DETAIL_STATUS_FAILED, DETAIL_STATUS_FAILED_CACHED, DETAIL_WINDOW_HEIGHT_DIP,
        DETAIL_WINDOW_WIDTH_DIP, DetailBodyState, DetailCategory, DetailEntry, DetailKvRow,
        DetailScene, DetailStatePlaceholderKind, DetailViewModel, EMPTY_CATEGORY_PLACEHOLDER,
        HostBackend, HostController, MenuCommand, MonitorDescriptor, PixelRect, RenderError,
        UNAVAILABLE_DASH, VK_DOWN_CODE, VK_ESCAPE_CODE, VK_UP_CODE, VolumeBarTone, WHEEL_DELTA,
        WakeupMessage, WakeupPoster, WindowInfo, WorkAreaRect, center_rect_in_work_area,
        compute_detail_layout, compute_detail_layout_with_scroll, detail_close_button_rect,
        detail_copy_button_rect, detail_refresh_button_rect, dispatch_compact_click,
        dispatch_detail_close, dispatch_detail_dpi_changed, dispatch_detail_key_down,
        dispatch_detail_left_click, dispatch_detail_mouse_wheel, dispatch_device_change,
        dispatch_display_change, dispatch_menu_command, dispatch_wakeup, dispatch_work_area_change,
        format_detail_capacity_bytes, format_link_speed_mbps, format_volume_bar,
        resolve_detail_placement, run_host_with_backend,
    };

    use super::OverwriteSlot;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    #[derive(Clone, Debug, PartialEq)]
    enum Part2Op {
        RenderCompact,
        OpenDetail { rect: PixelRect, dpi: u32 },
        FocusDetail,
        RenderDetail(DetailCategory),
        ApplyDetailPlacement { rect: PixelRect, dpi: u32 },
        CloseDetail,
        RecreateRenderer,
        DestroyTray,
        DestroyRenderer,
        DestroyWindows,
    }

    enum Part2Cmd {
        Wakeup(WakeupMessage),
        ClickCompactDetail,
        Menu(MenuCommand),
        DetailLeftClick(f32, f32),
        DetailKeyDown(u16),
        DetailMouseWheel(i16),
        DetailDpiChanged { dpi: u32, rect: PixelRect },
        DetailClose,
        DeviceChange,
        DisplayChange(Vec<MonitorDescriptor>),
        WorkAreaChange,
        Inspect(Box<dyn FnOnce(&HostController) + Send>),
    }

    struct Part2Poster(Mutex<mpsc::Sender<Part2Cmd>>);

    impl WakeupPoster for Part2Poster {
        fn post(&self, msg: WakeupMessage) {
            let _ = self.0.lock().unwrap().send(Part2Cmd::Wakeup(msg));
        }

        fn cleanup_tray_best_effort(&self) {}
    }

    #[derive(Clone, Default)]
    struct Part2Faults {
        detail_open: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
        detail_render: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
        detail_placement: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
        recreate: Arc<Mutex<VecDeque<Result<(), UiError>>>>,
    }

    #[derive(Clone, Default)]
    struct Part2Log {
        ops: Arc<Mutex<Vec<Part2Op>>>,
        compact_renders: Arc<AtomicUsize>,
        detail_renders: Arc<AtomicUsize>,
        recreate_attempts: Arc<AtomicUsize>,
        destroyed_tray: Arc<AtomicBool>,
        destroyed_renderer: Arc<AtomicBool>,
        destroyed_windows: Arc<AtomicBool>,
    }

    struct Part2Backend {
        rx: mpsc::Receiver<Part2Cmd>,
        tx: mpsc::Sender<Part2Cmd>,
        poster: Arc<Part2Poster>,
        monitors: Vec<MonitorDescriptor>,
        faults: Part2Faults,
        log: Part2Log,
    }

    impl Part2Backend {
        fn new(monitors: Vec<MonitorDescriptor>) -> (Self, Part2Faults, Part2Log) {
            let (tx, rx) = mpsc::channel();
            let poster = Arc::new(Part2Poster(Mutex::new(tx.clone())));
            let faults = Part2Faults::default();
            let log = Part2Log::default();
            (
                Self {
                    rx,
                    tx,
                    poster,
                    monitors,
                    faults: faults.clone(),
                    log: log.clone(),
                },
                faults,
                log,
            )
        }

        fn sender(&self) -> mpsc::Sender<Part2Cmd> {
            self.tx.clone()
        }
    }

    impl HostBackend for Part2Backend {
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

        fn recreate_renderer(&mut self) -> Result<(), UiError> {
            self.log.recreate_attempts.fetch_add(1, Ordering::SeqCst);
            self.log.ops.lock().unwrap().push(Part2Op::RecreateRenderer);
            match self.faults.recreate.lock().unwrap().pop_front() {
                Some(res) => res,
                None => Ok(()),
            }
        }

        fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
            self.monitors.clone()
        }

        fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
            self.log.compact_renders.fetch_add(1, Ordering::SeqCst);
            self.log.ops.lock().unwrap().push(Part2Op::RenderCompact);
            Ok(())
        }

        fn show_compact_no_activate(&mut self) {}

        fn open_detail_window(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
            if let Some(res) = self.faults.detail_open.lock().unwrap().pop_front() {
                res?;
            }
            self.log
                .ops
                .lock()
                .unwrap()
                .push(Part2Op::OpenDetail { rect, dpi });
            Ok(())
        }

        fn focus_detail_window(&mut self) {
            self.log.ops.lock().unwrap().push(Part2Op::FocusDetail);
        }

        fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
            if let Some(res) = self.faults.detail_render.lock().unwrap().pop_front() {
                res?;
            }
            self.log.detail_renders.fetch_add(1, Ordering::SeqCst);
            self.log
                .ops
                .lock()
                .unwrap()
                .push(Part2Op::RenderDetail(scene.selected_category));
            Ok(())
        }

        fn apply_detail_placement(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
            if let Some(res) = self.faults.detail_placement.lock().unwrap().pop_front() {
                res?;
            }
            self.log
                .ops
                .lock()
                .unwrap()
                .push(Part2Op::ApplyDetailPlacement { rect, dpi });
            Ok(())
        }

        fn close_detail_window(&mut self) {
            self.log.ops.lock().unwrap().push(Part2Op::CloseDetail);
        }

        fn system_is_light_theme(&self) -> bool {
            false
        }

        fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
            self.poster.clone()
        }

        fn run_event_loop(&mut self, controller: &mut HostController) {
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                match self.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(cmd) => {
                        let quit = match cmd {
                            Part2Cmd::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                            Part2Cmd::ClickCompactDetail => {
                                let btn = controller.scene().layout.footer.detail_button.rect;
                                dispatch_compact_click(
                                    self,
                                    controller,
                                    btn.x + btn.width * 0.5,
                                    btn.y + btn.height * 0.5,
                                )
                            }
                            Part2Cmd::Menu(m) => dispatch_menu_command(self, controller, m),
                            Part2Cmd::DetailLeftClick(x, y) => {
                                dispatch_detail_left_click(self, controller, x, y)
                            }
                            Part2Cmd::DetailKeyDown(vk) => {
                                dispatch_detail_key_down(self, controller, vk)
                            }
                            Part2Cmd::DetailMouseWheel(delta) => {
                                dispatch_detail_mouse_wheel(self, controller, delta)
                            }
                            Part2Cmd::DetailDpiChanged { dpi, rect } => {
                                dispatch_detail_dpi_changed(self, controller, dpi, rect)
                            }
                            Part2Cmd::DetailClose => dispatch_detail_close(self, controller),
                            Part2Cmd::DeviceChange => {
                                dispatch_device_change(controller);
                                false
                            }
                            Part2Cmd::DisplayChange(next_monitors) => {
                                self.monitors = next_monitors;
                                dispatch_display_change(self, controller)
                            }
                            Part2Cmd::WorkAreaChange => dispatch_work_area_change(self, controller),
                            Part2Cmd::Inspect(f) => {
                                f(controller);
                                false
                            }
                        };
                        if quit {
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
            self.log.ops.lock().unwrap().push(Part2Op::DestroyTray);
        }

        fn destroy_renderer(&mut self) {
            self.log.destroyed_renderer.store(true, Ordering::SeqCst);
            self.log.ops.lock().unwrap().push(Part2Op::DestroyRenderer);
        }

        fn destroy_windows(&mut self) {
            self.log.destroyed_windows.store(true, Ordering::SeqCst);
            self.log.ops.lock().unwrap().push(Part2Op::DestroyWindows);
        }
    }

    fn inspect<T: Send + 'static>(
        tx: &mpsc::Sender<Part2Cmd>,
        f: impl FnOnce(&HostController) -> T + Send + 'static,
    ) -> T {
        let (res_tx, res_rx) = mpsc::channel();
        tx.send(Part2Cmd::Inspect(Box::new(move |ctrl| {
            let _ = res_tx.send(f(ctrl));
        })))
        .unwrap();
        res_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Part2Backend failed to respond to inspect")
    }

    fn primary_1080p() -> MonitorDescriptor {
        MonitorDescriptor {
            device_path: r"\\?\DISPLAY#PRIMARY".into(),
            is_primary: true,
            work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
            dpi: 96,
        }
    }

    fn secondary_1440p_144dpi() -> MonitorDescriptor {
        MonitorDescriptor {
            device_path: r"\\?\DISPLAY#SECONDARY".into(),
            is_primary: false,
            work_area_px: PixelRect::from_ltrb(1920, 0, 4480, 1400),
            dpi: 144,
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

    // -----------------------------------------------------------------------
    // Dimension 3: Declared Error Modes (`UiError`) when Detail View opens/is open
    // -----------------------------------------------------------------------

    #[test]
    fn part2_e01_e02_fatal_window_and_renderer_errors_during_detail_open_render_and_dpi_teardown_cleanly()
     {
        // Sub-case A: open_detail_window -> Fatal(WindowInitFailed) before window opens:
        // must keep Compact View alive without ghost open state or RequestVolumeRefresh,
        // and allow a subsequent open attempt to succeed cleanly.
        {
            let (backend, faults, _log) = Part2Backend::new(vec![primary_1080p()]);
            let tx = backend.sender();
            let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
            let events_cb = Arc::clone(&events);
            let events_bg = Arc::clone(&events);
            faults
                .detail_open
                .lock()
                .unwrap()
                .push_back(Err(RenderError::Fatal(UiError::WindowInitFailed(
                    "detail CreateWindowExW failed".into(),
                ))));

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
                        tx.send(Part2Cmd::ClickCompactDetail).unwrap();
                        assert!(
                            !inspect(&tx, |c| c.is_detail_open()),
                            "failed open_detail_window must not leave ghost open state"
                        );
                        assert!(
                            events_bg.lock().unwrap().is_empty(),
                            "must not emit RequestVolumeRefresh when open_detail_window failed"
                        );

                        // Retry opening succeeds cleanly once fault clears.
                        tx.send(Part2Cmd::ClickCompactDetail).unwrap();
                        assert!(inspect(&tx, |c| c.is_detail_open()));
                        h.request_exit();
                    }));
                },
                move |ev| events_cb.lock().unwrap().push(ev),
            );
            worker.unwrap().join().unwrap();
            assert!(res.is_ok());
            assert_eq!(*events.lock().unwrap(), vec![UiEvent::RequestVolumeRefresh]);
        }

        // Sub-case B: open_detail_window -> Fatal(RendererInitFailed) before window opens
        // keeps Compact View alive, then initial render_detail Fatal(RendererInitFailed)
        // after open_detail_window succeeds must close Detail View and exit with RendererInitFailed.
        {
            let (backend, faults, log) = Part2Backend::new(vec![primary_1080p()]);
            let tx = backend.sender();
            let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
            let events_cb = Arc::clone(&events);
            let events_bg = Arc::clone(&events);
            faults
                .detail_open
                .lock()
                .unwrap()
                .push_back(Err(RenderError::Fatal(UiError::RendererInitFailed(
                    "detail swapchain init failed".into(),
                ))));
            faults
                .detail_render
                .lock()
                .unwrap()
                .push_back(Err(RenderError::Fatal(UiError::RendererInitFailed(
                    "initial detail frame fatal".into(),
                ))));

            let mut worker = None;
            let err = run_host_with_backend(
                backend,
                AppConfig::default(),
                AutostartStatus::Disabled,
                OverwriteSlot::new(None),
                OverwriteSlot::new(InventoryState::Loading),
                |_handle| {
                    worker = Some(thread::spawn(move || {
                        // First open fails before HWND/surface completes -> host stays alive, closed.
                        tx.send(Part2Cmd::Menu(MenuCommand::OpenDetailView))
                            .unwrap();
                        assert!(!inspect(&tx, |c| c.is_detail_open()));
                        assert!(events_bg.lock().unwrap().is_empty());

                        // Second open creates window, then initial render_detail returns Fatal ->
                        // closes Detail View and exits host with RendererInitFailed.
                        tx.send(Part2Cmd::Menu(MenuCommand::OpenDetailView))
                            .unwrap();
                    }));
                },
                move |ev| events_cb.lock().unwrap().push(ev),
            )
            .expect_err("Fatal RendererInitFailed during initial render_detail must surface");
            worker.unwrap().join().unwrap();

            assert!(
                matches!(err, UiError::RendererInitFailed(ref s) if s.contains("initial detail frame fatal"))
            );
            assert!(
                events.lock().unwrap().is_empty(),
                "must not emit RequestVolumeRefresh when initial render_detail failed fatally"
            );
            assert!(log.destroyed_tray.load(Ordering::SeqCst));
            let ops = log.ops.lock().unwrap();
            let close_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::CloseDetail))
                .expect("Detail View must close on initial render_detail fatal error");
            let destroy_renderer_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::DestroyRenderer))
                .unwrap();
            let destroy_windows_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::DestroyWindows))
                .unwrap();
            assert!(close_idx < destroy_renderer_idx && destroy_renderer_idx < destroy_windows_idx);
        }

        // Sub-case C: Detail View is open; notify_inventory() -> render_detail Fatal(RendererInitFailed)
        {
            let (backend, faults, log) = Part2Backend::new(vec![primary_1080p()]);
            let tx = backend.sender();
            let inv_slot = OverwriteSlot::new(InventoryState::Loading);
            let inv_bg = Arc::clone(&inv_slot);
            let faults_bg = faults.clone();

            let mut worker = None;
            let err = run_host_with_backend(
                backend,
                AppConfig::default(),
                AutostartStatus::Disabled,
                OverwriteSlot::new(None),
                inv_slot,
                |handle| {
                    let h = handle.clone();
                    worker =
                        Some(thread::spawn(move || {
                            tx.send(Part2Cmd::ClickCompactDetail).unwrap();
                            assert!(inspect(&tx, |c| c.is_detail_open()));

                            faults_bg.detail_render.lock().unwrap().push_back(Err(
                                RenderError::Fatal(UiError::RendererInitFailed(
                                    "detail d2d fatal".into(),
                                )),
                            ));
                            inv_bg.store(InventoryState::Ready(HardwareInventory::default()));
                            h.notify_inventory();
                        }));
                },
                |_| {},
            )
            .expect_err("Fatal RendererInitFailed during render_detail must exit with error");
            worker.unwrap().join().unwrap();

            assert!(
                matches!(err, UiError::RendererInitFailed(ref s) if s.contains("detail d2d fatal"))
            );
            let ops = log.ops.lock().unwrap();
            let close_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::CloseDetail))
                .expect("open Detail View must close cleanly on fatal render_detail error");
            let destroy_renderer_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::DestroyRenderer))
                .unwrap();
            let destroy_windows_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::DestroyWindows))
                .unwrap();
            assert!(close_idx < destroy_renderer_idx && destroy_renderer_idx < destroy_windows_idx);
        }

        // Sub-case D: Detail View is open; WM_DPICHANGED -> apply_detail_placement Fatal(RendererInitFailed)
        {
            let (backend, faults, log) = Part2Backend::new(vec![primary_1080p()]);
            let tx = backend.sender();
            let faults_bg = faults.clone();

            let mut worker = None;
            let err = run_host_with_backend(
                backend,
                AppConfig::default(),
                AutostartStatus::Disabled,
                OverwriteSlot::new(None),
                OverwriteSlot::new(InventoryState::Loading),
                |_handle| {
                    worker = Some(thread::spawn(move || {
                        tx.send(Part2Cmd::ClickCompactDetail).unwrap();
                        assert!(inspect(&tx, |c| c.is_detail_open()));

                        faults_bg.detail_placement.lock().unwrap().push_back(Err(
                            RenderError::Fatal(UiError::RendererInitFailed(
                                "detail dpi fatal".into(),
                            )),
                        ));
                        tx.send(Part2Cmd::DetailDpiChanged {
                            dpi: 144,
                            rect: PixelRect {
                                x: 100,
                                y: 100,
                                width: 900,
                                height: 645,
                            },
                        })
                        .unwrap();
                    }));
                },
                |_| {},
            )
            .expect_err("Fatal RendererInitFailed during apply_detail_placement must surface");
            worker.unwrap().join().unwrap();

            assert!(
                matches!(err, UiError::RendererInitFailed(ref s) if s.contains("detail dpi fatal"))
            );
            let ops = log.ops.lock().unwrap();
            let close_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::CloseDetail))
                .expect("open Detail View must close cleanly on fatal DPI placement error");
            let destroy_renderer_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::DestroyRenderer))
                .unwrap();
            let destroy_windows_idx = ops
                .iter()
                .position(|op| matches!(op, Part2Op::DestroyWindows))
                .unwrap();
            assert!(close_idx < destroy_renderer_idx && destroy_renderer_idx < destroy_windows_idx);
        }
    }

    #[test]
    fn part2_e04_notify_inventory_device_lost_exhausts_at_three_and_closes_detail_before_teardown()
    {
        let (backend, faults, log) = Part2Backend::new(vec![primary_1080p()]);
        let tx = backend.sender();
        let inv_slot = OverwriteSlot::new(InventoryState::Loading);
        let inv_bg = Arc::clone(&inv_slot);
        let faults_bg = faults.clone();

        let mut worker = None;
        let err = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            inv_slot,
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    tx.send(Part2Cmd::Menu(MenuCommand::OpenDetailView))
                        .unwrap();
                    assert!(inspect(&tx, |c| c.is_detail_open()));

                    faults_bg.detail_render.lock().unwrap().push_back(Err(
                        RenderError::DeviceLost(
                            "DXGI_ERROR_DEVICE_REMOVED on inventory update".into(),
                        ),
                    ));
                    {
                        let mut rq = faults_bg.recreate.lock().unwrap();
                        rq.push_back(Err(UiError::RendererInitFailed("attempt 1".into())));
                        rq.push_back(Err(UiError::RendererInitFailed("attempt 2".into())));
                        rq.push_back(Err(UiError::RendererInitFailed("attempt 3".into())));
                    }

                    inv_bg.store(InventoryState::Ready(HardwareInventory::default()));
                    h.notify_inventory();
                }));
            },
            |_| {},
        )
        .expect_err("3 consecutive recreate failures from notify_inventory must exhaust");
        worker.unwrap().join().unwrap();

        assert!(matches!(err, UiError::DeviceLostExhausted));
        assert_eq!(log.recreate_attempts.load(Ordering::SeqCst), 3);
        let ops = log.ops.lock().unwrap();
        let close_idx = ops
            .iter()
            .position(|op| matches!(op, Part2Op::CloseDetail))
            .expect("Detail View must close on DeviceLostExhausted");
        let destroy_renderer_idx = ops
            .iter()
            .position(|op| matches!(op, Part2Op::DestroyRenderer))
            .unwrap();
        let destroy_windows_idx = ops
            .iter()
            .position(|op| matches!(op, Part2Op::DestroyWindows))
            .unwrap();
        assert!(close_idx < destroy_renderer_idx && destroy_renderer_idx < destroy_windows_idx);
    }

    // -----------------------------------------------------------------------
    // Dimension 1 & 2: Placement Non-Persistence, Opacity Independence,
    // Closed Stray Events, Device/Display Changes, & Notify Isolation
    // -----------------------------------------------------------------------

    #[test]
    fn part2_f02_f03_i02_i03_detail_placement_not_persisted_opacity_ignored_stray_closed_events_and_device_display_changes()
     {
        let monitors = vec![primary_1080p(), secondary_1440p_144dpi()];
        let (backend, _faults, log) = Part2Backend::new(monitors);
        let tx = backend.sender();
        let inv_slot = OverwriteSlot::new(InventoryState::Ready(HardwareInventory::default()));
        let inv_bg = Arc::clone(&inv_slot);
        let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let events_cb = Arc::clone(&events);
        let events_bg = Arc::clone(&events);
        let log_bg = log.clone();

        let initial_anchor = DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#SECONDARY".into(),
            is_primary: false,
            offset_x_dip: 24.0,
            offset_y_dip: 24.0,
            anchor: EdgeAnchor::TopLeft,
        };
        let initial_cfg = AppConfig {
            display_anchor: Some(initial_anchor.clone()),
            ..AppConfig::default()
        };

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            initial_cfg,
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            inv_slot,
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    // 1. Open Detail View on secondary 144 DPI monitor -> centered (900x645).
                    tx.send(Part2Cmd::ClickCompactDetail).unwrap();
                    let initial_rect = inspect(&tx, |c| c.detail_rect_px().unwrap());
                    assert_eq!(initial_rect.width, 900);
                    assert_eq!(initial_rect.height, 645);

                    // 2. Move/resize Detail View via WM_DPICHANGED to arbitrary coords;
                    //    must NOT mutate AppConfig.display_anchor or emit ConfigChanged.
                    let moved_rect = PixelRect {
                        x: 123,
                        y: 77,
                        width: 600,
                        height: 430,
                    };
                    tx.send(Part2Cmd::DetailDpiChanged {
                        dpi: 96,
                        rect: moved_rect,
                    })
                    .unwrap();
                    assert_eq!(inspect(&tx, |c| c.detail_rect_px()), Some(moved_rect));
                    assert_eq!(
                        inspect(&tx, |c| c.config().display_anchor.clone()),
                        Some(initial_anchor.clone())
                    );
                    assert!(
                        !events_bg
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|e| matches!(e, UiEvent::ConfigChanged(_))),
                        "Detail View movement/DPI changes must never emit ConfigChanged"
                    );

                    // 3. Cycle all 5 OpacityPresets while Detail View is open -> 0 Detail View renders!
                    let detail_renders_before_opacity =
                        log_bg.detail_renders.load(Ordering::SeqCst);
                    let compact_renders_before_opacity =
                        log_bg.compact_renders.load(Ordering::SeqCst);
                    for preset in [
                        OpacityPreset::Opaque100,
                        OpacityPreset::Alpha70,
                        OpacityPreset::Alpha50,
                        OpacityPreset::Alpha30,
                        OpacityPreset::Alpha85,
                    ] {
                        tx.send(Part2Cmd::Menu(MenuCommand::SetOpacity(preset)))
                            .unwrap();
                    }
                    inspect(&tx, |_| ());
                    assert_eq!(
                        log_bg.detail_renders.load(Ordering::SeqCst),
                        detail_renders_before_opacity,
                        "Detail View ignores OpacityPreset and must not redraw on opacity changes"
                    );
                    assert_eq!(
                        log_bg.compact_renders.load(Ordering::SeqCst),
                        compact_renders_before_opacity + 5
                    );

                    // 4. notify_inventory() while Detail View is open repaints Detail ONLY (0 Compact redraws).
                    let compact_before_inv = log_bg.compact_renders.load(Ordering::SeqCst);
                    let detail_before_inv = log_bg.detail_renders.load(Ordering::SeqCst);
                    let mut updated = HardwareInventory::default();
                    updated.cpu.name = Some("Updated CPU".into());
                    inv_bg.store(InventoryState::Ready(updated));
                    h.notify_inventory();
                    inspect(&tx, |_| ());
                    assert_eq!(
                        log_bg.compact_renders.load(Ordering::SeqCst),
                        compact_before_inv
                    );
                    assert_eq!(
                        log_bg.detail_renders.load(Ordering::SeqCst),
                        detail_before_inv + 1
                    );

                    // 5. WM_DEVICECHANGE & WM_DISPLAYCHANGE (secondary disconnects) & work-area change
                    //    keep open Detail View alive; WM_DEVICECHANGE emits DeviceTopologyChanged.
                    tx.send(Part2Cmd::DeviceChange).unwrap();
                    tx.send(Part2Cmd::DisplayChange(vec![primary_1080p()]))
                        .unwrap();
                    tx.send(Part2Cmd::WorkAreaChange).unwrap();
                    assert!(inspect(&tx, |c| c.is_detail_open()));
                    assert!(
                        events_bg
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|e| matches!(e, UiEvent::DeviceTopologyChanged))
                    );

                    // 6. Close Detail View; stray detail inputs while closed are complete no-ops.
                    tx.send(Part2Cmd::DetailKeyDown(VK_ESCAPE_CODE)).unwrap();
                    assert!(!inspect(&tx, |c| c.is_detail_open()));

                    let detail_renders_closed = log_bg.detail_renders.load(Ordering::SeqCst);
                    let events_before_stray = events_bg.lock().unwrap().len();
                    let copy_r = detail_copy_button_rect();
                    let refresh_r = detail_refresh_button_rect();
                    let close_r = detail_close_button_rect();
                    tx.send(Part2Cmd::DetailLeftClick(
                        copy_r.x + copy_r.width * 0.5,
                        copy_r.y + copy_r.height * 0.5,
                    ))
                    .unwrap();
                    tx.send(Part2Cmd::DetailLeftClick(
                        refresh_r.x + refresh_r.width * 0.5,
                        refresh_r.y + refresh_r.height * 0.5,
                    ))
                    .unwrap();
                    tx.send(Part2Cmd::DetailLeftClick(
                        close_r.x + close_r.width * 0.5,
                        close_r.y + close_r.height * 0.5,
                    ))
                    .unwrap();
                    tx.send(Part2Cmd::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                    tx.send(Part2Cmd::DetailKeyDown(VK_ESCAPE_CODE)).unwrap();
                    tx.send(Part2Cmd::DetailMouseWheel(-WHEEL_DELTA)).unwrap();
                    tx.send(Part2Cmd::DetailDpiChanged {
                        dpi: 192,
                        rect: PixelRect {
                            x: 0,
                            y: 0,
                            width: 1200,
                            height: 860,
                        },
                    })
                    .unwrap();
                    tx.send(Part2Cmd::DetailClose).unwrap();
                    assert!(!inspect(&tx, |c| c.is_detail_open()));
                    assert_eq!(
                        log_bg.detail_renders.load(Ordering::SeqCst),
                        detail_renders_closed
                    );
                    assert_eq!(events_bg.lock().unwrap().len(), events_before_stray);

                    // 7. Reopen after secondary disconnect -> re-centers cleanly on remaining PRIMARY
                    //    (does NOT remember earlier moved_rect).
                    tx.send(Part2Cmd::Menu(MenuCommand::OpenDetailView))
                        .unwrap();
                    let reopen_rect = inspect(&tx, |c| c.detail_rect_px().unwrap());
                    assert_eq!(
                        reopen_rect,
                        PixelRect {
                            x: (1920 - 600) / 2,
                            y: (1040 - 430) / 2,
                            width: 600,
                            height: 430,
                        }
                    );

                    h.request_exit();
                }));
            },
            move |ev| events_cb.lock().unwrap().push(ev),
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());
    }

    #[test]
    fn part2_f11_keyboard_clamps_at_last_category_and_ignores_unmapped_keys() {
        let (backend, _faults, log) = Part2Backend::new(vec![primary_1080p()]);
        let tx = backend.sender();
        let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let events_cb = Arc::clone(&events);
        let events_bg = Arc::clone(&events);
        let log_bg = log.clone();

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            OverwriteSlot::new(None),
            OverwriteSlot::new(InventoryState::Ready(HardwareInventory::default())),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    tx.send(Part2Cmd::Menu(MenuCommand::OpenDetailView))
                        .unwrap();
                    assert_eq!(
                        inspect(&tx, |c| c.detail_selected_category()),
                        Some(DetailCategory::Cpu)
                    );

                    // Step Down 6 times to reach Os (last of 7 categories).
                    for expected in &DetailCategory::ALL[1..] {
                        tx.send(Part2Cmd::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                        assert_eq!(
                            inspect(&tx, |c| c.detail_selected_category()),
                            Some(*expected)
                        );
                    }

                    // Extra Down at Os must clamp without redundant renders.
                    let renders_at_os = log_bg.detail_renders.load(Ordering::SeqCst);
                    tx.send(Part2Cmd::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                    tx.send(Part2Cmd::DetailKeyDown(VK_DOWN_CODE)).unwrap();
                    assert_eq!(
                        inspect(&tx, |c| c.detail_selected_category()),
                        Some(DetailCategory::Os)
                    );
                    assert_eq!(log_bg.detail_renders.load(Ordering::SeqCst), renders_at_os);

                    // Unmapped keys (Tab, Enter, Space, 'A') cause 0 renders, 0 events, and keep view open.
                    let events_before = events_bg.lock().unwrap().len();
                    for vkey in [0x09u16, 0x0D, 0x20, 0x41] {
                        tx.send(Part2Cmd::DetailKeyDown(vkey)).unwrap();
                    }
                    assert!(inspect(&tx, |c| c.is_detail_open()
                        && c.detail_selected_category() == Some(DetailCategory::Os)));
                    assert_eq!(log_bg.detail_renders.load(Ordering::SeqCst), renders_at_os);
                    assert_eq!(events_bg.lock().unwrap().len(), events_before);

                    // Up arrow steps back to Network cleanly.
                    tx.send(Part2Cmd::DetailKeyDown(VK_UP_CODE)).unwrap();
                    assert_eq!(
                        inspect(&tx, |c| c.detail_selected_category()),
                        Some(DetailCategory::Network)
                    );

                    h.request_exit();
                }));
            },
            move |ev| events_cb.lock().unwrap().push(ev),
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());
    }

    // -----------------------------------------------------------------------
    // Dimension 4: Consumed Contract (`C-05@v1`) Adversarial & Boundary Inputs
    // -----------------------------------------------------------------------

    #[test]
    fn part2_c03_capacity_link_speed_and_volume_bar_numerical_boundaries() {
        // 1. format_detail_capacity_bytes boundaries (exact 1024 GiB TB switch, integer vs decimal, u64::MAX).
        assert_eq!(format_detail_capacity_bytes(GIB), "1 GB");
        assert_eq!(format_detail_capacity_bytes(1023 * GIB), "1023 GB");
        assert_eq!(format_detail_capacity_bytes(1024 * GIB), "1 TB");
        assert_eq!(format_detail_capacity_bytes(1536 * GIB), "1.5 TB");
        assert_eq!(format_detail_capacity_bytes(2 * TIB), "2 TB");
        for extreme in [0u64, 1, 512 * MIB, u64::MAX] {
            let formatted = format_detail_capacity_bytes(extreme);
            assert!(
                !formatted.is_empty()
                    && !formatted.contains("NaN")
                    && !formatted.contains("inf")
                    && (formatted.ends_with("GB") || formatted.ends_with("TB")),
                "unexpected capacity format for {extreme}: {formatted:?}"
            );
        }

        // 2. format_link_speed_mbps boundaries.
        assert_eq!(format_link_speed_mbps(10), "10 Mbps");
        assert_eq!(format_link_speed_mbps(100), "100 Mbps");
        assert_eq!(format_link_speed_mbps(1000), "1 Gbps");
        assert_eq!(format_link_speed_mbps(2500), "2.5 Gbps");
        assert_eq!(format_link_speed_mbps(10_000), "10 Gbps");
        for extreme in [0u64, u64::MAX] {
            let speed = format_link_speed_mbps(extreme);
            assert!(
                !speed.is_empty() && !speed.contains("NaN") && !speed.contains("inf"),
                "unexpected link speed format for {extreme}: {speed:?}"
            );
        }

        // 3. Volume bar exact boundaries: 1024 GiB -> TB, 1023 GiB -> GB, <1 GiB, 74.99%, 89.99%, 100%, u64::MAX.
        let exact_1tb = format_volume_bar(&LogicalVolumeInfo {
            mount_point: "T:".into(),
            label: None,
            file_system: Some("NTFS".into()),
            total_bytes: 1024 * GIB,
            free_bytes: 512 * GIB,
        });
        assert_eq!(exact_1tb.usage_label, "已用 0.5 / 1 TB · 剩余 0.5 TB");
        assert_eq!(exact_1tb.tone, VolumeBarTone::Accent);

        let below_1tb = format_volume_bar(&LogicalVolumeInfo {
            mount_point: "U:".into(),
            label: None,
            file_system: None,
            total_bytes: 1023 * GIB,
            free_bytes: 500 * GIB,
        });
        assert!(below_1tb.usage_label.contains("/ 1023 GB"));

        let sub_gib = format_volume_bar(&LogicalVolumeInfo {
            mount_point: "V:".into(),
            label: None,
            file_system: Some("FAT32".into()),
            total_bytes: 512 * MIB,
            free_bytes: 256 * MIB,
        });
        assert!((sub_gib.fill_ratio - 0.5).abs() < 1e-4);
        assert_eq!(sub_gib.tone, VolumeBarTone::Accent);
        assert!(!sub_gib.usage_label.contains("NaN") && !sub_gib.usage_label.contains("inf"));

        let just_below_75 = format_volume_bar(&LogicalVolumeInfo {
            mount_point: "A:".into(),
            label: None,
            file_system: None,
            total_bytes: 10_000 * GIB,
            free_bytes: 2501 * GIB, // 74.99% used
        });
        assert_eq!(just_below_75.tone, VolumeBarTone::Accent);

        let just_below_90 = format_volume_bar(&LogicalVolumeInfo {
            mount_point: "B:".into(),
            label: None,
            file_system: None,
            total_bytes: 10_000 * GIB,
            free_bytes: 1001 * GIB, // 89.99% used
        });
        assert_eq!(just_below_90.tone, VolumeBarTone::Warning);

        let full_100 = format_volume_bar(&LogicalVolumeInfo {
            mount_point: "X:".into(),
            label: None,
            file_system: Some("NTFS".into()),
            total_bytes: 200 * GIB,
            free_bytes: 0,
        });
        assert_eq!(full_100.fill_ratio, 1.0);
        assert_eq!(full_100.tone, VolumeBarTone::Danger);

        for free in [0u64, u64::MAX / 2, u64::MAX] {
            let max_vol = format_volume_bar(&LogicalVolumeInfo {
                mount_point: "M:".into(),
                label: None,
                file_system: None,
                total_bytes: u64::MAX,
                free_bytes: free,
            });
            assert!(max_vol.fill_ratio.is_finite() && (0.0..=1.0).contains(&max_vol.fill_ratio));
            assert!(!max_vol.usage_label.contains("NaN") && !max_vol.usage_label.contains("inf"));
            assert_ne!(max_vol.usage_label, UNAVAILABLE_DASH);
        }
    }

    #[test]
    fn part2_c01_c02_c04_adversarial_sparse_blank_long_and_huge_hardware_inventory() {
        // 1. Blank/whitespace strings across all 7 categories must never panic and omit blanks cleanly.
        let blank_inv = HardwareInventory {
            cpu: CpuInventory {
                name: Some("".into()),
                manufacturer: Some("   ".into()),
                physical_cores: None,
                logical_processors: None,
                base_clock_mhz: None,
                architecture: Some("\t\n".into()),
            },
            memory: MemoryInventory {
                total_bytes: None,
                modules: vec![MemoryModuleInfo {
                    slot: Some("  ".into()),
                    manufacturer: Some("".into()),
                    part_number: Some("   ".into()),
                    capacity_bytes: None,
                    speed_mhz: None,
                    memory_type: Some("".into()),
                }],
            },
            gpus: vec![GpuInventory {
                name: "   ".into(),
                vendor: Some("".into()),
                dedicated_vram_bytes: None,
                driver_version: Some(" ".into()),
                is_discrete: false,
            }],
            motherboard_bios: MotherboardBiosInventory {
                board_manufacturer: Some("".into()),
                board_product: Some(" ".into()),
                board_version: Some("  ".into()),
                bios_vendor: Some("\t".into()),
                bios_version: Some("".into()),
                bios_release_date: Some(" ".into()),
            },
            storage: StorageInventory {
                disks: vec![PhysicalDiskInfo {
                    model: "   ".into(),
                    interface_type: Some("".into()),
                    media_type: Some(" ".into()),
                    size_bytes: None,
                }],
                volumes: Vec::new(),
            },
            networks: vec![NetworkAdapterInventory {
                name: " ".into(),
                description: Some("".into()),
                link_speed_mbps: None,
                is_connected: false,
            }],
            os: OsInventory {
                product_name: Some("".into()),
                display_version: Some(" ".into()),
                build_number: Some("  ".into()),
                architecture: Some("".into()),
            },
            partial_degradation_note: Some("   ".into()),
        };

        let blank_model = DetailViewModel::from_state(&InventoryState::Ready(blank_inv), None);
        assert!(blank_model.banners().is_empty());
        for cat in [
            DetailCategory::Cpu,
            DetailCategory::Memory,
            DetailCategory::MotherboardBios,
            DetailCategory::Storage,
            DetailCategory::Os,
        ] {
            let content = blank_model.category(cat);
            assert_eq!(content.empty_placeholder, Some(EMPTY_CATEGORY_PLACEHOLDER));
        }
        // Laying out every category on the blank inventory must never panic.
        for cat in DetailCategory::ALL {
            let layout = compute_detail_layout(&blank_model, cat);
            assert!(layout.content_height_dip.is_finite());
        }

        // 2. Partial combinations: logical-only CPU, single GPU / single disk, disks-only vs volumes-only.
        let partial_inv = HardwareInventory {
            cpu: CpuInventory {
                name: None,
                manufacturer: None,
                physical_cores: None,
                logical_processors: Some(12),
                base_clock_mhz: Some(0),
                architecture: None,
            },
            memory: MemoryInventory {
                total_bytes: None,
                modules: vec![MemoryModuleInfo {
                    slot: Some("A1".into()),
                    manufacturer: None,
                    part_number: None,
                    capacity_bytes: Some(16 * GIB),
                    speed_mhz: Some(0),
                    memory_type: Some("DDR5".into()),
                }],
            },
            gpus: vec![GpuInventory {
                name: "Intel UHD".into(),
                vendor: None,
                dedicated_vram_bytes: None,
                driver_version: None,
                is_discrete: false,
            }],
            storage: StorageInventory {
                disks: vec![PhysicalDiskInfo {
                    model: "Single NVMe".into(),
                    interface_type: None,
                    media_type: None,
                    size_bytes: Some(1024 * GIB),
                }],
                volumes: Vec::new(),
            },
            ..HardwareInventory::default()
        };
        let partial_model = DetailViewModel::from_state(&InventoryState::Ready(partial_inv), None);
        let cpu_rows = kv_rows(&partial_model.category(DetailCategory::Cpu).sections[0].entries);
        assert!(cpu_rows.contains(&("核心/线程", "12 线程")));
        let gpu_sections = &partial_model.category(DetailCategory::Gpu).sections;
        assert_eq!(gpu_sections.len(), 1);
        assert_eq!(
            gpu_sections[0].title, None,
            "single GPU must omit 'GPU 1' section title"
        );
        let storage_sections = &partial_model.category(DetailCategory::Storage).sections;
        assert_eq!(storage_sections.len(), 1);
        assert_eq!(storage_sections[0].title.as_deref(), Some("物理磁盘"));

        // 3. Blank / whitespace Failed.reason must remain valid in both cached=Some and cached=None.
        let failed_cached_blank = DetailViewModel::from_state(
            &InventoryState::Failed {
                cached: Some(HardwareInventory::default()),
                reason: "   ".into(),
            },
            None,
        );
        assert_eq!(
            failed_cached_blank.status_badge.label,
            DETAIL_STATUS_FAILED_CACHED
        );
        assert!(failed_cached_blank.can_copy);
        assert!(failed_cached_blank.can_refresh);
        let _ = compute_detail_layout(&failed_cached_blank, DetailCategory::Cpu);

        let failed_none_blank = DetailViewModel::from_state(
            &InventoryState::Failed {
                cached: None,
                reason: "".into(),
            },
            None,
        );
        assert_eq!(failed_none_blank.status_badge.label, DETAIL_STATUS_FAILED);
        assert!(!failed_none_blank.can_copy);
        assert!(failed_none_blank.can_refresh);
        assert!(matches!(
            failed_none_blank.body_state,
            DetailBodyState::Error { .. }
        ));
        let err_layout = compute_detail_layout(&failed_none_blank, DetailCategory::Cpu);
        assert_eq!(
            err_layout.state_placeholder.as_ref().map(|p| p.kind),
            Some(DetailStatePlaceholderKind::Error)
        );

        // 4. Massive inventory (32 DIMMs, 20 volumes, 500-char CJK/emoji strings) -> finite layout,
        //    fixed KV row heights, and scrollbar thumb >= minimum.
        let long_str = "超长硬件型号名称🚀Intel/AMD ".repeat(25);
        let huge_inv = HardwareInventory {
            cpu: CpuInventory {
                name: Some(long_str.clone()),
                manufacturer: Some(long_str.clone()),
                physical_cores: Some(64),
                logical_processors: Some(128),
                base_clock_mhz: Some(3800),
                architecture: Some(long_str.clone()),
            },
            memory: MemoryInventory {
                total_bytes: Some(32 * 32 * GIB),
                modules: (0..32)
                    .map(|i| MemoryModuleInfo {
                        slot: Some(format!("DIMM_{i:02}")),
                        manufacturer: Some(long_str.clone()),
                        part_number: Some(format!("PN-{i:04}")),
                        capacity_bytes: Some(32 * GIB),
                        speed_mhz: Some(6400),
                        memory_type: Some("DDR5".into()),
                    })
                    .collect(),
            },
            storage: StorageInventory {
                disks: vec![PhysicalDiskInfo {
                    model: long_str.clone(),
                    interface_type: Some("NVMe".into()),
                    media_type: Some("SSD".into()),
                    size_bytes: Some(4 * TIB),
                }],
                volumes: (0..20)
                    .map(|i| LogicalVolumeInfo {
                        mount_point: format!("{}:\\", (b'C' + (i as u8 % 24)) as char),
                        label: Some(long_str.clone()),
                        file_system: Some("NTFS".into()),
                        total_bytes: 2 * TIB,
                        free_bytes: ((i as u64 + 1) * 80 * GIB).min(2 * TIB),
                    })
                    .collect(),
            },
            partial_degradation_note: Some(long_str),
            ..HardwareInventory::default()
        };

        let huge_model = DetailViewModel::from_state(&InventoryState::Ready(huge_inv), None);
        for cat in DetailCategory::ALL {
            let layout = compute_detail_layout_with_scroll(&huge_model, cat, 999_999.0);
            assert!(layout.content_height_dip.is_finite());
            assert!(layout.max_scroll_dip.is_finite() && layout.max_scroll_dip >= 0.0);
            assert!((layout.scroll_offset_dip - layout.max_scroll_dip).abs() < 1e-4);
            for item in &layout.items {
                if let desktop_ui::test_support::DetailLayoutItem::KeyValue(row) = item {
                    assert!((row.row_rect.height - DETAIL_KV_ROW_HEIGHT_DIP).abs() < 1e-3);
                }
            }
            if let Some(sb) = layout.scrollbar {
                assert!(sb.thumb_rect.height >= DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP - 1e-3);
                assert!(sb.thumb_rect.bottom() <= sb.track_rect.bottom() + 1e-3);
            }
        }
    }

    #[test]
    fn part2_c05_adversarial_detail_placement_empty_monitors_zero_dpi_negative_coords_and_zero_work_area()
     {
        let compact = PixelRect {
            x: 100,
            y: 100,
            width: 288,
            height: 160,
        };

        // 1. Empty monitor slice must never panic and yields finite positive fallback at >= 96 DPI.
        for compact_visible in [true, false] {
            let (rect, dpi) = resolve_detail_placement(&[], compact, compact_visible);
            assert!(dpi >= 96);
            assert!(rect.width > 0 && rect.height > 0);
        }

        // 2. Negative-coordinate 288 DPI (300%) monitor centers exact 1800x1290 px inside negative bounds.
        let neg_hidpi = MonitorDescriptor {
            device_path: r"\\?\DISPLAY#NEG_300".into(),
            is_primary: false,
            work_area_px: PixelRect::from_ltrb(-3840, -2160, 0, 0),
            dpi: 288,
        };
        let compact_on_neg = PixelRect {
            x: -1000,
            y: -500,
            width: 864,
            height: 480,
        };
        let (neg_rect, neg_dpi) =
            resolve_detail_placement(&[primary_1080p(), neg_hidpi], compact_on_neg, true);
        assert_eq!(neg_dpi, 288);
        assert_eq!(neg_rect.width, 1800);
        assert_eq!(neg_rect.height, 1290);
        assert_eq!(neg_rect.x, -3840 + (3840 - 1800) / 2);
        assert_eq!(neg_rect.y, -2160 + (2160 - 1290) / 2);

        // 3. Zero and sub-96 DPI monitor descriptors normalize to 96 DPI (never collapsing to 6×4 px).
        for bad_dpi in [0u32, 48] {
            let low_dpi_mon = MonitorDescriptor {
                device_path: format!(r"\\?\DISPLAY#LOW_DPI_{bad_dpi}"),
                is_primary: true,
                work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
                dpi: bad_dpi,
            };
            let (z_rect, z_dpi) = resolve_detail_placement(&[low_dpi_mon], compact, true);
            assert_eq!(z_dpi, 96);
            assert_eq!(z_rect.width, 600);
            assert_eq!(z_rect.height, 430);
        }

        // 4. Zero-size and inverted work areas clamp cleanly without panic.
        for wa in [
            WorkAreaRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            WorkAreaRect {
                left: 500,
                top: 400,
                right: 200,
                bottom: 100,
            },
        ] {
            let r =
                center_rect_in_work_area(wa, DETAIL_WINDOW_WIDTH_DIP, DETAIL_WINDOW_HEIGHT_DIP, 96);
            assert_eq!(r.x, wa.left);
            assert_eq!(r.y, wa.top);
            assert_eq!(r.width, 600);
            assert_eq!(r.height, 430);
        }
    }
}
