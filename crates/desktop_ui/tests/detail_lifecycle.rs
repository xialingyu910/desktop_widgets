#![cfg(feature = "test-support")]

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, DisplayAnchor, EdgeAnchor, InventoryState, OpacityPreset,
    ThemeMode, UiEvent,
};
use desktop_ui::test_support::{
    CompactScene, DETAIL_CLOSE_BUTTON_SIZE_DIP, DETAIL_HEADER_HEIGHT_DIP, DETAIL_WINDOW_HEIGHT_DIP,
    DETAIL_WINDOW_WIDTH_DIP, DetailHitZone, DetailScene, DetailWindowHitTest, HostBackend,
    HostController, MenuCommand, MonitorDescriptor, PixelRect, RenderError, ResolvedTheme,
    VK_ESCAPE_CODE, WakeupMessage, WakeupPoster, WindowInfo, WorkAreaRect,
    center_rect_in_work_area, detail_close_button_rect, detail_header_rect, detail_hit_test,
    detail_window_hit_test, dispatch_compact_click, dispatch_detail_close,
    dispatch_detail_key_down, dispatch_detail_left_click, dispatch_end_session,
    dispatch_menu_command, dispatch_setting_change, dispatch_wakeup, resolve_detail_placement,
    run_host_with_backend,
};
use desktop_ui::{StateReadSlot, UiError};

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

#[test]
fn detail_geometry_constants_and_hit_zones_match_spec() {
    assert!((DETAIL_WINDOW_WIDTH_DIP - 600.0).abs() < 1e-3);
    assert!((DETAIL_WINDOW_HEIGHT_DIP - 430.0).abs() < 1e-3);
    const {
        assert!(DETAIL_HEADER_HEIGHT_DIP > DETAIL_CLOSE_BUTTON_SIZE_DIP);
    }

    let header = detail_header_rect();
    assert!((header.x - 0.0).abs() < 1e-3);
    assert!((header.y - 0.0).abs() < 1e-3);
    assert!((header.width - 600.0).abs() < 1e-3);
    assert!((header.height - DETAIL_HEADER_HEIGHT_DIP).abs() < 1e-3);

    let close = detail_close_button_rect();
    assert!(close.x >= 0.0 && close.right() <= 600.0);
    assert!(close.y >= 0.0 && close.bottom() <= header.bottom());

    // Header drag area (left of close button) -> HeaderDrag / Caption.
    assert_eq!(detail_hit_test(120.0, 20.0), DetailHitZone::HeaderDrag);
    assert_eq!(
        detail_window_hit_test(120.0, 20.0),
        DetailWindowHitTest::Caption
    );

    // Close button center -> CloseButton / Client (so clicks work instead of dragging).
    let cx = close.x + close.width * 0.5;
    let cy = close.y + close.height * 0.5;
    assert_eq!(detail_hit_test(cx, cy), DetailHitZone::CloseButton);
    assert_eq!(detail_window_hit_test(cx, cy), DetailWindowHitTest::Client);

    // Body below header -> Body / Client.
    assert_eq!(detail_hit_test(200.0, 200.0), DetailHitZone::Body);
    assert_eq!(
        detail_window_hit_test(200.0, 200.0),
        DetailWindowHitTest::Client
    );

    // Outside window -> Outside / Client.
    assert_eq!(detail_hit_test(-1.0, 10.0), DetailHitZone::Outside);
    assert_eq!(detail_hit_test(605.0, 10.0), DetailHitZone::Outside);
    assert_eq!(detail_hit_test(100.0, 435.0), DetailHitZone::Outside);

    let scene = DetailScene::new(ResolvedTheme::Dark);
    assert!((scene.width_dip - 600.0).abs() < 1e-3);
    assert!((scene.height_dip - 430.0).abs() < 1e-3);
    assert_eq!(scene.theme, ResolvedTheme::Dark);
    assert_eq!(scene.close_button_rect, close);
}

