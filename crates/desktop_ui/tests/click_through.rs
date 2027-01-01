#![cfg(feature = "test-support")]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{AppConfig, AutostartStatus, InventoryState, OpacityPreset, UiEvent, WindowLayer};
use desktop_ui::test_support::{
    CompactScene, CompactWindowHitTest, HostBackend, HostController, MenuCommand, MenuEntry,
    PixelRect, RenderError, WakeupMessage, WakeupPoster, WindowInfo, build_menu,
    dispatch_menu_command, dispatch_reveal_highlight_tick, dispatch_taskbar_created,
    dispatch_tray_left_click, dispatch_tray_retry_tick, dispatch_wakeup, effective_click_through,
    run_host_with_backend,
};
use desktop_ui::{StateReadSlot, UiError};

// ---------------------------------------------------------------------------
// Test harness for Click-Through & Click-Through Suspension
// ---------------------------------------------------------------------------

struct StaticSlot<T>(Mutex<T>);

impl<T: Clone> StaticSlot<T> {
    fn new(value: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(value)))
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for StaticSlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

struct ChannelPoster {
    tx: Mutex<mpsc::Sender<WakeupMessage>>,
}

impl WakeupPoster for ChannelPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(msg);
    }

    fn cleanup_tray_best_effort(&self) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ControllerSnapshot {
    configured_click_through: bool,
    effective_click_through: bool,
    locked: bool,
    tray_present: bool,
    compact_visible: bool,
    body_hit_test: CompactWindowHitTest,
    menu_click_through_checked: bool,
}

#[derive(Clone, Default)]
struct ClickThroughLog {
    steps: Arc<Mutex<Vec<String>>>,
    applied_click_through: Arc<Mutex<Vec<bool>>>,
    rendered_scenes: Arc<Mutex<Vec<CompactScene>>>,
    tray_presence_events: Arc<Mutex<Vec<bool>>>,
    reveal_timer_starts: Arc<AtomicUsize>,
}

enum ScriptEvent {
    MenuCommand(MenuCommand),
    TrayLeftClick,
    TaskbarCreated,
    TrayRetryTick,
    RevealHighlightTick,
    Inspect(mpsc::Sender<ControllerSnapshot>),
}

struct ClickThroughFakeBackend {
    tray_add_outcomes: VecDeque<bool>,
    log: ClickThroughLog,
    rx: mpsc::Receiver<WakeupMessage>,
    event_rx: mpsc::Receiver<ScriptEvent>,
    event_tx: mpsc::Sender<ScriptEvent>,
    poster: Arc<ChannelPoster>,
}

