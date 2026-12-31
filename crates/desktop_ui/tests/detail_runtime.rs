#![cfg(feature = "test-support")]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, DisplayAnchor, EdgeAnchor, InventoryState,
    MetricSnapshot, MetricValue, ThemeMode, UiEvent,
};
use desktop_ui::test_support::{
    CompactScene, DetailScene, HostBackend, HostController, MenuCommand, MonitorDescriptor,
    PixelRect, RenderError, ResolvedTheme, WakeupMessage, WakeupPoster, WindowInfo,
    dispatch_compact_click, dispatch_detail_close, dispatch_detail_dpi_changed,
    dispatch_display_power, dispatch_dpi_changed, dispatch_menu_command, dispatch_power_suspend,
    dispatch_session_lock, dispatch_setting_change, dispatch_wakeup, run_host_with_backend,
};
use desktop_ui::{StateReadSlot, UiError};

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

fn snapshot_with_cpu(usage: f32) -> MetricSnapshot {
    MetricSnapshot {
        cpu: MetricValue::Available(CpuMetrics {
            usage_percent: usage,
            frequency_ghz: MetricValue::Unsupported,
        }),
        memory: MetricValue::Unsupported,
        gpu: MetricValue::Unsupported,
        disk: MetricValue::Unsupported,
        network: MetricValue::Unsupported,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    }
}

fn monitor_primary_1080p_96dpi() -> MonitorDescriptor {
    MonitorDescriptor {
        device_path: r"\\?\DISPLAY#PRIMARY".into(),
        is_primary: true,
        work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
        dpi: 96,
    }
}