#[test]
fn center_rect_scales_with_dpi_and_clamps_small_work_areas() {
    let wa = WorkAreaRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let rect_96 = center_rect_in_work_area(wa, 600.0, 430.0, 96);
    assert_eq!(rect_96.width, 600);
    assert_eq!(rect_96.height, 430);
    assert_eq!(rect_96.x, (1920 - 600) / 2);
    assert_eq!(rect_96.y, (1040 - 430) / 2);

    // 150% DPI (144) -> 900 x 645 px.
    let wa_sec = WorkAreaRect {
        left: 1920,
        top: 0,
        right: 4480,
        bottom: 1400,
    };
    let rect_144 = center_rect_in_work_area(wa_sec, 600.0, 430.0, 144);
    assert_eq!(rect_144.width, 900);
    assert_eq!(rect_144.height, 645);
    assert_eq!(rect_144.x, 1920 + (2560 - 900) / 2);
    assert_eq!(rect_144.y, (1400 - 645) / 2);

    // Tiny work area clamps top-left to work area origin instead of going negative.
    let tiny = WorkAreaRect {
        left: 100,
        top: 50,
        right: 500,
        bottom: 350,
    };
    let clamped = center_rect_in_work_area(tiny, 600.0, 430.0, 96);
    assert_eq!(clamped.x, 100);
    assert_eq!(clamped.y, 50);
    assert_eq!(clamped.width, 600);
    assert_eq!(clamped.height, 430);
}

#[test]
fn resolve_detail_placement_uses_compact_monitor_when_visible_and_primary_when_hidden() {
    let monitors = vec![
        monitor_primary_1080p_96dpi(),
        monitor_secondary_1440p_144dpi(),
    ];
    let compact_on_secondary = PixelRect {
        x: 3800,
        y: 120,
        width: 432,
        height: 240,
    };

    // Visible Compact View on secondary 144 DPI monitor -> Detail View centers on secondary at 144 DPI.
    let (rect_vis, dpi_vis) = resolve_detail_placement(&monitors, compact_on_secondary, true);
    assert_eq!(dpi_vis, 144);
    assert_eq!(rect_vis.width, 900);
    assert_eq!(rect_vis.height, 645);
    assert_eq!(rect_vis.x, 1920 + (2560 - 900) / 2);
    assert_eq!(rect_vis.y, (1400 - 645) / 2);

    // Hidden Compact View (still at secondary coords) -> Detail View centers on primary at 96 DPI.
    let (rect_hid, dpi_hid) = resolve_detail_placement(&monitors, compact_on_secondary, false);
    assert_eq!(dpi_hid, 96);
    assert_eq!(rect_hid.width, 600);
    assert_eq!(rect_hid.height, 430);
    assert_eq!(rect_hid.x, (1920 - 600) / 2);
    assert_eq!(rect_hid.y, (1040 - 430) / 2);
}


// ---------------------------------------------------------------------------
// Slice 2: Fake-backend lifecycle, single-instance, independence & teardown
// ---------------------------------------------------------------------------

struct StaticSlot<T>(T);