impl ClickThroughFakeBackend {
    fn new() -> (Self, ClickThroughLog) {
        let (tx, rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let log = ClickThroughLog::default();
        let poster = Arc::new(ChannelPoster { tx: Mutex::new(tx) });
        (
            Self {
                tray_add_outcomes: VecDeque::new(),
                log: log.clone(),
                rx,
                event_rx,
                event_tx,
                poster,
            },
            log,
        )
    }

    fn event_sender(&self) -> mpsc::Sender<ScriptEvent> {
        self.event_tx.clone()
    }
}

fn find_click_through_checked(entries: &[MenuEntry]) -> bool {
    entries
        .iter()
        .find_map(|e| match e {
            MenuEntry::Action {
                id: MenuCommand::ToggleClickThrough,
                checked,
                ..
            } => Some(*checked),
            _ => None,
        })
        .expect("ToggleClickThrough action must exist in menu")
}

fn has_badge(scene: &CompactScene, label: &str) -> bool {
    scene.layout.footer.badges.iter().any(|b| b.label == label)
}

fn has_warning_click_through_badge(scene: &CompactScene) -> bool {
    scene
        .layout
        .footer
        .badges
        .iter()
        .any(|b| b.label == "穿透" && b.is_warning)
}

impl HostBackend for ClickThroughFakeBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        self.log.steps.lock().unwrap().push("init_windows".into());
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
        self.log.steps.lock().unwrap().push("init_renderer".into());
        Ok(())
    }

    fn init_tray(&mut self) -> Result<(), UiError> {
        self.log.steps.lock().unwrap().push("init_tray".into());
        Ok(())
    }

    fn try_add_tray_icon(&mut self) -> Result<(), UiError> {
        self.log
            .steps
            .lock()
            .unwrap()
            .push("try_add_tray_icon".into());
        match self.tray_add_outcomes.pop_front() {
            Some(false) => Err(UiError::TrayInitFailed("simulated add failure".into())),
            _ => Ok(()),
        }
    }

    fn apply_click_through(&mut self, enabled: bool) {
        self.log
            .steps
            .lock()
            .unwrap()
            .push(format!("apply_click_through({enabled})"));
        self.log.applied_click_through.lock().unwrap().push(enabled);
    }

    fn start_reveal_highlight_timer(&mut self, _interval_ms: u32) {
        self.log.reveal_timer_starts.fetch_add(1, Ordering::SeqCst);
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
        self.log.steps.lock().unwrap().push("render_frame".into());
        self.log.rendered_scenes.lock().unwrap().push(scene.clone());
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {
        self.log
            .steps
            .lock()
            .unwrap()
            .push("show_compact_no_activate".into());
    }

    fn hide_compact(&mut self) {
        self.log.steps.lock().unwrap().push("hide_compact".into());
    }

    fn system_is_light_theme(&self) -> bool {
        false
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn on_tray_presence_changed(&mut self, present: bool) {
        self.log.tray_presence_events.lock().unwrap().push(present);
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(msg) = self.rx.try_recv() {
                if dispatch_wakeup(self, controller, msg) {
                    break;
                }
                continue;
            }
            if let Ok(ev) = self.event_rx.try_recv() {
                let should_exit = match ev {
                    ScriptEvent::MenuCommand(cmd) => dispatch_menu_command(self, controller, cmd),
                    ScriptEvent::TrayLeftClick => dispatch_tray_left_click(self, controller),
                    ScriptEvent::TaskbarCreated => dispatch_taskbar_created(self, controller),
                    ScriptEvent::TrayRetryTick => dispatch_tray_retry_tick(self, controller),
                    ScriptEvent::RevealHighlightTick => {
                        dispatch_reveal_highlight_tick(self, controller)
                    }
                    ScriptEvent::Inspect(reply) => {
                        let entries = build_menu(&controller.menu_state());
                        let _ = reply.send(ControllerSnapshot {
                            configured_click_through: controller.config().click_through,
                            effective_click_through: controller.effective_click_through(),
                            locked: controller.config().locked,
                            tray_present: controller.tray_present(),
                            compact_visible: controller.compact_visible(),
                            body_hit_test: controller.compact_hit_test(24.0, 24.0),
                            menu_click_through_checked: find_click_through_checked(&entries),
                        });
                        false
                    }
                };
                if should_exit {
                    break;
                }
                continue;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn destroy_renderer(&mut self) {}
    fn destroy_windows(&mut self) {}
}

fn inspect(tx: &mpsc::Sender<ScriptEvent>) -> ControllerSnapshot {
    let (reply_tx, reply_rx) = mpsc::channel();
    tx.send(ScriptEvent::Inspect(reply_tx)).unwrap();
    reply_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("host did not respond to Inspect")
}

// ---------------------------------------------------------------------------
// AC0: Pure effective_click_through truth table
// ---------------------------------------------------------------------------

#[test]
fn effective_click_through_requires_both_configured_and_tray_present() {
    assert!(!effective_click_through(false, false));
    assert!(!effective_click_through(false, true));
    assert!(!effective_click_through(true, false));
    assert!(effective_click_through(true, true));
}

// ---------------------------------------------------------------------------
// AC3: Startup with initial_config.click_through = true
// ---------------------------------------------------------------------------

#[test]
fn startup_with_click_through_enabled_applies_before_first_show_with_badge() {
    let (backend, log) = ClickThroughFakeBackend::new();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let res = run_host_with_backend(
        backend,
        AppConfig {
            click_through: true,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            handle.request_exit();
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    assert!(res.is_ok());

    // Zero ConfigChanged emitted on startup.
    assert!(emitted.lock().unwrap().is_empty());

    // apply_click_through(true) must execute strictly BEFORE show_compact_no_activate.
    let steps = log.steps.lock().unwrap();
    let ct_idx = steps
        .iter()
        .position(|s| s == "apply_click_through(true)")
        .expect("apply_click_through(true) must be called at startup");
    let show_idx = steps
        .iter()
        .position(|s| s == "show_compact_no_activate")
        .expect("show_compact_no_activate must be called at startup");
    assert!(
        ct_idx < show_idx,
        "Click-Through must be applied before initial presentation: {steps:?}"
    );

    // Frame 1 immediately shows the warning-tinted "穿透" badge.
    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 1);
    assert!(has_warning_click_through_badge(&scenes[0]));
}

// ---------------------------------------------------------------------------
// AC1, AC2, AC6: Menu toggle, badge, independence with locked, 1 ConfigChanged
// ---------------------------------------------------------------------------

#[test]
fn menu_toggle_click_through_updates_badge_and_stays_independent_of_locked() {
    let (backend, log) = ClickThroughFakeBackend::new();
    let tx = backend.event_sender();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);
    let snapshots = Arc::new(Mutex::new(Vec::<ControllerSnapshot>::new()));
    let snapshots_bg = Arc::clone(&snapshots);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // State 0: unlocked, click_through=false
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 1. Enable Click-Through -> locked stays false.
                tx.send(ScriptEvent::MenuCommand(MenuCommand::ToggleClickThrough))
                    .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 2. Enable Locked -> click_through stays true.
                tx.send(ScriptEvent::MenuCommand(MenuCommand::ToggleLocked))
                    .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 3. Disable Click-Through -> locked stays true.
                tx.send(ScriptEvent::MenuCommand(MenuCommand::ToggleClickThrough))
                    .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 4. Disable Locked -> click_through stays false.
                tx.send(ScriptEvent::MenuCommand(MenuCommand::ToggleLocked))
                    .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let snaps = snapshots.lock().unwrap();
    assert_eq!(snaps.len(), 5);

    // Verify all 4 (locked, click_through) combinations and hit-test independence.
    assert!(
        !snaps[0].locked && !snaps[0].configured_click_through && !snaps[0].effective_click_through
    );
    assert_eq!(snaps[0].body_hit_test, CompactWindowHitTest::Caption);

    assert!(
        !snaps[1].locked && snaps[1].configured_click_through && snaps[1].effective_click_through
    );
    assert_eq!(snaps[1].body_hit_test, CompactWindowHitTest::Caption);

    assert!(
        snaps[2].locked && snaps[2].configured_click_through && snaps[2].effective_click_through
    );
    assert_eq!(snaps[2].body_hit_test, CompactWindowHitTest::Client);

    assert!(
        snaps[3].locked && !snaps[3].configured_click_through && !snaps[3].effective_click_through
    );
    assert_eq!(snaps[3].body_hit_test, CompactWindowHitTest::Client);

    assert!(
        !snaps[4].locked && !snaps[4].configured_click_through && !snaps[4].effective_click_through
    );
    assert_eq!(snaps[4].body_hit_test, CompactWindowHitTest::Caption);

    // Startup (false) -> Enable (true) -> Disable (false). ToggleLocked never touches apply_click_through.
    assert_eq!(
        *log.applied_click_through.lock().unwrap(),
        vec![false, true, false]
    );

    // Scenes: initial + 4 toggles = 5 scenes with exact badge combinations.
    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 5);
    assert!(!has_badge(&scenes[0], "锁定") && !has_warning_click_through_badge(&scenes[0]));
    assert!(!has_badge(&scenes[1], "锁定") && has_warning_click_through_badge(&scenes[1]));
    assert!(has_badge(&scenes[2], "锁定") && has_warning_click_through_badge(&scenes[2]));
    assert!(has_badge(&scenes[3], "锁定") && !has_warning_click_through_badge(&scenes[3]));
    assert!(!has_badge(&scenes[4], "锁定") && !has_warning_click_through_badge(&scenes[4]));

    // Exactly 1 ConfigChanged per menu toggle (4 total).
    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 4);
    let pairs: Vec<(bool, bool)> = events
        .iter()
        .map(|ev| match ev {
            UiEvent::ConfigChanged(cfg) => (cfg.locked, cfg.click_through),
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    assert_eq!(
        pairs,
        vec![(false, true), (true, true), (true, false), (false, false)]
    );
}

// ---------------------------------------------------------------------------
// AC4: Click-Through Suspension on tray loss & recovery
// ---------------------------------------------------------------------------

#[test]
fn tray_loss_suspends_click_through_without_config_mutation_and_restores_on_recovery() {
    let (mut backend, log) = ClickThroughFakeBackend::new();
    // Immediate TaskbarCreated fails -> retry #1 fails -> retry #2 succeeds.
    backend.tray_add_outcomes.extend([false, false, true]);
    let tx = backend.event_sender();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);
    let snapshots = Arc::new(Mutex::new(Vec::<ControllerSnapshot>::new()));
    let snapshots_bg = Arc::clone(&snapshots);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            click_through: true,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 0. Startup active.
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 1. TaskbarCreated fails -> enters Click-Through Suspension!
                tx.send(ScriptEvent::TaskbarCreated).unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 2. Retry #1 fails -> remains suspended with zero duplicate calls.
                tx.send(ScriptEvent::TrayRetryTick).unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 3. Changing an unrelated setting (opacity) while suspended MUST NOT end suspension!
                tx.send(ScriptEvent::MenuCommand(MenuCommand::SetOpacity(
                    OpacityPreset::Alpha70,
                )))
                .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 4. Retry #2 succeeds -> tray recovers -> Click-Through automatically restored!
                tx.send(ScriptEvent::TrayRetryTick).unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let snaps = snapshots.lock().unwrap();
    assert_eq!(snaps.len(), 5);

    // 0: Active at startup.
    assert!(snaps[0].tray_present);
    assert!(snaps[0].configured_click_through);
    assert!(snaps[0].effective_click_through);

    // 1 & 2: Suspended — configured stays true, effective is false, menu still shows persisted intent.
    for snap in [&snaps[1], &snaps[2], &snaps[3]] {
        assert!(!snap.tray_present);
        assert!(snap.configured_click_through);
        assert!(!snap.effective_click_through);
        assert!(snap.menu_click_through_checked);
    }

    // 4: Recovered — effective restored to true automatically.
    assert!(snaps[4].tray_present);
    assert!(snaps[4].configured_click_through);
    assert!(snaps[4].effective_click_through);

    // Backend transitions: startup(true) -> suspend(false) -> restore(true).
    assert_eq!(
        *log.applied_click_through.lock().unwrap(),
        vec![true, false, true]
    );
    assert_eq!(*log.tray_presence_events.lock().unwrap(), vec![false, true]);

    // Rendered scenes: startup (badge ON) -> suspend (badge OFF) -> opacity (badge still OFF) -> restore (badge ON).
    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 4);
    assert!(has_warning_click_through_badge(&scenes[0]));
    assert!(!has_warning_click_through_badge(&scenes[1]));
    assert!(!has_warning_click_through_badge(&scenes[2]));
    assert!(has_warning_click_through_badge(&scenes[3]));

    // ONLY the explicit SetOpacity menu command emitted ConfigChanged; suspension & recovery emitted ZERO!
    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 1);
    match &events[0] {
        UiEvent::ConfigChanged(cfg) => {
            assert_eq!(cfg.opacity, OpacityPreset::Alpha70);
            assert!(
                cfg.click_through,
                "Click-Through Suspension must never overwrite persisted click_through"
            );
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[test]
fn toggling_click_through_off_while_suspended_persists_false_and_stays_off_after_recovery() {
    let (mut backend, log) = ClickThroughFakeBackend::new();
    // Immediate TaskbarCreated fails -> all 5 retry ticks fail -> subsequent TaskbarCreated succeeds.
    backend
        .tray_add_outcomes
        .extend([false, false, false, false, false, false, true]);
    let tx = backend.event_sender();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);
    let snapshots = Arc::new(Mutex::new(Vec::<ControllerSnapshot>::new()));
    let snapshots_bg = Arc::clone(&snapshots);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            click_through: true,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Tray lost and all 5 retries exhausted -> suspended.
                tx.send(ScriptEvent::TaskbarCreated).unwrap();
                for _ in 0..5 {
                    tx.send(ScriptEvent::TrayRetryTick).unwrap();
                }
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 2. User disables Click-Through via Compact View right-click menu while suspended.
                tx.send(ScriptEvent::MenuCommand(MenuCommand::ToggleClickThrough))
                    .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 3. Later TaskbarCreated succeeds -> tray recovers, click_through MUST stay false!
                tx.send(ScriptEvent::TaskbarCreated).unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let snaps = snapshots.lock().unwrap();
    assert_eq!(snaps.len(), 3);

    // After exhaustion: suspended.
    assert!(!snaps[0].tray_present);
    assert!(snaps[0].configured_click_through);
    assert!(!snaps[0].effective_click_through);
    assert!(snaps[0].menu_click_through_checked);

    // After user toggles OFF while suspended: persisted config is false, effective stays false.
    assert!(!snaps[1].tray_present);
    assert!(!snaps[1].configured_click_through);
    assert!(!snaps[1].effective_click_through);
    assert!(!snaps[1].menu_click_through_checked);

    // After tray recovery: stays OFF!
    assert!(snaps[2].tray_present);
    assert!(!snaps[2].configured_click_through);
    assert!(!snaps[2].effective_click_through);

    // Backend calls: startup(true) -> suspend(false), NEVER re-enabled on recovery!
    assert_eq!(
        *log.applied_click_through.lock().unwrap(),
        vec![true, false]
    );

    // Exactly 1 ConfigChanged (from the user's explicit toggle while suspended).
    let events = emitted.lock().unwrap();
    assert_eq!(events.len(), 1);
    match &events[0] {
        UiEvent::ConfigChanged(cfg) => assert!(!cfg.click_through),
        other => panic!("unexpected event {other:?}"),
    }

    // Final scene has no "穿透" badge.
    let scenes = log.rendered_scenes.lock().unwrap();
    assert!(!has_warning_click_through_badge(scenes.last().unwrap()));
}

#[test]
fn enabling_click_through_while_tray_absent_defers_activation_until_tray_recovers() {
    let (mut backend, log) = ClickThroughFakeBackend::new();
    // TaskbarCreated fails -> retry #1 succeeds.
    backend.tray_add_outcomes.extend([false, true]);
    let tx = backend.event_sender();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);
    let snapshots = Arc::new(Mutex::new(Vec::<ControllerSnapshot>::new()));
    let snapshots_bg = Arc::clone(&snapshots);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            click_through: false,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Lose tray while click_through=false.
                tx.send(ScriptEvent::TaskbarCreated).unwrap();
                // 2. User enables Click-Through while tray is absent -> deferred until tray returns!
                tx.send(ScriptEvent::MenuCommand(MenuCommand::ToggleClickThrough))
                    .unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 3. Tray recovers -> Click-Through activates now!
                tx.send(ScriptEvent::TrayRetryTick).unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let snaps = snapshots.lock().unwrap();
    assert!(snaps[0].configured_click_through && !snaps[0].effective_click_through);
    assert!(snaps[1].configured_click_through && snaps[1].effective_click_through);

    // Startup(false), then activated(true) only when tray recovers.
    assert_eq!(
        *log.applied_click_through.lock().unwrap(),
        vec![false, true]
    );
    assert_eq!(emitted.lock().unwrap().len(), 1);
    assert!(has_warning_click_through_badge(
        log.rendered_scenes.lock().unwrap().last().unwrap()
    ));
}

// ---------------------------------------------------------------------------
// AC5: reveal_compact_view() never mutates Click-Through state
// ---------------------------------------------------------------------------

#[test]
fn reveal_compact_view_preserves_click_through_when_visible_hidden_and_suspended() {
    let (mut backend, log) = ClickThroughFakeBackend::new();
    // Later TaskbarCreated fails so we also test reveal during Click-Through Suspension.
    backend.tray_add_outcomes.extend([false]);
    let tx = backend.event_sender();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);
    let snapshots = Arc::new(Mutex::new(Vec::<ControllerSnapshot>::new()));
    let snapshots_bg = Arc::clone(&snapshots);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            click_through: true,
            window_layer: WindowLayer::Desktop,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Reveal while visible & click-through active + step through highlight blink.
                h.reveal_compact_view();
                thread::sleep(Duration::from_millis(20));
                for _ in 0..4 {
                    tx.send(ScriptEvent::RevealHighlightTick).unwrap();
                }
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 2. Hide via tray left-click, then reveal_compact_view() to wake from hidden.
                tx.send(ScriptEvent::TrayLeftClick).unwrap();
                snapshots_bg.lock().unwrap().push(inspect(&tx));
                h.reveal_compact_view();
                thread::sleep(Duration::from_millis(20));
                for _ in 0..4 {
                    tx.send(ScriptEvent::RevealHighlightTick).unwrap();
                }
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                // 3. Suspend via tray loss, then reveal_compact_view() -> stays suspended & configured=true.
                tx.send(ScriptEvent::TaskbarCreated).unwrap();
                h.reveal_compact_view();
                thread::sleep(Duration::from_millis(20));
                for _ in 0..4 {
                    tx.send(ScriptEvent::RevealHighlightTick).unwrap();
                }
                snapshots_bg.lock().unwrap().push(inspect(&tx));

                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let snaps = snapshots.lock().unwrap();
    assert_eq!(snaps.len(), 4);

    // 0: After reveal while visible -> still visible, configured=true, effective=true.
    assert!(snaps[0].compact_visible);
    assert!(snaps[0].configured_click_through);
    assert!(snaps[0].effective_click_through);

    // 1: Hidden -> click_through state untouched.
    assert!(!snaps[1].compact_visible);
    assert!(snaps[1].configured_click_through);
    assert!(snaps[1].effective_click_through);

    // 2: Woken from hidden by reveal_compact_view -> visible, configured=true, effective=true!
    assert!(snaps[2].compact_visible);
    assert!(snaps[2].configured_click_through);
    assert!(snaps[2].effective_click_through);

    // 3: Reveal during suspension -> still configured=true, effective=false!
    assert!(snaps[3].compact_visible);
    assert!(snaps[3].configured_click_through);
    assert!(!snaps[3].effective_click_through);

    // Zero ConfigChanged emitted by any reveal_compact_view() or tray loss.
    assert!(emitted.lock().unwrap().is_empty());

    // apply_click_through only called at startup(true) and tray loss(false) — NEVER by reveal!
    assert_eq!(
        *log.applied_click_through.lock().unwrap(),
        vec![true, false]
    );
    assert_eq!(log.reveal_timer_starts.load(Ordering::SeqCst), 3);

    // All scenes before tray loss kept the "穿透" badge; post-suspension scenes had it hidden.
    let scenes = log.rendered_scenes.lock().unwrap();
    assert!(has_warning_click_through_badge(&scenes[0]));
    assert!(!has_warning_click_through_badge(scenes.last().unwrap()));
}