fn monitor_secondary_1440p_144dpi() -> MonitorDescriptor {
    MonitorDescriptor {
        device_path: r"\\?\DISPLAY#SECONDARY".into(),
        is_primary: false,
        work_area_px: PixelRect::from_ltrb(1920, 0, 4480, 1400),
        dpi: 144,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum RuntimeOp {
    RenderCompact(ResolvedTheme),
    OpenDetail { rect: PixelRect, dpi: u32 },
    FocusDetail,
    RenderDetail(ResolvedTheme),
    ApplyDetailPlacement { rect: PixelRect, dpi: u32 },
    CloseDetail,
    RecreateRenderer,
    DestroyTray,
    DestroyRenderer,
    DestroyWindows,
}

enum RuntimeCmd {
    Wakeup(WakeupMessage),
    ClickCompactDetail,
    Menu(MenuCommand),
    SettingChange { system_is_light: bool },
    DetailDpiChanged { dpi: u32, suggested_rect: PixelRect },
    CompactDpiChanged { dpi: u32, suggested_rect: PixelRect },
    DetailClose,
    SessionLock(bool),
    PowerSuspend(bool),
    DisplayPower(bool),
    Inspect(Box<dyn FnOnce(&HostController) + Send>),
}

struct RuntimePoster {
    tx: Mutex<mpsc::Sender<RuntimeCmd>>,
}

impl WakeupPoster for RuntimePoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(RuntimeCmd::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

#[derive(Clone, Default)]
struct RuntimeFaultQueues {
    compact_render: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    compact_placement: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    detail_open: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    detail_render: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    detail_placement: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    recreate: Arc<Mutex<VecDeque<Result<(), UiError>>>>,
}

#[derive(Clone, Default)]
struct RuntimeLog {
    ops: Arc<Mutex<Vec<RuntimeOp>>>,
    compact_scenes: Arc<Mutex<Vec<CompactScene>>>,
    detail_scenes: Arc<Mutex<Vec<DetailScene>>>,
    detail_placements: Arc<Mutex<Vec<(PixelRect, u32)>>>,
    recreate_count: Arc<AtomicUsize>,
    destroyed_tray: Arc<AtomicBool>,
    destroyed_renderer: Arc<AtomicBool>,
    destroyed_windows: Arc<AtomicBool>,
}

struct RuntimeFakeBackend {
    rx: mpsc::Receiver<RuntimeCmd>,
    tx: mpsc::Sender<RuntimeCmd>,
    poster: Arc<RuntimePoster>,
    monitors: Vec<MonitorDescriptor>,
    system_is_light: bool,
    faults: RuntimeFaultQueues,
    log: RuntimeLog,
}

impl RuntimeFakeBackend {
    fn new(monitors: Vec<MonitorDescriptor>) -> (Self, RuntimeFaultQueues, RuntimeLog) {
        let (tx, rx) = mpsc::channel();
        let poster = Arc::new(RuntimePoster {
            tx: Mutex::new(tx.clone()),
        });
        let faults = RuntimeFaultQueues::default();
        let log = RuntimeLog::default();
        (
            Self {
                rx,
                tx,
                poster,
                monitors,
                system_is_light: false,
                faults: faults.clone(),
                log: log.clone(),
            },
            faults,
            log,
        )
    }

    fn sender(&self) -> mpsc::Sender<RuntimeCmd> {
        self.tx.clone()
    }
}

impl HostBackend for RuntimeFakeBackend {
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
        self.log.recreate_count.fetch_add(1, Ordering::SeqCst);
        self.log
            .ops
            .lock()
            .unwrap()
            .push(RuntimeOp::RecreateRenderer);
        match self.faults.recreate.lock().unwrap().pop_front() {
            Some(res) => res,
            None => Ok(()),
        }
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        self.monitors.clone()
    }

    fn apply_window_placement(&mut self, _rect: PixelRect, _dpi: u32) -> Result<(), RenderError> {
        match self.faults.compact_placement.lock().unwrap().pop_front() {
            Some(res) => res,
            None => Ok(()),
        }
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
        if let Some(res) = self.faults.compact_render.lock().unwrap().pop_front() {
            res?;
        }
        self.log
            .ops
            .lock()
            .unwrap()
            .push(RuntimeOp::RenderCompact(scene.theme));
        self.log.compact_scenes.lock().unwrap().push(scene.clone());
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
            .push(RuntimeOp::OpenDetail { rect, dpi });
        Ok(())
    }

    fn focus_detail_window(&mut self) {
        self.log.ops.lock().unwrap().push(RuntimeOp::FocusDetail);
    }

    fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
        if let Some(res) = self.faults.detail_render.lock().unwrap().pop_front() {
            res?;
        }
        self.log
            .ops
            .lock()
            .unwrap()
            .push(RuntimeOp::RenderDetail(scene.theme));
        self.log.detail_scenes.lock().unwrap().push(scene.clone());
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
            .push(RuntimeOp::ApplyDetailPlacement { rect, dpi });
        self.log.detail_placements.lock().unwrap().push((rect, dpi));
        Ok(())
    }

    fn close_detail_window(&mut self) {
        self.log.ops.lock().unwrap().push(RuntimeOp::CloseDetail);
    }

    fn system_is_light_theme(&self) -> bool {
        self.system_is_light
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(cmd) => {
                    let exit = match cmd {
                        RuntimeCmd::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                        RuntimeCmd::ClickCompactDetail => {
                            let btn = controller.scene().layout.footer.detail_button.rect;
                            dispatch_compact_click(
                                self,
                                controller,
                                btn.x + btn.width * 0.5,
                                btn.y + btn.height * 0.5,
                            )
                        }
                        RuntimeCmd::Menu(command) => {
                            dispatch_menu_command(self, controller, command)
                        }
                        RuntimeCmd::SettingChange { system_is_light } => {
                            self.system_is_light = system_is_light;
                            dispatch_setting_change(self, controller)
                        }
                        RuntimeCmd::DetailDpiChanged {
                            dpi,
                            suggested_rect,
                        } => dispatch_detail_dpi_changed(self, controller, dpi, suggested_rect),
                        RuntimeCmd::CompactDpiChanged {
                            dpi,
                            suggested_rect,
                        } => dispatch_dpi_changed(self, controller, dpi, suggested_rect),
                        RuntimeCmd::DetailClose => dispatch_detail_close(self, controller),
                        RuntimeCmd::SessionLock(locked) => {
                            dispatch_session_lock(self, controller, locked)
                        }
                        RuntimeCmd::PowerSuspend(suspended) => {
                            dispatch_power_suspend(self, controller, suspended)
                        }
                        RuntimeCmd::DisplayPower(off) => {
                            dispatch_display_power(self, controller, off)
                        }
                        RuntimeCmd::Inspect(f) => {
                            f(controller);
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
        self.log.ops.lock().unwrap().push(RuntimeOp::DestroyTray);
    }

    fn destroy_renderer(&mut self) {
        self.log.destroyed_renderer.store(true, Ordering::SeqCst);
        self.log
            .ops
            .lock()
            .unwrap()
            .push(RuntimeOp::DestroyRenderer);
    }

    fn destroy_windows(&mut self) {
        self.log.destroyed_windows.store(true, Ordering::SeqCst);
        self.log.ops.lock().unwrap().push(RuntimeOp::DestroyWindows);
    }
}

fn inspect<T: Send + 'static>(
    tx: &mpsc::Sender<RuntimeCmd>,
    f: impl FnOnce(&HostController) -> T + Send + 'static,
) -> T {
    let (res_tx, res_rx) = mpsc::channel();
    tx.send(RuntimeCmd::Inspect(Box::new(move |ctrl| {
        let _ = res_tx.send(f(ctrl));
    })))
    .unwrap();
    res_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("host loop should respond to inspect")
}

// ---------------------------------------------------------------------------
// 1. Live theme switching: WM_SETTINGCHANGE + MenuCommand::SetTheme
// ---------------------------------------------------------------------------

#[test]
fn theme_setting_change_and_menu_set_theme_repaint_both_views_and_respect_explicit_modes() {
    let (backend, _faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(40.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let log_bg = log.clone();
    let mut worker = None;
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
                // Open Detail View while system is Dark.
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert_eq!(
                    inspect(&tx, |c| (
                        c.scene().theme,
                        c.detail_scene().map(|s| s.theme)
                    )),
                    (ResolvedTheme::Dark, Some(ResolvedTheme::Dark))
                );

                // 1. WM_SETTINGCHANGE -> system Light repaints BOTH Compact & Detail immediately.
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (
                        c.scene().theme,
                        c.detail_scene().map(|s| s.theme)
                    )),
                    (ResolvedTheme::Light, Some(ResolvedTheme::Light))
                );

                // Repeat WM_SETTINGCHANGE with unchanged Light -> zero extra renders.
                let counts_before_noop = (
                    log_bg.compact_scenes.lock().unwrap().len(),
                    log_bg.detail_scenes.lock().unwrap().len(),
                );
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(
                    (
                        log_bg.compact_scenes.lock().unwrap().len(),
                        log_bg.detail_scenes.lock().unwrap().len(),
                    ),
                    counts_before_noop
                );

                // 2. MenuCommand::SetTheme(Dark) -> explicit Dark repaints BOTH views.
                tx.send(RuntimeCmd::Menu(MenuCommand::SetTheme(ThemeMode::Dark)))
                    .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (
                        c.scene().theme,
                        c.detail_scene().map(|s| s.theme)
                    )),
                    (ResolvedTheme::Dark, Some(ResolvedTheme::Dark))
                );

                // 3. System flips Light -> Dark -> Light while ThemeMode::Dark: BOTH ignore it.
                let counts_in_explicit_dark = (
                    log_bg.compact_scenes.lock().unwrap().len(),
                    log_bg.detail_scenes.lock().unwrap().len(),
                );
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: false,
                })
                .unwrap();
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (
                        c.scene().theme,
                        c.detail_scene().map(|s| s.theme)
                    )),
                    (ResolvedTheme::Dark, Some(ResolvedTheme::Dark))
                );
                assert_eq!(
                    (
                        log_bg.compact_scenes.lock().unwrap().len(),
                        log_bg.detail_scenes.lock().unwrap().len(),
                    ),
                    counts_in_explicit_dark
                );

                // 4. MenuCommand::SetTheme(Light) -> explicit Light repaints BOTH views.
                tx.send(RuntimeCmd::Menu(MenuCommand::SetTheme(ThemeMode::Light)))
                    .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (
                        c.scene().theme,
                        c.detail_scene().map(|s| s.theme)
                    )),
                    (ResolvedTheme::Light, Some(ResolvedTheme::Light))
                );

                // System flips to Dark while ThemeMode::Light: BOTH ignore it (yet host tracks OS Dark).
                let counts_in_explicit_light = (
                    log_bg.compact_scenes.lock().unwrap().len(),
                    log_bg.detail_scenes.lock().unwrap().len(),
                );
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: false,
                })
                .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(
                    (
                        log_bg.compact_scenes.lock().unwrap().len(),
                        log_bg.detail_scenes.lock().unwrap().len(),
                    ),
                    counts_in_explicit_light
                );

                // 5. MenuCommand::SetTheme(System) -> adopts tracked OS Dark and repaints BOTH views.
                tx.send(RuntimeCmd::Menu(MenuCommand::SetTheme(ThemeMode::System)))
                    .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (
                        c.scene().theme,
                        c.detail_scene().map(|s| s.theme)
                    )),
                    (ResolvedTheme::Dark, Some(ResolvedTheme::Dark))
                );

                // 6. Hide Compact View; WM_SETTINGCHANGE -> Light repaints Detail immediately, defers Compact.
                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                let compact_before_hidden_flip = log_bg.compact_scenes.lock().unwrap().len();
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| c.detail_scene().map(|s| s.theme)),
                    Some(ResolvedTheme::Light)
                );
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before_hidden_flip,
                    "hidden Compact View must defer theme redraw until shown"
                );
                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                assert_eq!(inspect(&tx, |c| c.scene().theme), ResolvedTheme::Light);
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before_hidden_flip + 1
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "theme test failed: {res:?}");

    let compact_themes: Vec<ResolvedTheme> = log
        .compact_scenes
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.theme)
        .collect();
    let detail_themes: Vec<ResolvedTheme> = log
        .detail_scenes
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.theme)
        .collect();

    assert_eq!(
        compact_themes,
        vec![
            ResolvedTheme::Dark,  // initial startup
            ResolvedTheme::Light, // WM_SETTINGCHANGE -> Light
            ResolvedTheme::Dark,  // Menu SetTheme(Dark)
            ResolvedTheme::Light, // Menu SetTheme(Light)
            ResolvedTheme::Dark,  // Menu SetTheme(System) -> tracked OS Dark
            ResolvedTheme::Light, // unhide after hidden WM_SETTINGCHANGE -> Light
        ]
    );
    assert_eq!(
        detail_themes,
        vec![
            ResolvedTheme::Dark,  // initial open
            ResolvedTheme::Light, // WM_SETTINGCHANGE -> Light
            ResolvedTheme::Dark,  // Menu SetTheme(Dark)
            ResolvedTheme::Light, // Menu SetTheme(Light)
            ResolvedTheme::Dark,  // Menu SetTheme(System) -> tracked OS Dark
            ResolvedTheme::Light, // WM_SETTINGCHANGE -> Light while Compact hidden
        ]
    );
}