impl<T: Clone + Send + Sync + 'static> StaticSlot<T> {
    fn arc(value: T) -> Arc<dyn StateReadSlot<T>> {
        Arc::new(Self(value))
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for StaticSlot<T> {
    fn read_latest(&self) -> T {
        self.0.clone()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum BackendOp {
    OpenDetail { rect: PixelRect, dpi: u32 },
    FocusDetail,
    RenderDetail(DetailScene),
    CloseDetail,
    DestroyRenderer,
    DestroyWindows,
}

enum ScriptCmd {
    Wakeup(WakeupMessage),
    ClickCompactDetail,
    Menu(MenuCommand),
    DetailLeftClick { x_dip: f32, y_dip: f32 },
    DetailKeyDown { vkey: u16 },
    DetailClose,
    SettingChange { system_is_light: bool },
    EndSession { ending: bool },
    Inspect(Box<dyn FnOnce(&HostController) + Send>),
}

struct ScriptPoster {
    tx: Mutex<mpsc::Sender<ScriptCmd>>,
}

impl WakeupPoster for ScriptPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(ScriptCmd::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct DetailFakeBackend {
    rx: mpsc::Receiver<ScriptCmd>,
    tx: mpsc::Sender<ScriptCmd>,
    poster: Arc<ScriptPoster>,
    monitors: Vec<MonitorDescriptor>,
    system_is_light: bool,
    ops: Arc<Mutex<Vec<BackendOp>>>,
}

impl DetailFakeBackend {
    fn new(monitors: Vec<MonitorDescriptor>) -> (Self, Arc<Mutex<Vec<BackendOp>>>) {
        let (tx, rx) = mpsc::channel();
        let poster = Arc::new(ScriptPoster {
            tx: Mutex::new(tx.clone()),
        });
        let ops = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                rx,
                tx,
                poster,
                monitors,
                system_is_light: false,
                ops: Arc::clone(&ops),
            },
            ops,
        )
    }

    fn sender(&self) -> mpsc::Sender<ScriptCmd> {
        self.tx.clone()
    }
}

impl HostBackend for DetailFakeBackend {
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
        self.monitors.clone()
    }

    fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {}

    fn open_detail_window(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
        self.ops
            .lock()
            .unwrap()
            .push(BackendOp::OpenDetail { rect, dpi });
        Ok(())
    }

    fn focus_detail_window(&mut self) {
        self.ops.lock().unwrap().push(BackendOp::FocusDetail);
    }

    fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
        self.ops
            .lock()
            .unwrap()
            .push(BackendOp::RenderDetail(scene.clone()));
        Ok(())
    }

    fn close_detail_window(&mut self) {
        self.ops.lock().unwrap().push(BackendOp::CloseDetail);
    }

    fn system_is_light_theme(&self) -> bool {
        self.system_is_light
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        while let Ok(cmd) = self.rx.recv_timeout(Duration::from_secs(3)) {
            let exit = match cmd {
                ScriptCmd::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                ScriptCmd::ClickCompactDetail => {
                    let btn = controller.scene().layout.footer.detail_button.rect;
                    dispatch_compact_click(
                        self,
                        controller,
                        btn.x + btn.width * 0.5,
                        btn.y + btn.height * 0.5,
                    )
                }
                ScriptCmd::Menu(command) => dispatch_menu_command(self, controller, command),
                ScriptCmd::DetailLeftClick { x_dip, y_dip } => {
                    dispatch_detail_left_click(self, controller, x_dip, y_dip)
                }
                ScriptCmd::DetailKeyDown { vkey } => {
                    dispatch_detail_key_down(self, controller, vkey)
                }
                ScriptCmd::DetailClose => dispatch_detail_close(self, controller),
                ScriptCmd::SettingChange { system_is_light } => {
                    self.system_is_light = system_is_light;
                    dispatch_setting_change(self, controller)
                }
                ScriptCmd::EndSession { ending } => dispatch_end_session(self, controller, ending),
                ScriptCmd::Inspect(f) => {
                    f(controller);
                    false
                }
            };
            if exit {
                break;
            }
        }
    }

    fn destroy_renderer(&mut self) {
        self.ops.lock().unwrap().push(BackendOp::DestroyRenderer);
    }

    fn destroy_windows(&mut self) {
        self.ops.lock().unwrap().push(BackendOp::DestroyWindows);
    }
}

