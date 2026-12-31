#![cfg(feature = "test-support")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, InventoryState, MetricSnapshot, MetricValue, UiEvent,
    WindowLayer,
};
use desktop_ui::test_support::{
    CompactScene, DesktopLayerState, DesktopShellTopology, DesktopZOrderCommand,
    ForegroundWindowKind, HostBackend, HostController, MenuCommand, MenuEntry, MenuLocalAction,
    MenuOutcome, MenuState, PixelRect, REVEAL_HIGHLIGHT_TICK_MS, RenderError, RevealHighlight,
    RevealHighlightTransition, ShellWindowSnapshot, WakeupMessage, WakeupPoster, WindowInfo,
    WindowPosChangingAction, apply_menu_command, build_menu, decide_window_pos_changing,
    dispatch_menu_command, dispatch_reveal_highlight_tick, dispatch_taskbar_created,
    dispatch_tray_left_click, dispatch_wakeup, resolve_desktop_shell_topology,
    run_host_with_backend,
};
use desktop_ui::{StateReadSlot, UiError};

// ---------------------------------------------------------------------------
// Slice 1: Shell Topology Resolution (Win10/<24H2 WorkerW vs Win11 24H2+ Progman)
// ---------------------------------------------------------------------------

#[test]
fn shell_topology_resolves_win11_24h2_progman_hosting_def_view() {
    let snapshot = ShellWindowSnapshot {
        progman: Some(0x1001),
        progman_def_view: Some(0x1002),
        worker_w_windows: vec![(0x2001, None), (0x2002, None)],
    };

    let topology = resolve_desktop_shell_topology(&snapshot);
    assert_eq!(
        topology,
        DesktopShellTopology::Progman {
            progman: 0x1001,
            def_view: 0x1002,
        }
    );
    assert_eq!(topology.host_hwnd(), Some(0x1001));
    assert_eq!(topology.def_view_hwnd(), Some(0x1002));
    assert!(topology.is_desktop_shell_hwnd(0x1001));
    assert!(topology.is_desktop_shell_hwnd(0x1002));
    assert!(!topology.is_desktop_shell_hwnd(0x2001));
    assert!(!topology.is_desktop_shell_hwnd(0));
}

#[test]
fn shell_topology_resolves_win10_and_pre_24h2_worker_w_hosting_def_view() {
    let snapshot = ShellWindowSnapshot {
        progman: Some(0x1001),
        progman_def_view: None,
        worker_w_windows: vec![
            (0x2001, None),
            (0x2002, Some(0x2003)),
            (0x2004, None),
        ],
    };

    let topology = resolve_desktop_shell_topology(&snapshot);
    assert_eq!(
        topology,
        DesktopShellTopology::WorkerW {
            worker_w: 0x2002,
            def_view: 0x2003,
            progman: Some(0x1001),
        }
    );
    assert_eq!(topology.host_hwnd(), Some(0x2002));
    assert_eq!(topology.def_view_hwnd(), Some(0x2003));
    assert!(topology.is_desktop_shell_hwnd(0x2002));
    assert!(topology.is_desktop_shell_hwnd(0x2003));
    assert!(topology.is_desktop_shell_hwnd(0x1001));
    assert!(!topology.is_desktop_shell_hwnd(0x2001));
    assert!(!topology.is_desktop_shell_hwnd(0x9999));
}

#[test]
fn shell_topology_returns_unavailable_when_explorer_is_absent_or_handles_null() {
    let empty = ShellWindowSnapshot::default();
    assert_eq!(
        resolve_desktop_shell_topology(&empty),
        DesktopShellTopology::Unavailable
    );
    assert_eq!(DesktopShellTopology::Unavailable.host_hwnd(), None);
    assert_eq!(DesktopShellTopology::Unavailable.def_view_hwnd(), None);
    assert!(!DesktopShellTopology::Unavailable.is_desktop_shell_hwnd(0x1001));

    let zero_handles = ShellWindowSnapshot {
        progman: Some(0),
        progman_def_view: Some(0x1002),
        worker_w_windows: vec![(0x2001, Some(0)), (0, Some(0x2003))],
    };
    assert_eq!(
        resolve_desktop_shell_topology(&zero_handles),
        DesktopShellTopology::Unavailable
    );
}

// ---------------------------------------------------------------------------
// Slice 1: WM_WINDOWPOSCHANGING Bottom-Pinning Decision Logic
// ---------------------------------------------------------------------------