// ---------------------------------------------------------------------------
// 2. Per-Monitor DPI V2: non-96 DPI open & WM_DPICHANGED (+ DeviceLost recovery)
// ---------------------------------------------------------------------------

#[test]
fn detail_view_opens_at_secondary_144_dpi_and_handles_dpi_changed_with_device_lost_recovery() {
    let monitors = vec![
        monitor_primary_1080p_96dpi(),
        monitor_secondary_1440p_144dpi(),
    ];
    let (backend, faults, log) = RuntimeFakeBackend::new(monitors);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(25.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let log_bg = log.clone();
    let faults_bg = faults.clone();
    let mut worker = None;

    let initial_cfg = AppConfig {
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#SECONDARY".into(),
            is_primary: false,
            offset_x_dip: 32.0,
            offset_y_dip: 32.0,
            anchor: EdgeAnchor::TopLeft,
        }),
        ..AppConfig::default()
    };

    let res = run_host_with_backend(
        backend,
        initial_cfg,
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // WM_DPICHANGED while Detail View is closed must be a safe no-op.
                tx.send(RuntimeCmd::DetailDpiChanged {
                    dpi: 192,
                    suggested_rect: PixelRect {
                        x: 50,
                        y: 50,
                        width: 1200,
                        height: 860,
                    },
                })
                .unwrap();
                assert!(!inspect(&tx, |c| c.is_detail_open()));
                assert!(log_bg.detail_placements.lock().unwrap().is_empty());

                // 1. Open Detail View while Compact is on secondary 144 DPI monitor (150%):
                //    600x430 DIP -> 900x645 px centered in secondary work area [1920..4480, 0..1400].
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                let expected_open_rect = PixelRect {
                    x: 1920 + (2560 - 900) / 2,
                    y: (1400 - 645) / 2,
                    width: 900,
                    height: 645,
                };
                assert_eq!(
                    inspect(&tx, |c| (c.detail_rect_px(), c.detail_dpi())),
                    (Some(expected_open_rect), Some(144))
                );
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 1);

                // 2. Drag to 96 DPI monitor -> WM_DPICHANGED adopts suggested 600x430 rect & repaints.
                let suggested_96 = PixelRect {
                    x: 300,
                    y: 220,
                    width: 600,
                    height: 430,
                };
                tx.send(RuntimeCmd::DetailDpiChanged {
                    dpi: 96,
                    suggested_rect: suggested_96,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (c.detail_rect_px(), c.detail_dpi())),
                    (Some(suggested_96), Some(96))
                );
                assert_eq!(
                    *log_bg.detail_placements.lock().unwrap(),
                    vec![(suggested_96, 96)]
                );
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 2);

                // 3. Drag to 192 DPI (200%) monitor where apply_detail_placement hits DeviceLost:
                //    must recreate shared GPU devices, retry placement + render_detail, AND
                //    re-render Compact View so Compact View is not left blank!
                let compact_renders_before_loss = log_bg.compact_scenes.lock().unwrap().len();
                let suggested_192 = PixelRect {
                    x: 2100,
                    y: 120,
                    width: 1200,
                    height: 860,
                };
                faults_bg
                    .detail_placement
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_RESET".into(),
                    )));
                faults_bg.detail_placement.lock().unwrap().push_back(Ok(()));
                faults_bg
                    .recreate
                    .lock()
                    .unwrap()
                    .push_back(Err(UiError::RendererInitFailed(
                        "transient rebuild 1".into(),
                    )));
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));

                tx.send(RuntimeCmd::DetailDpiChanged {
                    dpi: 192,
                    suggested_rect: suggested_192,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (c.detail_rect_px(), c.detail_dpi())),
                    (Some(suggested_192), Some(192))
                );
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 2);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 3);
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_renders_before_loss + 1,
                    "Compact View must be re-rendered after Detail DPI DeviceLost recovery so it is not left blank"
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "DPI test failed: {res:?}");
}