fn inspect<T: Send + 'static>(
    tx: &mpsc::Sender<ScriptCmd>,
    f: impl FnOnce(&HostController) -> T + Send + 'static,
) -> T {
    let (res_tx, res_rx) = mpsc::channel();
    tx.send(ScriptCmd::Inspect(Box::new(move |ctrl| {
        let _ = res_tx.send(f(ctrl));
    })))
    .unwrap();
    res_rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

#[test]
fn open_repeat_focus_close_reopen_emits_volume_refresh_only_on_real_open() {
    let monitors = vec![monitor_primary_1080p_96dpi()];
    let (backend, ops) = DetailFakeBackend::new(monitors);
    let tx = backend.sender();
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let events_cb = Arc::clone(&events);

    let mut worker = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        StaticSlot::arc(None),
        StaticSlot::arc(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Initially closed.
                assert!(!inspect(&tx, |c| c.is_detail_open()));

                // 1. Open via Compact View "详细 ↗" click.
                tx.send(ScriptCmd::ClickCompactDetail).unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));

                // 2. Repeat click on "详细 ↗" -> focus only, no duplicate open or RequestVolumeRefresh.
                tx.send(ScriptCmd::ClickCompactDetail).unwrap();
                // 3. Repeat trigger via tray/context menu "详细信息…" -> focus only.
                tx.send(ScriptCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));

                // 4. Close via clicking × button.
                let close = detail_close_button_rect();
                tx.send(ScriptCmd::DetailLeftClick {
                    x_dip: close.x + close.width * 0.5,
                    y_dip: close.y + close.height * 0.5,
                })
                .unwrap();
                assert!(!inspect(&tx, |c| c.is_detail_open()));

                // Closing again while already closed is an idempotent no-op.
                tx.send(ScriptCmd::DetailClose).unwrap();
                assert!(!inspect(&tx, |c| c.is_detail_open()));

                // 5. Reopen via menu -> opens fresh, emits RequestVolumeRefresh a second time.
                tx.send(ScriptCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                assert!(inspect(&tx, |c| c.is_detail_open()));

                // 6. Close via Esc key.
                tx.send(ScriptCmd::DetailKeyDown {
                    vkey: VK_ESCAPE_CODE,
                })
                .unwrap();
                assert!(!inspect(&tx, |c| c.is_detail_open()));

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    let expected_rect = PixelRect {
        x: (1920 - 600) / 2,
        y: (1040 - 430) / 2,
        width: 600,
        height: 430,
    };
    let dark_scene = DetailScene::new(ResolvedTheme::Dark);

    assert_eq!(
        *ops.lock().unwrap(),
        vec![
            BackendOp::OpenDetail {
                rect: expected_rect,
                dpi: 96,
            },
            BackendOp::RenderDetail(dark_scene.clone()),
            BackendOp::FocusDetail,
            BackendOp::FocusDetail,
            BackendOp::FocusDetail,
            BackendOp::CloseDetail,
            BackendOp::OpenDetail {
                rect: expected_rect,
                dpi: 96,
            },
            BackendOp::RenderDetail(dark_scene),
            BackendOp::FocusDetail,
            BackendOp::CloseDetail,
            BackendOp::DestroyRenderer,
            BackendOp::DestroyWindows,
        ]
    );

    assert_eq!(
        *events.lock().unwrap(),
        vec![UiEvent::RequestVolumeRefresh, UiEvent::RequestVolumeRefresh],
        "RequestVolumeRefresh must be emitted once per real open (never on focus-only repeat)"
    );
}