#[test]
fn window_pos_changing_enforces_bottom_pin_only_in_desktop_layer_when_zorder_changes() {
    // Desktop layer with Z-order change and no internal raise -> PinToBottom.
    assert_eq!(
        decide_window_pos_changing(WindowLayer::Desktop, false, false),
        WindowPosChangingAction::PinToBottom
    );

    // Desktop layer with SWP_NOZORDER set -> PassThrough (position/size move only).
    assert_eq!(
        decide_window_pos_changing(WindowLayer::Desktop, true, false),
        WindowPosChangingAction::PassThrough
    );

    // Desktop layer during internal Win+D recovery raise or HWND_NOTOPMOST demotion -> PassThrough.
    assert_eq!(
        decide_window_pos_changing(WindowLayer::Desktop, false, true),
        WindowPosChangingAction::PassThrough
    );

    // AlwaysOnTop layer never forces bottom pinning regardless of flags.
    assert_eq!(
        decide_window_pos_changing(WindowLayer::AlwaysOnTop, false, false),
        WindowPosChangingAction::PassThrough
    );
    assert_eq!(
        decide_window_pos_changing(WindowLayer::AlwaysOnTop, true, false),
        WindowPosChangingAction::PassThrough
    );
    assert_eq!(
        decide_window_pos_changing(WindowLayer::AlwaysOnTop, false, true),
        WindowPosChangingAction::PassThrough
    );
}

// ---------------------------------------------------------------------------
// Slice 1: DesktopLayerState — Win+D Survival, Layer Switching, TaskbarCreated
// ---------------------------------------------------------------------------

#[test]
fn desktop_layer_survives_win_d_on_both_worker_w_and_progman_topologies() {
    let topologies = [
        (
            DesktopShellTopology::WorkerW {
                worker_w: 0x2002,
                def_view: 0x2003,
                progman: Some(0x1001),
            },
            0x2002,
        ),
        (
            DesktopShellTopology::Progman {
                progman: 0x3001,
                def_view: 0x3002,
            },
            0x3001,
        ),
    ];

    for (topology, desktop_fg_hwnd) in topologies {
        let mut state = DesktopLayerState::new(WindowLayer::Desktop, topology);
        assert_eq!(
            state.initial_apply_command(),
            DesktopZOrderCommand::DemoteToDesktopBottom
        );
        assert!(!state.is_raised_above_desktop());

        let own = [0xA001, 0xA002, 0xA003];

        // Normal app taking foreground while already bottom-pinned -> no redundant Z-order ops.
        let fg_normal = state.classify_foreground_hwnd(0x5001, &own);
        assert_eq!(fg_normal, ForegroundWindowKind::NormalWindow);
        assert_eq!(
            state.on_foreground_changed(fg_normal),
            DesktopZOrderCommand::None
        );

        // Win+D brings desktop shell host to foreground -> raise Compact View above desktop shell.
        let fg_desktop = state.classify_foreground_hwnd(desktop_fg_hwnd, &own);
        assert_eq!(fg_desktop, ForegroundWindowKind::DesktopShell);
        assert_eq!(
            state.on_foreground_changed(fg_desktop),
            DesktopZOrderCommand::RaiseAboveDesktopShell
        );
        assert!(state.is_raised_above_desktop());

        // Right-clicking our tray/card (own or taskbar window) while on desktop does NOT sink it.
        let fg_own = state.classify_foreground_hwnd(0xA001, &own);
        assert_eq!(fg_own, ForegroundWindowKind::OwnOrTaskbar);
        assert_eq!(
            state.on_foreground_changed(fg_own),
            DesktopZOrderCommand::None
        );
        assert!(state.is_raised_above_desktop());

        // Switching to a normal app (or pressing Win+D again to restore apps) -> re-pin to bottom.
        let fg_restored = state.classify_foreground_hwnd(0x5002, &own);
        assert_eq!(fg_restored, ForegroundWindowKind::NormalWindow);
        assert_eq!(
            state.on_foreground_changed(fg_restored),
            DesktopZOrderCommand::PinToBottom
        );
        assert!(!state.is_raised_above_desktop());

        // Subsequent normal app focus changes remain no-ops.
        assert_eq!(
            state.on_foreground_changed(ForegroundWindowKind::NormalWindow),
            DesktopZOrderCommand::None
        );
    }
}