// ---------------------------------------------------------------------------
// 3. Render Pause: lock / suspend / display-off with open Detail View
// ---------------------------------------------------------------------------

#[test]
fn render_pause_keeps_detail_view_open_with_zero_renders_and_repaints_fresh_state_on_resume() {
    let monitors = vec![
        monitor_primary_1080p_96dpi(),
        monitor_secondary_1440p_144dpi(),
    ];
    let (backend, _faults, log) = RuntimeFakeBackend::new(monitors);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(15.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

    let snap_bg = Arc::clone(&snap_slot);
    let inv_bg = Arc::clone(&inv_slot);
    let events_cb = Arc::clone(&events);
    let log_bg = log.clone();
    let mut worker = None;

    let res = run_host_with_backend(
        backend,
        AppConfig {
            theme: ThemeMode::System,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        Arc::clone(&inv_slot) as Arc<dyn StateReadSlot<InventoryState>>,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Open Detail View while active.
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 1);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 1);

                // Enter Render Pause via overlapping lock + suspend + display off.
                tx.send(RuntimeCmd::SessionLock(true)).unwrap();
                tx.send(RuntimeCmd::PowerSuspend(true)).unwrap();
                tx.send(RuntimeCmd::DisplayPower(true)).unwrap();
                assert!(inspect(&tx, |c| c.is_render_paused() && c.is_detail_open()));

                let inv_reads_before_pause_events = inv_bg.read_count();

                // While paused: system theme change, menu theme change, DPI change,
                // inventory wakeup, snapshot wakeup, and repeat focus MUST perform ZERO renders
                // and MUST NOT close Detail View.
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                tx.send(RuntimeCmd::Menu(MenuCommand::SetTheme(ThemeMode::Light)))
                    .unwrap();
                let dpi_rect = PixelRect {
                    x: 200,
                    y: 100,
                    width: 900,
                    height: 645,
                };
                tx.send(RuntimeCmd::DetailDpiChanged {
                    dpi: 144,
                    suggested_rect: dpi_rect,
                })
                .unwrap();
                snap_bg.set(Some(snapshot_with_cpu(77.0)));
                h.notify_snapshot();
                inv_bg.set(InventoryState::Failed {
                    cached: None,
                    reason: "paused update".into(),
                });
                h.notify_inventory();
                tx.send(RuntimeCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();

                let (paused, open, rect, dpi) = inspect(&tx, |c| {
                    (
                        c.is_render_paused(),
                        c.is_detail_open(),
                        c.detail_rect_px(),
                        c.detail_dpi(),
                    )
                });
                assert!(paused);
                assert!(open, "Detail View must remain open during Render Pause");
                assert_eq!(rect, Some(dpi_rect));
                assert_eq!(dpi, Some(144));
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    1,
                    "zero Compact renders during Render Pause"
                );
                assert_eq!(
                    log_bg.detail_scenes.lock().unwrap().len(),
                    1,
                    "zero Detail renders during Render Pause"
                );
                assert!(
                    !log_bg
                        .ops
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|op| matches!(op, RuntimeOp::CloseDetail)),
                    "Detail View must never be closed by Render Pause"
                );

                // Partial unpause (still locked) -> zero renders.
                tx.send(RuntimeCmd::PowerSuspend(false)).unwrap();
                tx.send(RuntimeCmd::DisplayPower(false)).unwrap();
                assert!(inspect(&tx, |c| c.is_render_paused()));
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 1);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 1);

                // Update inventory slot again right before unlock (without extra notify) to verify
                // resume actively polls inventory_slot alongside snapshot_slot.
                let inv_reads_before_resume = inv_bg.read_count();
                assert!(inv_reads_before_resume >= inv_reads_before_pause_events);
                inv_bg.set(InventoryState::Loading);

                // Final source clears -> leaves Render Pause, repaints BOTH Compact & Detail once
                // with latest Light theme, 77% CPU, 144 DPI, and fresh inventory poll!
                tx.send(RuntimeCmd::SessionLock(false)).unwrap();
                assert!(!inspect(&tx, |c| c.is_render_paused()));

                assert!(
                    inv_bg.read_count() > inv_reads_before_resume,
                    "exiting Render Pause must poll inventory_slot for up-to-date Detail View data"
                );
                let compact = log_bg.compact_scenes.lock().unwrap();
                let detail = log_bg.detail_scenes.lock().unwrap();
                assert_eq!(compact.len(), 2);
                assert_eq!(compact[1].theme, ResolvedTheme::Light);
                assert_eq!(compact[1].layout.rings[0].primary_text, "77%");
                assert_eq!(detail.len(), 2);
                assert_eq!(detail[1].theme, ResolvedTheme::Light);
                drop(compact);
                drop(detail);

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "Render Pause Detail test failed: {res:?}");

    let recorded_events = events.lock().unwrap();
    assert_eq!(recorded_events.len(), 4);
    assert_eq!(recorded_events[0], UiEvent::RequestVolumeRefresh);
    assert_eq!(
        recorded_events[1],
        UiEvent::PowerPauseChanged { paused: true }
    );
    assert!(matches!(
        recorded_events[2],
        UiEvent::ConfigChanged(ref cfg) if cfg.theme == ThemeMode::Light
    ));
    assert_eq!(
        recorded_events[3],
        UiEvent::PowerPauseChanged { paused: false }
    );
}