#[test]
fn tray_loss_and_recovery_while_hidden_updates_click_through_and_defers_badge_redraw_until_show() {
    let (mut backend, log) = ClickThroughFakeBackend::new();
    backend.tray_add_outcomes.extend([false, true]);
    let tx = backend.event_sender();
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            click_through: true,
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        StaticSlot::new(None),
        StaticSlot::new(InventoryState::Loading),
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Hide Compact View.
                tx.send(ScriptEvent::TrayLeftClick).unwrap();
                // 2. Lose tray while hidden -> suspends immediately without rendering while hidden.
                tx.send(ScriptEvent::TaskbarCreated).unwrap();
                // 3. Re-show while suspended -> renders without "穿透" badge.
                tx.send(ScriptEvent::TrayLeftClick).unwrap();
                // 4. Hide again, recover tray while hidden -> restores click-through without rendering.
                tx.send(ScriptEvent::TrayLeftClick).unwrap();
                tx.send(ScriptEvent::TrayRetryTick).unwrap();
                // 5. Re-show after recovery -> renders with "穿透" badge again.
                tx.send(ScriptEvent::TrayLeftClick).unwrap();
                let _ = inspect(&tx);

                h.request_exit();
            }));
        },
        move |ev| emitted_cb.lock().unwrap().push(ev),
    );
    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    assert!(emitted.lock().unwrap().is_empty());
    assert_eq!(
        *log.applied_click_through.lock().unwrap(),
        vec![true, false, true]
    );

    // Exactly 3 renders: startup (ON) + show-while-suspended (OFF) + show-after-recovery (ON).
    let scenes = log.rendered_scenes.lock().unwrap();
    assert_eq!(scenes.len(), 3);
    assert!(has_warning_click_through_badge(&scenes[0]));
    assert!(!has_warning_click_through_badge(&scenes[1]));
    assert!(has_warning_click_through_badge(&scenes[2]));
}