#[test]
fn desktop_layer_switching_and_taskbar_created_recheck() {
    let worker_topology = DesktopShellTopology::WorkerW {
        worker_w: 0x2002,
        def_view: 0x2003,
        progman: Some(0x1001),
    };
    let mut state = DesktopLayerState::new(WindowLayer::Desktop, worker_topology);

    // Switch to AlwaysOnTop -> SetAlwaysOnTop; foreground changes become no-ops.
    assert_eq!(
        state.set_layer(WindowLayer::AlwaysOnTop),
        DesktopZOrderCommand::SetAlwaysOnTop
    );
    assert_eq!(state.layer(), WindowLayer::AlwaysOnTop);
    assert_eq!(
        state.set_layer(WindowLayer::AlwaysOnTop),
        DesktopZOrderCommand::None
    );
    assert_eq!(
        state.on_foreground_changed(ForegroundWindowKind::DesktopShell),
        DesktopZOrderCommand::None
    );

    // TaskbarCreated while AlwaysOnTop -> updates topology and re-applies SetAlwaysOnTop.
    let progman_topology = DesktopShellTopology::Progman {
        progman: 0x4001,
        def_view: 0x4002,
    };
    assert_eq!(
        state.on_taskbar_created(progman_topology),
        DesktopZOrderCommand::SetAlwaysOnTop
    );
    assert_eq!(state.topology(), progman_topology);

    // Switch back to Desktop -> DemoteToDesktopBottom (clears TOPMOST then pins HWND_BOTTOM).
    assert_eq!(
        state.set_layer(WindowLayer::Desktop),
        DesktopZOrderCommand::DemoteToDesktopBottom
    );
    assert_eq!(state.layer(), WindowLayer::Desktop);

    // TaskbarCreated while Desktop -> updates topology (e.g. new explorer.exe handles) and re-pins.
    let restarted_topology = DesktopShellTopology::WorkerW {
        worker_w: 0x6002,
        def_view: 0x6003,
        progman: Some(0x6001),
    };
    assert_eq!(
        state.on_taskbar_created(restarted_topology),
        DesktopZOrderCommand::DemoteToDesktopBottom
    );
    assert_eq!(state.topology(), restarted_topology);
    assert!(!state.is_raised_above_desktop());
    assert!(state.topology().is_desktop_shell_hwnd(0x6002));
    assert!(!state.topology().is_desktop_shell_hwnd(0x2002));
}

// ---------------------------------------------------------------------------
// Slice 1: RevealHighlight 2-Flash ~600ms State Machine
// ---------------------------------------------------------------------------

#[test]
fn reveal_highlight_flashes_twice_and_stops_timer_at_zero_alpha() {
    assert_eq!(REVEAL_HIGHLIGHT_TICK_MS, 150);

    let mut hl = RevealHighlight::new();
    assert!(!hl.is_active());
    assert_eq!(hl.alpha(), 0.0);

    // Spurious tick while idle is a pure no-op.
    assert_eq!(
        hl.on_tick(),
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: false,
            start_timer: false,
            stop_timer: false,
        }
    );

    // Start -> flash 1 ON (1.0), starts 150ms timer.
    assert_eq!(
        hl.start(),
        RevealHighlightTransition {
            alpha: 1.0,
            alpha_changed: true,
            start_timer: true,
            stop_timer: false,
        }
    );
    assert!(hl.is_active());
    assert_eq!(hl.alpha(), 1.0);

    // Tick 1 (150ms) -> OFF (0.0), timer continues.
    assert_eq!(
        hl.on_tick(),
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: true,
            start_timer: false,
            stop_timer: false,
        }
    );
    assert!(hl.is_active());

    // Tick 2 (300ms) -> flash 2 ON (1.0), timer continues.
    assert_eq!(
        hl.on_tick(),
        RevealHighlightTransition {
            alpha: 1.0,
            alpha_changed: true,
            start_timer: false,
            stop_timer: false,
        }
    );
    assert!(hl.is_active());

    // Tick 3 (450ms) -> OFF (0.0), stops timer cleanly so zero idle frames remain.
    assert_eq!(
        hl.on_tick(),
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: true,
            start_timer: false,
            stop_timer: true,
        }
    );
    assert!(!hl.is_active());
    assert_eq!(hl.alpha(), 0.0);

    // Extra tick after completion is a no-op.
    assert_eq!(
        hl.on_tick(),
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: false,
            start_timer: false,
            stop_timer: false,
        }
    );
}