#[test]
fn opening_detail_view_while_paused_skips_draw_and_paints_on_resume_even_when_compact_hidden() {
    let (backend, _faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(33.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

    let events_cb = Arc::clone(&events);
    let log_bg = log.clone();
    let mut worker = None;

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
                // Hide Compact View, then enter Render Pause via display-off.
                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                tx.send(RuntimeCmd::DisplayPower(true)).unwrap();
                assert!(inspect(&tx, |c| !c.compact_visible() && c.is_render_paused()));

                // Open Detail View while paused -> opens cleanly, zero renders while paused!
                tx.send(RuntimeCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 0);
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 1);

                // System flips to Light while paused -> still zero renders.
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 0);

                // Display turns back on -> Compact stays hidden (no render), Detail paints Light once!
                tx.send(RuntimeCmd::DisplayPower(false)).unwrap();
                inspect(&tx, |_| ());
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 1);
                let detail = log_bg.detail_scenes.lock().unwrap();
                assert_eq!(detail.len(), 1);
                assert_eq!(detail[0].theme, ResolvedTheme::Light);
                drop(detail);

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "paused open test failed: {res:?}");
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            UiEvent::PowerPauseChanged { paused: true },
            UiEvent::RequestVolumeRefresh,
            UiEvent::PowerPauseChanged { paused: false },
        ]
    );
}

// ---------------------------------------------------------------------------
// 4. Unified Device-Lost Recovery across Compact View and Detail View
// ---------------------------------------------------------------------------

#[test]
fn device_lost_on_either_view_rebuilds_and_repaints_both_views_and_resets_shared_tracker() {
    let monitors = vec![monitor_primary_1080p_96dpi()];
    let (backend, faults, log) = RuntimeFakeBackend::new(monitors);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(20.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let snap_bg = Arc::clone(&snap_slot);
    let faults_bg = faults.clone();
    let log_bg = log.clone();
    let mut worker = None;

    let res = run_host_with_backend(
        backend,
        AppConfig {
            theme: ThemeMode::System,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Open Detail View (Dark).
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 1);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 1);

                // Burst 1 (Detail-originated): WM_SETTINGCHANGE -> Light; Compact renders OK (len=2),
                // Detail render_detail hits DeviceLost -> 2 recreate failures then 3rd succeeds ->
                // retries render_detail AND re-renders Compact (len=3), resetting tracker to 0.
                faults_bg
                    .detail_render
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "D2DERR_RECREATE_TARGET".into(),
                    )));
                faults_bg.detail_render.lock().unwrap().push_back(Ok(()));
                {
                    let mut rq = faults_bg.recreate.lock().unwrap();
                    rq.push_back(Err(UiError::RendererInitFailed("detail fail 1".into())));
                    rq.push_back(Err(UiError::RendererInitFailed("detail fail 2".into())));
                    rq.push_back(Ok(()));
                }
                tx.send(RuntimeCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 3);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 2);
                assert_eq!(
                    log_bg.detail_scenes.lock().unwrap().last().unwrap().theme,
                    ResolvedTheme::Light
                );
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    3,
                    "Detail-originated recovery must also re-render Compact View"
                );
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().last().unwrap().theme,
                    ResolvedTheme::Light
                );

                // Burst 2 (Compact-originated): snapshot update hits DeviceLost -> 2 recreate
                // failures then 3rd succeeds (proves Burst 1 reset shared DeviceRecoveryTracker!) ->
                // retries render_frame AND re-renders open Detail View!
                faults_bg
                    .compact_render
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_REMOVED".into(),
                    )));
                faults_bg.compact_render.lock().unwrap().push_back(Ok(()));
                {
                    let mut rq = faults_bg.recreate.lock().unwrap();
                    rq.push_back(Err(UiError::RendererInitFailed("compact fail 1".into())));
                    rq.push_back(Err(UiError::RendererInitFailed("compact fail 2".into())));
                    rq.push_back(Ok(()));
                }
                snap_bg.set(Some(snapshot_with_cpu(82.0)));
                h.notify_snapshot();
                inspect(&tx, |_| ());
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 6);
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 4);
                assert_eq!(
                    log_bg
                        .compact_scenes
                        .lock()
                        .unwrap()
                        .last()
                        .unwrap()
                        .layout
                        .rings[0]
                        .primary_text,
                    "82%"
                );
                assert_eq!(
                    log_bg.detail_scenes.lock().unwrap().len(),
                    3,
                    "Compact-originated recovery must also re-render open Detail View"
                );

                // Burst 3 (Compact WM_DPICHANGED placement DeviceLost): recovers and repaints both.
                faults_bg.compact_placement.lock().unwrap().push_back(Err(
                    RenderError::DeviceLost("DXGI_ERROR_DEVICE_RESET".into()),
                ));
                faults_bg
                    .compact_placement
                    .lock()
                    .unwrap()
                    .push_back(Ok(()));
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));
                tx.send(RuntimeCmd::CompactDpiChanged {
                    dpi: 144,
                    suggested_rect: PixelRect {
                        x: 100,
                        y: 100,
                        width: 432,
                        height: 240,
                    },
                })
                .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 7);
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 5);
                assert_eq!(
                    log_bg.detail_scenes.lock().unwrap().len(),
                    4,
                    "Compact placement DeviceLost recovery must also repaint open Detail View"
                );

                // Burst 4 (Detail-originated while Compact is hidden): must NOT paint hidden
                // Compact immediately, yet marks Compact surface dirty so unhide repaints it!
                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                let compact_before_hidden_recovery = log_bg.compact_scenes.lock().unwrap().len();
                faults_bg
                    .detail_render
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "D2DERR_RECREATE_TARGET".into(),
                    )));
                faults_bg.detail_render.lock().unwrap().push_back(Ok(()));
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));
                tx.send(RuntimeCmd::Menu(MenuCommand::SetTheme(ThemeMode::Dark)))
                    .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 8);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 5);
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before_hidden_recovery,
                    "hidden Compact View must not paint during Detail recovery"
                );

                // Show Compact View -> must immediately repaint its recreated swap chain!
                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                inspect(&tx, |_| ());
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before_hidden_recovery + 1,
                    "unhiding Compact View after Detail-originated recovery must repaint fresh surface"
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "unified recovery test failed: {res:?}");
}