#[test]
fn detail_view_centers_on_primary_when_compact_hidden_and_is_independent_of_compact_modes() {
    let monitors = vec![
        monitor_primary_1080p_96dpi(),
        monitor_secondary_1440p_144dpi(),
    ];
    let (backend, ops) = DetailFakeBackend::new(monitors);
    let tx = backend.sender();

    let initial_cfg = AppConfig {
        locked: true,
        click_through: true,
        opacity: OpacityPreset::Alpha30,
        theme: ThemeMode::System,
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#SECONDARY".into(),
            is_primary: false,
            offset_x_dip: 40.0,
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
        StaticSlot::arc(None),
        StaticSlot::arc(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Hide Compact View (which lives on secondary 144 DPI monitor).
                tx.send(ScriptCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                assert!(!inspect(&tx, |c| c.compact_visible()));

                // Open Detail View while Compact View is hidden -> must center on PRIMARY (96 DPI).
                tx.send(ScriptCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                let (open, dpi, rect, header_ht) = inspect(&tx, |c| {
                    (
                        c.is_detail_open(),
                        c.detail_dpi(),
                        c.detail_rect_px(),
                        c.detail_window_hit_test(100.0, 20.0),
                    )
                });
                assert!(open);
                assert_eq!(dpi, Some(96));
                assert_eq!(
                    rect,
                    Some(PixelRect {
                        x: (1920 - 600) / 2,
                        y: (1040 - 430) / 2,
                        width: 600,
                        height: 430,
                    })
                );
                assert_eq!(
                    header_ht,
                    DetailWindowHitTest::Caption,
                    "Compact View locked/click-through must not disable Detail View header dragging"
                );

                // Changing OpacityPreset must NOT redraw Detail View (ignores OpacityPreset).
                tx.send(ScriptCmd::Menu(MenuCommand::SetOpacity(
                    OpacityPreset::Alpha50,
                )))
                .unwrap();
                // Toggling Compact View visible must NOT close Detail View.
                tx.send(ScriptCmd::Menu(MenuCommand::ToggleCompactVisibility))
                    .unwrap();
                assert!(inspect(&tx, |c| c.compact_visible() && c.is_detail_open()));

                // OS theme flip under ThemeMode::System must redraw open Detail View.
                tx.send(ScriptCmd::SettingChange {
                    system_is_light: true,
                })
                .unwrap();
                assert_eq!(
                    inspect(&tx, |c| c.detail_scene().map(|s| s.theme)),
                    Some(ResolvedTheme::Light)
                );

                // Close Detail View, then reopen while Compact View is visible on secondary 144 DPI.
                tx.send(ScriptCmd::DetailKeyDown {
                    vkey: VK_ESCAPE_CODE,
                })
                .unwrap();
                tx.send(ScriptCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                let (reopen_dpi, reopen_rect) =
                    inspect(&tx, |c| (c.detail_dpi(), c.detail_rect_px()));
                assert_eq!(reopen_dpi, Some(144));
                assert_eq!(
                    reopen_rect,
                    Some(PixelRect {
                        x: 1920 + (2560 - 900) / 2,
                        y: (1400 - 645) / 2,
                        width: 900,
                        height: 645,
                    })
                );

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    let recorded = ops.lock().unwrap();
    let detail_renders: Vec<ResolvedTheme> = recorded
        .iter()
        .filter_map(|op| match op {
            BackendOp::RenderDetail(scene) => Some(scene.theme),
            _ => None,
        })
        .collect();
    assert_eq!(
        detail_renders,
        vec![
            ResolvedTheme::Dark,  // initial open
            ResolvedTheme::Light, // WM_SETTINGCHANGE theme flip (NOT triggered by SetOpacity)
            ResolvedTheme::Light, // reopen on secondary monitor
        ]
    );
}

#[test]
fn detail_view_closes_before_teardown_on_request_exit_exit_requested_and_end_session() {
    #[derive(Clone, Copy)]
    enum ExitMode {
        RequestExit,
        MenuExitRequested,
        EndSession,
    }

    for mode in [
        ExitMode::RequestExit,
        ExitMode::MenuExitRequested,
        ExitMode::EndSession,
    ] {
        let (backend, ops) = DetailFakeBackend::new(vec![monitor_primary_1080p_96dpi()]);
        let tx = backend.sender();
        let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let events_cb = Arc::clone(&events);

        let mut worker = None;
        let res = run_host_with_backend(
            backend,
            AppConfig::default(),
            AutostartStatus::Disabled,
            StaticSlot::arc(None),
            StaticSlot::arc(InventoryState::Loading),
            |handle| {
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    tx.send(ScriptCmd::Menu(MenuCommand::OpenDetailView))
                        .unwrap();
                    assert!(inspect(&tx, |c| c.is_detail_open()));

                    match mode {
                        ExitMode::RequestExit => {
                            h.request_exit();
                        }
                        ExitMode::MenuExitRequested => {
                            tx.send(ScriptCmd::Menu(MenuCommand::Exit)).unwrap();
                            // Detail View must already be closed upon ExitRequested, before request_exit().
                            assert!(!inspect(&tx, |c| c.is_detail_open()));
                            h.request_exit();
                        }
                        ExitMode::EndSession => {
                            tx.send(ScriptCmd::EndSession { ending: true }).unwrap();
                        }
                    }
                }));
            },
            move |ev| events_cb.lock().unwrap().push(ev),
        );
        worker.unwrap().join().unwrap();
        assert!(res.is_ok());

        let recorded = ops.lock().unwrap();
        let close_positions: Vec<usize> = recorded
            .iter()
            .enumerate()
            .filter_map(|(i, op)| matches!(op, BackendOp::CloseDetail).then_some(i))
            .collect();
        let destroy_renderer_pos = recorded
            .iter()
            .position(|op| matches!(op, BackendOp::DestroyRenderer))
            .expect("DestroyRenderer must run");
        let destroy_windows_pos = recorded
            .iter()
            .position(|op| matches!(op, BackendOp::DestroyWindows))
            .expect("DestroyWindows must run");

        assert_eq!(
            close_positions.len(),
            1,
            "Detail View must be closed exactly once on exit"
        );
        assert!(
            close_positions[0] < destroy_renderer_pos && destroy_renderer_pos < destroy_windows_pos,
            "CloseDetail must precede DestroyRenderer and DestroyWindows; ops={recorded:?}"
        );

        let emitted = events.lock().unwrap();
        match mode {
            ExitMode::RequestExit => {
                assert_eq!(*emitted, vec![UiEvent::RequestVolumeRefresh]);
            }
            ExitMode::MenuExitRequested | ExitMode::EndSession => {
                assert_eq!(
                    *emitted,
                    vec![UiEvent::RequestVolumeRefresh, UiEvent::ExitRequested]
                );
            }
        }
    }
}