#[test]
fn reveal_highlight_restarts_cleanly_mid_blink_and_cancels_on_hide() {
    let mut hl = RevealHighlight::new();
    let _ = hl.start();
    let _ = hl.on_tick(); // now at 0.0 (between flashes)
    assert_eq!(hl.alpha(), 0.0);

    // Calling reveal again mid-blink restarts at flash 1 ON (1.0) and resets timer.
    assert_eq!(
        hl.start(),
        RevealHighlightTransition {
            alpha: 1.0,
            alpha_changed: true,
            start_timer: true,
            stop_timer: false,
        }
    );

    // Cancelling while active resets alpha to 0.0 and stops timer.
    assert_eq!(
        hl.cancel(),
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: true,
            start_timer: false,
            stop_timer: true,
        }
    );
    assert!(!hl.is_active());
    assert_eq!(hl.alpha(), 0.0);

    // Cancelling again while idle is a pure no-op.
    assert_eq!(
        hl.cancel(),
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: false,
            start_timer: false,
            stop_timer: false,
        }
    );
}

// ---------------------------------------------------------------------------
// Slice 2: Shared Menu `始终置顶` & Host Integration (Layer + Reveal + TaskbarCreated)
// ---------------------------------------------------------------------------

struct StaticSlot<T>(Mutex<T>);