#[test]
fn device_lost_during_open_detail_window_and_initial_render_recovers_cleanly() {
    let (backend, faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(50.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

    let events_cb = Arc::clone(&events);
    let faults_bg = faults.clone();
    let log_bg = log.clone();
    let mut worker = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Case A: DeviceLost during open_detail_window -> recreate_renderer -> retry open
                // + render_detail + re-render Compact -> focus + RequestVolumeRefresh once.
                faults_bg
                    .detail_open
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_REMOVED".into(),
                    )));
                faults_bg.detail_open.lock().unwrap().push_back(Ok(()));
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));

                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 1);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 1);
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    2,
                    "open_detail_window recovery must repaint Compact View"
                );

                // Close Detail View.
                tx.send(RuntimeCmd::DetailClose).unwrap();
                assert!(!inspect(&tx, |c| c.is_detail_open()));

                // Case B: open_detail_window succeeds, then initial render_detail hits DeviceLost ->
                // recreate_renderer rebuilds both views, retries render_detail WITHOUT re-calling
                // open_detail_window, and re-renders Compact View!
                faults_bg
                    .detail_render
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "D2DERR_RECREATE_TARGET".into(),
                    )));
                faults_bg.detail_render.lock().unwrap().push_back(Ok(()));
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));

                tx.send(RuntimeCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 2);
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 2);
                assert_eq!(log_bg.compact_scenes.lock().unwrap().len(), 3);

                let open_calls = log_bg
                    .ops
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|op| matches!(op, RuntimeOp::OpenDetail { .. }))
                    .count();
                assert_eq!(
                    open_calls, 2,
                    "initial render_detail recovery must reuse the opened detail window instead of calling open_detail_window again"
                );

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(
        res.is_ok(),
        "open_detail_window recovery test failed: {res:?}"
    );
    assert_eq!(
        *events.lock().unwrap(),
        vec![UiEvent::RequestVolumeRefresh, UiEvent::RequestVolumeRefresh]
    );
}

#[test]
fn mixed_compact_and_detail_consecutive_failures_exhaust_at_three_and_teardown_cleanly() {
    let (backend, faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(10.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let snap_bg = Arc::clone(&snap_slot);
    let faults_bg = faults.clone();
    let mut worker = None;

    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |_handle| {
            worker = Some(thread::spawn(move || {
                // Open Detail View so both views participate in unified recovery.
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));

                // Trigger Compact render DeviceLost, then alternate mixed failures across Compact & Detail:
                // - Initial attempt: Compact -> DeviceLost (starts recovery)
                // - Retry 1: recreate OK -> Compact OK -> Detail recovery render -> DeviceLost (failure 1/3)
                // - Retry 2: recreate OK -> Compact -> DeviceLost (failure 2/3)
                // - Retry 3: recreate OK -> Compact OK -> Detail recovery render -> DeviceLost (failure 3/3 -> Exhausted!)
                {
                    let mut cq = faults_bg.compact_render.lock().unwrap();
                    cq.push_back(Err(RenderError::DeviceLost("initial compact lost".into())));
                    cq.push_back(Ok(()));
                    cq.push_back(Err(RenderError::DeviceLost("retry 2 compact lost".into())));
                    cq.push_back(Ok(()));
                }
                {
                    let mut dq = faults_bg.detail_render.lock().unwrap();
                    dq.push_back(Err(RenderError::DeviceLost("retry 1 detail lost".into())));
                    dq.push_back(Err(RenderError::DeviceLost("retry 3 detail lost".into())));
                }

                snap_bg.set(Some(snapshot_with_cpu(91.0)));
                tx.send(RuntimeCmd::Wakeup(WakeupMessage::Snapshot))
                    .unwrap();
            }));
        },
        |_| {},
    )
    .expect_err("3 consecutive mixed Compact+Detail failures must exhaust");

    worker.unwrap().join().unwrap();
    assert!(matches!(err, UiError::DeviceLostExhausted));
    assert_eq!(log.recreate_count.load(Ordering::SeqCst), 3);
    assert!(log.destroyed_tray.load(Ordering::SeqCst));
    assert!(log.destroyed_renderer.load(Ordering::SeqCst));
    assert!(log.destroyed_windows.load(Ordering::SeqCst));

    let ops = log.ops.lock().unwrap();
    let close_idx = ops
        .iter()
        .position(|op| matches!(op, RuntimeOp::CloseDetail))
        .expect("open Detail View must be closed on DeviceLostExhausted teardown");
    let destroy_renderer_idx = ops
        .iter()
        .position(|op| matches!(op, RuntimeOp::DestroyRenderer))
        .expect("DestroyRenderer must run");
    let destroy_windows_idx = ops
        .iter()
        .position(|op| matches!(op, RuntimeOp::DestroyWindows))
        .expect("DestroyWindows must run");
    assert!(
        close_idx < destroy_renderer_idx && destroy_renderer_idx < destroy_windows_idx,
        "CloseDetail must run before DestroyRenderer and DestroyWindows; ops={ops:?}"
    );
}

#[test]
fn three_consecutive_detail_failures_exhaust_for_render_and_open_paths() {
    // Sub-case A: 3 consecutive recreate failures after Detail render DeviceLost.
    {
        let (backend, faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
        let tx = backend.sender();
        let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(15.0)));
        let inv_slot = CountingSlot::new(InventoryState::Loading);

        let faults_bg = faults.clone();
        let mut worker = None;
        let err = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            snap_slot,
            inv_slot,
            |_handle| {
                worker = Some(thread::spawn(move || {
                    tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                    assert!(inspect(&tx, |c| c.is_detail_open()));

                    faults_bg
                        .detail_render
                        .lock()
                        .unwrap()
                        .push_back(Err(RenderError::DeviceLost("detail lost".into())));
                    {
                        let mut rq = faults_bg.recreate.lock().unwrap();
                        rq.push_back(Err(UiError::RendererInitFailed("recreate 1".into())));
                        rq.push_back(Err(UiError::RendererInitFailed("recreate 2".into())));
                        rq.push_back(Err(UiError::RendererInitFailed("recreate 3".into())));
                    }

                    // Trigger Detail render via WM_DPICHANGED (Compact does not render first).
                    tx.send(RuntimeCmd::DetailDpiChanged {
                        dpi: 144,
                        suggested_rect: PixelRect {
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
        .expect_err("3 consecutive recreate failures from Detail must return DeviceLostExhausted");

        worker.unwrap().join().unwrap();
        assert!(matches!(err, UiError::DeviceLostExhausted));
        assert_eq!(log.recreate_count.load(Ordering::SeqCst), 3);

        let ops = log.ops.lock().unwrap();
        let close_idx = ops
            .iter()
            .position(|op| matches!(op, RuntimeOp::CloseDetail))
            .expect("Detail View must be destroyed before run_message_loop returns");
        let destroy_renderer_idx = ops
            .iter()
            .position(|op| matches!(op, RuntimeOp::DestroyRenderer))
            .unwrap();
        let destroy_windows_idx = ops
            .iter()
            .position(|op| matches!(op, RuntimeOp::DestroyWindows))
            .unwrap();
        assert!(close_idx < destroy_renderer_idx && destroy_renderer_idx < destroy_windows_idx);
    }

    // Sub-case B: 3 consecutive open_detail_window DeviceLost failures after recreate.
    {
        let (backend, faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
        let tx = backend.sender();
        let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(15.0)));
        let inv_slot = CountingSlot::new(InventoryState::Loading);
        let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

        let events_cb = Arc::clone(&events);
        let faults_bg = faults.clone();
        let mut worker = None;
        let err = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            snap_slot,
            inv_slot,
            |_handle| {
                worker = Some(thread::spawn(move || {
                    let mut oq = faults_bg.detail_open.lock().unwrap();
                    for i in 0..4 {
                        oq.push_back(Err(RenderError::DeviceLost(format!("open lost #{i}"))));
                    }
                    drop(oq);
                    tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                }));
            },
            move |ev| events_cb.lock().unwrap().push(ev),
        )
        .expect_err("persistent open_detail_window DeviceLost must exhaust at 3");

        worker.unwrap().join().unwrap();
        assert!(matches!(err, UiError::DeviceLostExhausted));
        assert_eq!(log.recreate_count.load(Ordering::SeqCst), 3);
        assert!(log.destroyed_renderer.load(Ordering::SeqCst));
        assert!(log.destroyed_windows.load(Ordering::SeqCst));
        assert!(
            events.lock().unwrap().is_empty(),
            "RequestVolumeRefresh must not be emitted when opening Detail View failed"
        );
    }
}

#[test]
fn theme_switch_with_compact_device_lost_renders_detail_once_with_new_theme() {
    let (backend, faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(45.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let faults_bg = faults.clone();
    let log_bg = log.clone();
    let mut worker = None;

    let res = run_host_with_backend(
        backend,
        AppConfig {
            theme: ThemeMode::Dark,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.detail_scenes.lock().unwrap().len(), 1);

                // Compact hits DeviceLost during MenuCommand::SetTheme(Light).
                faults_bg
                    .compact_render
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "D2DERR_RECREATE_TARGET".into(),
                    )));
                faults_bg.compact_render.lock().unwrap().push_back(Ok(()));
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));

                tx.send(RuntimeCmd::Menu(MenuCommand::SetTheme(ThemeMode::Light)))
                    .unwrap();
                inspect(&tx, |_| ());

                let detail_themes: Vec<ResolvedTheme> = log_bg
                    .detail_scenes
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|s| s.theme)
                    .collect();
                assert_eq!(
                    detail_themes,
                    vec![ResolvedTheme::Dark, ResolvedTheme::Light],
                    "Detail View must render exactly once with the new Light theme during Compact recovery"
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "theme switch recovery test failed: {res:?}");
}

#[test]
fn open_detail_window_device_lost_then_fatal_repaints_compact_and_keeps_host_alive() {
    let (backend, faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(38.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

    let events_cb = Arc::clone(&events);
    let faults_bg = faults.clone();
    let log_bg = log.clone();
    let mut worker = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Case 1: Compact View visible; open_detail_window returns [DeviceLost, Fatal(WindowInitFailed)].
                // recreate_renderer() rebuilt Compact View's swap chain blank, so Compact View MUST be repainted
                // while Detail View stays closed and the host remains alive.
                let compact_before = log_bg.compact_scenes.lock().unwrap().len();
                {
                    let mut oq = faults_bg.detail_open.lock().unwrap();
                    oq.push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_REMOVED".into(),
                    )));
                    oq.push_back(Err(RenderError::Fatal(UiError::WindowInitFailed(
                        "CreateWindowExW failed after recreate".into(),
                    ))));
                }
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));

                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(
                    !inspect(&tx, |c| c.is_detail_open()),
                    "Detail View must remain closed after non-device-lost open failure"
                );
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 1);
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before + 1,
                    "Compact View must be repainted after recreate_renderer() even when retry open_detail_window fails with Fatal"
                );

                // Case 2: Compact View hidden; open_detail_window returns [DeviceLost, Fatal(WindowInitFailed)].
                // Must NOT paint while hidden, yet must mark surface dirty so unhide repaints the recreated swap chain.
                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                assert!(!inspect(&tx, |c| c.compact_visible()));
                let compact_before_hidden = log_bg.compact_scenes.lock().unwrap().len();
                {
                    let mut oq = faults_bg.detail_open.lock().unwrap();
                    oq.push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_RESET".into(),
                    )));
                    oq.push_back(Err(RenderError::Fatal(UiError::WindowInitFailed(
                        "CreateWindowExW failed while hidden".into(),
                    ))));
                }
                faults_bg.recreate.lock().unwrap().push_back(Ok(()));

                tx.send(RuntimeCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                assert!(!inspect(&tx, |c| c.is_detail_open()));
                assert_eq!(log_bg.recreate_count.load(Ordering::SeqCst), 2);
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before_hidden,
                    "hidden Compact View must defer repaint until shown"
                );

                tx.send(RuntimeCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                assert!(inspect(&tx, |c| c.compact_visible()));
                assert_eq!(
                    log_bg.compact_scenes.lock().unwrap().len(),
                    compact_before_hidden + 1,
                    "unhiding Compact View must repaint its recreated swap chain"
                );

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(
        res.is_ok(),
        "host must remain alive after recoverable open failure: {res:?}"
    );
    assert!(
        events.lock().unwrap().is_empty(),
        "RequestVolumeRefresh must not be emitted when open_detail_window fails"
    );
}