impl<T: Clone> StaticSlot<T> {
    fn new(v: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(v)))
    }

    fn set(&self, v: T) {
        *self.0.lock().unwrap() = v;
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for StaticSlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

enum LayerScriptEvent {
    Wakeup(WakeupMessage),
    MenuCommand(MenuCommand),
    TrayLeftClick,
    RevealHighlightTick,
    TaskbarCreated,
    InspectConfig(mpsc::Sender<AppConfig>),
}

struct ScriptPoster(Mutex<mpsc::Sender<LayerScriptEvent>>);

impl WakeupPoster for ScriptPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.0.lock().unwrap().send(LayerScriptEvent::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

#[derive(Clone, Default)]
struct LayerBackendLog {
    applied_layers: Arc<Mutex<Vec<WindowLayer>>>,
    rendered_scenes: Arc<Mutex<Vec<CompactScene>>>,
    show_calls: Arc<AtomicUsize>,
    hide_calls: Arc<AtomicUsize>,
    reveal_timer_starts: Arc<Mutex<Vec<u32>>>,
    reveal_timer_stops: Arc<AtomicUsize>,
    taskbar_rechecks: Arc<AtomicUsize>,
}

struct LayerFakeBackend {
    rx: mpsc::Receiver<LayerScriptEvent>,
    poster: Arc<ScriptPoster>,
    log: LayerBackendLog,
}

impl LayerFakeBackend {
    fn new() -> (Self, LayerBackendLog, mpsc::Sender<LayerScriptEvent>) {
        let (tx, rx) = mpsc::channel();
        let poster = Arc::new(ScriptPoster(Mutex::new(tx.clone())));
        let log = LayerBackendLog::default();
        (
            Self {
                rx,
                poster,
                log: log.clone(),
            },
            log,
            tx,
        )
    }
}

impl HostBackend for LayerFakeBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        Ok(WindowInfo {
            placement: PixelRect {
                x: 1616,
                y: 16,
                width: 288,
                height: 200,
            },
            dpi: 96,
        })
    }

    fn init_renderer(&mut self, _window: &WindowInfo) -> Result<(), UiError> {
        Ok(())
    }

    fn apply_window_layer(&mut self, layer: WindowLayer) {
        self.log.applied_layers.lock().unwrap().push(layer);
    }

    fn start_reveal_highlight_timer(&mut self, interval_ms: u32) {
        self.log
            .reveal_timer_starts
            .lock()
            .unwrap()
            .push(interval_ms);
    }

    fn stop_reveal_highlight_timer(&mut self) {
        self.log.reveal_timer_stops.fetch_add(1, Ordering::SeqCst);
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
        self.log.rendered_scenes.lock().unwrap().push(scene.clone());
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {
        self.log.show_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn hide_compact(&mut self) {
        self.log.hide_calls.fetch_add(1, Ordering::SeqCst);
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
        while let Ok(ev) = self.rx.recv_timeout(Duration::from_secs(2)) {
            let should_exit = match ev {
                LayerScriptEvent::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                LayerScriptEvent::MenuCommand(cmd) => dispatch_menu_command(self, controller, cmd),
                LayerScriptEvent::TrayLeftClick => dispatch_tray_left_click(self, controller),
                LayerScriptEvent::RevealHighlightTick => {
                    dispatch_reveal_highlight_tick(self, controller)
                }
                LayerScriptEvent::TaskbarCreated => {
                    dispatch_taskbar_created(self, controller);
                    false
                }
                LayerScriptEvent::InspectConfig(reply) => {
                    let _ = reply.send(controller.config().clone());
                    false
                }
            };
            if should_exit {
                break;
            }
        }
    }

    fn destroy_renderer(&mut self) {}
    fn destroy_windows(&mut self) {}
}

#[test]
fn menu_always_on_top_is_checkable_toggles_window_layer_and_emits_config_changed() {
    let desktop_state = MenuState {
        config: AppConfig {
            window_layer: WindowLayer::Desktop,
            locked: true,
            click_through: true,
            ..AppConfig::default()
        },
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
        available_gpus: &[],
        available_nics: &[],
    };

    let entries = build_menu(&desktop_state);
    let item = entries.iter().find_map(|entry| match entry {
        MenuEntry::Action {
            id: MenuCommand::ToggleAlwaysOnTop,
            label,
            checked,
            enabled,
        } => Some((label.as_str(), *checked, *enabled)),
        _ => None,
    });
    assert_eq!(item, Some(("始终置顶", false, true)));

    // Toggle Desktop -> AlwaysOnTop emits exactly 1 ConfigChanged and leaves locked/click_through intact.
    let to_top = apply_menu_command(&desktop_state, MenuCommand::ToggleAlwaysOnTop);
    let mut expected_top = desktop_state.config.clone();
    expected_top.window_layer = WindowLayer::AlwaysOnTop;
    assert_eq!(
        to_top,
        MenuOutcome {
            new_config: Some(expected_top.clone()),
            events: vec![UiEvent::ConfigChanged(expected_top.clone())],
            local_action: MenuLocalAction::None,
        }
    );

    // Menu now shows "始终置顶" as checked.
    let top_state = MenuState {
        config: expected_top,
        ..desktop_state
    };
    let top_entries = build_menu(&top_state);
    let top_item = top_entries.iter().find_map(|entry| match entry {
        MenuEntry::Action {
            id: MenuCommand::ToggleAlwaysOnTop,
            label,
            checked,
            enabled,
        } => Some((label.as_str(), *checked, *enabled)),
        _ => None,
    });
    assert_eq!(top_item, Some(("始终置顶", true, true)));

    // Toggle AlwaysOnTop -> Desktop returns cleanly to desktop layer.
    let back_to_desktop = apply_menu_command(&top_state, MenuCommand::ToggleAlwaysOnTop);
    let mut expected_desktop = top_state.config.clone();
    expected_desktop.window_layer = WindowLayer::Desktop;
    assert_eq!(
        back_to_desktop,
        MenuOutcome {
            new_config: Some(expected_desktop.clone()),
            events: vec![UiEvent::ConfigChanged(expected_desktop)],
            local_action: MenuLocalAction::None,
        }
    );
}

#[test]
fn host_applies_window_layer_at_startup_menu_toggle_and_taskbar_created_and_updates_badge() {
    let (backend, log, tx) = LayerFakeBackend::new();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let initial_config = AppConfig {
        window_layer: WindowLayer::AlwaysOnTop,
        ..AppConfig::default()
    };

    let mut worker = None;
    let res = run_host_with_backend(
        backend,
        initial_config,
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Toggle AlwaysOnTop -> Desktop.
                tx.send(LayerScriptEvent::MenuCommand(
                    MenuCommand::ToggleAlwaysOnTop,
                ))
                .unwrap();
                // Simulate explorer.exe restart (TaskbarCreated).
                tx.send(LayerScriptEvent::TaskbarCreated).unwrap();
                // Toggle Desktop -> AlwaysOnTop.
                tx.send(LayerScriptEvent::MenuCommand(
                    MenuCommand::ToggleAlwaysOnTop,
                ))
                .unwrap();
                thread::sleep(Duration::from_millis(20));
                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    assert_eq!(
        *log.applied_layers.lock().unwrap(),
        vec![
            WindowLayer::AlwaysOnTop,
            WindowLayer::Desktop,
            WindowLayer::AlwaysOnTop,
        ]
    );
    assert_eq!(log.taskbar_rechecks.load(Ordering::SeqCst), 1);

    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 3);
    assert_eq!(scenes[0].layout.footer.badges[0].label, "置顶");
    assert_eq!(scenes[1].layout.footer.badges[0].label, "贴桌面");
    assert_eq!(scenes[2].layout.footer.badges[0].label, "置顶");

    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 2);
    match &events[0] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.window_layer, WindowLayer::Desktop),
        other => panic!("expected ConfigChanged(Desktop), got {other:?}"),
    }
    match &events[1] {
        UiEvent::ConfigChanged(cfg) => assert_eq!(cfg.window_layer, WindowLayer::AlwaysOnTop),
        other => panic!("expected ConfigChanged(AlwaysOnTop), got {other:?}"),
    }
}