#[test]
fn detail_dpi_changed_recomputes_exact_600x430_dip_dimensions_preserving_origin() {
    let (backend, _faults, log) = RuntimeFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
    let tx = backend.sender();
    let snap_slot = CountingSlot::new(Some(snapshot_with_cpu(22.0)));
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let log_bg = log.clone();
    let mut worker = None;

    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                tx.send(RuntimeCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));

                // Stale 96-DPI 600x430 suggested rect carried into a 144-DPI WM_DPICHANGED
                // (e.g. null lParam fallback or fractional-DPI rounding drift):
                // must preserve (x, y) origin and recompute exact 900x645 px for 600x430 DIP @ 144 DPI.
                let stale_suggested = PixelRect {
                    x: 250,
                    y: 180,
                    width: 600,
                    height: 430,
                };
                let expected_144 = PixelRect {
                    x: 250,
                    y: 180,
                    width: 900,
                    height: 645,
                };
                tx.send(RuntimeCmd::DetailDpiChanged {
                    dpi: 144,
                    suggested_rect: stale_suggested,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (c.detail_rect_px(), c.detail_dpi())),
                    (Some(expected_144), Some(144))
                );

                // Sub-96 DPI (e.g. 0) with bogus tiny rect normalizes to 96 DPI and exact 600x430 px.
                let expected_96 = PixelRect {
                    x: 100,
                    y: 90,
                    width: 600,
                    height: 430,
                };
                tx.send(RuntimeCmd::DetailDpiChanged {
                    dpi: 0,
                    suggested_rect: PixelRect {
                        x: 100,
                        y: 90,
                        width: 10,
                        height: 10,
                    },
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| (c.detail_rect_px(), c.detail_dpi())),
                    (Some(expected_96), Some(96))
                );

                assert_eq!(
                    *log_bg.detail_placements.lock().unwrap(),
                    vec![(expected_144, 144), (expected_96, 96)]
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok(), "detail DPI exact size test failed: {res:?}");
}