#[test]
fn host_reveal_compact_view_shows_flashes_twice_stops_timer_and_preserves_state() {
    let (backend, log, tx) = LayerFakeBackend::new();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let initial_config = AppConfig {
        locked: true,
        click_through: true,
        window_layer: WindowLayer::AlwaysOnTop,
        ..AppConfig::default()
    };

    let (cfg_tx, cfg_rx) = mpsc::channel();
    let mut worker = None;
    let res = run_host_with_backend(
        backend,
        initial_config.clone(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Hide Compact View first.
                tx.send(LayerScriptEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(10));

                // Update snapshot while hidden.
                snap_bg.set(Some(MetricSnapshot {
                    cpu: MetricValue::Available(CpuMetrics {
                        usage_percent: 64.0,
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
                thread::sleep(Duration::from_millis(10));

                // Reveal -> unhides, renders 64% + highlight_alpha=1.0, starts 150ms timer.
                h.reveal_compact_view();
                thread::sleep(Duration::from_millis(10));

                // 3 timer ticks drive 1.0 -> 0.0 -> 1.0 -> 0.0 and stop timer.
                // A 4th late tick must produce zero extra frames.
                for _ in 0..4 {
                    tx.send(LayerScriptEvent::RevealHighlightTick).unwrap();
                }

                tx.send(LayerScriptEvent::InspectConfig(cfg_tx)).unwrap();
                thread::sleep(Duration::from_millis(15));
                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    // reveal_compact_view must NEVER emit ConfigChanged or mutate locked / click_through / window_layer.
    assert!(emitted.lock().unwrap().is_empty());
    let final_cfg = cfg_rx.recv().unwrap();
    assert_eq!(final_cfg.locked, initial_config.locked);
    assert_eq!(final_cfg.click_through, initial_config.click_through);
    assert_eq!(final_cfg.window_layer, initial_config.window_layer);

    // Shown initially + once on reveal.
    assert_eq!(log.show_calls.load(Ordering::SeqCst), 2);
    assert_eq!(log.hide_calls.load(Ordering::SeqCst), 1);

    // Highlight timer started once at 150 ms and stopped once when settling at 0.0.
    assert_eq!(
        *log.reveal_timer_starts.lock().unwrap(),
        vec![REVEAL_HIGHLIGHT_TICK_MS]
    );
    assert_eq!(log.reveal_timer_stops.load(Ordering::SeqCst), 1);

    // Rendered frames: initial(0.0), reveal(1.0 + 64%), tick1(0.0), tick2(1.0), tick3(0.0).
    // 4th late tick produced ZERO idle frames.
    let scenes = log.rendered_scenes.lock().unwrap();
    let alphas: Vec<f32> = scenes.iter().map(|s| s.highlight_alpha).collect();
    assert_eq!(alphas, vec![0.0, 1.0, 0.0, 1.0, 0.0]);
    assert_eq!(scenes[1].layout.rings[0].primary_text, "64%");
}

#[test]
fn hiding_compact_view_mid_reveal_cancels_highlight_timer_cleanly() {
    let (backend, log, tx) = LayerFakeBackend::new();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);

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
                h.reveal_compact_view();
                thread::sleep(Duration::from_millis(10));
                // Hide while flash 1 is active -> must stop highlight timer immediately.
                tx.send(LayerScriptEvent::TrayLeftClick).unwrap();
                // Re-show via tray left-click (not reveal) -> must render resting highlight_alpha = 0.0.
                tx.send(LayerScriptEvent::TrayLeftClick).unwrap();
                thread::sleep(Duration::from_millis(15));
                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());

    assert_eq!(
        *log.reveal_timer_starts.lock().unwrap(),
        vec![REVEAL_HIGHLIGHT_TICK_MS]
    );
    assert_eq!(log.reveal_timer_stops.load(Ordering::SeqCst), 1);

    let scenes = log.rendered_scenes.lock().unwrap();
    let alphas: Vec<f32> = scenes.iter().map(|s| s.highlight_alpha).collect();
    assert_eq!(alphas, vec![0.0, 1.0, 0.0]);
}

