#![cfg(feature = "test-support")]

use desktop_ui::test_support::{
    D2DERR_RECREATE_TARGET_CODE, DXGI_ERROR_DEVICE_REMOVED_CODE, DXGI_ERROR_DEVICE_RESET_CODE,
    DeviceRecoveryTracker, RenderPauseState, display_state_is_off, is_device_lost_hresult,
};

// ---------------------------------------------------------------------------
// Slice 1: Pure RenderPauseState, DeviceRecoveryTracker & HRESULT classification
// ---------------------------------------------------------------------------

#[test]
fn render_pause_state_truth_table_and_transition_edges() {
    let mut state = RenderPauseState::new();
    assert!(!state.is_paused());
    assert!(!state.session_locked());
    assert!(!state.system_suspended());
    assert!(!state.display_off());

    // Initial display-on or duplicate false events never emit transitions.
    assert_eq!(state.set_display_off(false), None);
    assert_eq!(state.set_session_locked(false), None);
    assert_eq!(state.set_system_suspended(false), None);
    assert!(!state.is_paused());

    // Single source: session lock -> paused flips false -> true once.
    assert_eq!(state.set_session_locked(true), Some(true));
    assert!(state.is_paused());
    // Duplicate lock event produces no extra transition.
    assert_eq!(state.set_session_locked(true), None);
    assert!(state.is_paused());

    // Unlock -> paused flips true -> false once.
    assert_eq!(state.set_session_locked(false), Some(false));
    assert!(!state.is_paused());
    assert_eq!(state.set_session_locked(false), None);

    // Single source: system suspend.
    assert_eq!(state.set_system_suspended(true), Some(true));
    assert_eq!(state.set_system_suspended(true), None);
    assert_eq!(state.set_system_suspended(false), Some(false));

    // Single source: display off.
    assert_eq!(state.set_display_off(true), Some(true));
    assert_eq!(state.set_display_off(true), None);
    assert_eq!(state.set_display_off(false), Some(false));
}

#[test]
fn render_pause_state_overlapping_sources_only_emit_outer_edges() {
    let mut state = RenderPauseState::new();

    // Lock enters pause (false -> true).
    assert_eq!(state.set_session_locked(true), Some(true));
    // Display turns off while already locked -> stays paused, no event.
    assert_eq!(state.set_display_off(true), None);
    // System suspends while locked & display off -> stays paused, no event.
    assert_eq!(state.set_system_suspended(true), None);
    assert!(state.is_paused());

    // System resumes -> still locked & display off -> no event.
    assert_eq!(state.set_system_suspended(false), None);
    assert!(state.is_paused());

    // Display turns back on -> still locked -> no event.
    assert_eq!(state.set_display_off(false), None);
    assert!(state.is_paused());

    // Session unlocks -> last pause source cleared -> flips true -> false!
    assert_eq!(state.set_session_locked(false), Some(false));
    assert!(!state.is_paused());
}

#[test]
fn display_state_mapping_matches_console_display_state_spec() {
    // 0 = off -> paused (true); 1 = on -> active (false); 2 = dimmed -> active (false).
    assert_eq!(display_state_is_off(0), Some(true));
    assert_eq!(display_state_is_off(1), Some(false));
    assert_eq!(display_state_is_off(2), Some(false));
    assert_eq!(display_state_is_off(3), None);
    assert_eq!(display_state_is_off(u32::MAX), None);
}

#[test]
fn device_recovery_tracker_counts_consecutive_failures_and_resets_on_success() {
    let mut tracker = DeviceRecoveryTracker::new();
    assert_eq!(DeviceRecoveryTracker::MAX_CONSECUTIVE_FAILURES, 3);
    assert_eq!(tracker.consecutive_failures(), 0);
    assert!(!tracker.is_exhausted());

    // 1st and 2nd failures are not exhausted yet.
    assert!(!tracker.record_failure());
    assert_eq!(tracker.consecutive_failures(), 1);
    assert!(!tracker.is_exhausted());

    assert!(!tracker.record_failure());
    assert_eq!(tracker.consecutive_failures(), 2);
    assert!(!tracker.is_exhausted());

    // Any success immediately resets consecutive failure count to 0.
    tracker.record_success();
    assert_eq!(tracker.consecutive_failures(), 0);
    assert!(!tracker.is_exhausted());

    // Fresh 3 consecutive failures hit exhaustion on the 3rd.
    assert!(!tracker.record_failure());
    assert!(!tracker.record_failure());
    assert!(tracker.record_failure());
    assert_eq!(tracker.consecutive_failures(), 3);
    assert!(tracker.is_exhausted());

    // Further failures stay exhausted without overflow.
    assert!(tracker.record_failure());
    assert!(tracker.is_exhausted());
}

#[test]
fn is_device_lost_hresult_recognizes_expected_d2d_and_dxgi_codes_only() {
    assert!(is_device_lost_hresult(D2DERR_RECREATE_TARGET_CODE));
    assert!(is_device_lost_hresult(DXGI_ERROR_DEVICE_REMOVED_CODE));
    assert!(is_device_lost_hresult(DXGI_ERROR_DEVICE_RESET_CODE));

    // Exact Windows SDK HRESULT numeric encodings.
    assert_eq!(D2DERR_RECREATE_TARGET_CODE, 0x8899_000C_u32 as i32);
    assert_eq!(DXGI_ERROR_DEVICE_REMOVED_CODE, 0x887A_0005_u32 as i32);
    assert_eq!(DXGI_ERROR_DEVICE_RESET_CODE, 0x887A_0007_u32 as i32);

    // Non-device-lost HRESULTs must not be misclassified.
    assert!(!is_device_lost_hresult(0)); // S_OK
    assert!(!is_device_lost_hresult(0x8000_4005_u32 as i32)); // E_FAIL
    assert!(!is_device_lost_hresult(0x8007_000E_u32 as i32)); // E_OUTOFMEMORY
    assert!(!is_device_lost_hresult(0x887A_0001_u32 as i32)); // DXGI_ERROR_INVALID_CALL
}

// ---------------------------------------------------------------------------
// Slice 2 & 3: Host Render Pause, WM_DEVICECHANGE Forwarding & Device-Lost Recovery
// ---------------------------------------------------------------------------

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, InventoryState, MetricSnapshot, MetricValue, ThemeMode,
    UiEvent,
};
use desktop_ui::test_support::{
    CompactScene, HostBackend, HostController, MenuCommand, MonitorDescriptor, PixelRect,
    RenderError, RendererBackendKind, ResolvedTheme, SharedGpuStack, WakeupMessage, WakeupPoster,
    WindowInfo, dispatch_device_change, dispatch_display_change, dispatch_display_power,
    dispatch_dpi_changed, dispatch_menu_command, dispatch_power_suspend,
    dispatch_reveal_highlight_tick, dispatch_session_lock, dispatch_setting_change,
    dispatch_wakeup, run_host_with_backend, select_d3d_device_with_fallback,
};
use desktop_ui::{StateReadSlot, UiError};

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

    fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for TestSlot<T> {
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

struct TestPoster {
    tx: Mutex<mpsc::Sender<ScriptStep>>,
}

impl WakeupPoster for TestPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(ScriptStep::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

enum ScriptStep {
    Wakeup(WakeupMessage),
    SessionLock(bool),
    PowerSuspend(bool),
    DisplayPower(bool),
    DeviceChange,
    SettingChange,
    RevealHighlightTick,
    MenuCommand(MenuCommand),
    DpiChanged { new_dpi: u32, suggested: PixelRect },
    DisplayChange,
    Barrier(mpsc::Sender<()>),
}

#[derive(Clone, Default)]
struct FaultBackendLog {
    steps: Arc<Mutex<Vec<&'static str>>>,
    rendered_scenes: Arc<Mutex<Vec<CompactScene>>>,
    size_syncs: Arc<Mutex<Vec<(f32, f32)>>>,
    recreate_attempts: Arc<AtomicUsize>,
    destroyed_tray: Arc<AtomicBool>,
    destroyed_renderer: Arc<AtomicBool>,
    destroyed_desktop_layer: Arc<AtomicBool>,
    destroyed_windows: Arc<AtomicBool>,
}

struct FaultBackend {
    rx: mpsc::Receiver<ScriptStep>,
    tx: mpsc::Sender<ScriptStep>,
    poster: Arc<TestPoster>,
    system_is_light: Arc<AtomicBool>,
    monitors: Vec<MonitorDescriptor>,
    render_outcomes: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    placement_outcomes: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
    recreate_outcomes: Arc<Mutex<VecDeque<Result<(), UiError>>>>,
    log: FaultBackendLog,
}

impl FaultBackend {
    fn new() -> (Self, FaultBackendLog) {
        let (tx, rx) = mpsc::channel();
        let poster = Arc::new(TestPoster {
            tx: Mutex::new(tx.clone()),
        });
        let log = FaultBackendLog::default();
        (
            Self {
                rx,
                tx,
                poster,
                system_is_light: Arc::new(AtomicBool::new(false)),
                monitors: Vec::new(),
                render_outcomes: Arc::new(Mutex::new(VecDeque::new())),
                placement_outcomes: Arc::new(Mutex::new(VecDeque::new())),
                recreate_outcomes: Arc::new(Mutex::new(VecDeque::new())),
                log: log.clone(),
            },
            log,
        )
    }

    fn sender(&self) -> mpsc::Sender<ScriptStep> {
        self.tx.clone()
    }

    fn light_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.system_is_light)
    }

    fn render_queue(&self) -> Arc<Mutex<VecDeque<Result<(), RenderError>>>> {
        Arc::clone(&self.render_outcomes)
    }

    fn placement_queue(&self) -> Arc<Mutex<VecDeque<Result<(), RenderError>>>> {
        Arc::clone(&self.placement_outcomes)
    }

    fn recreate_queue(&self) -> Arc<Mutex<VecDeque<Result<(), UiError>>>> {
        Arc::clone(&self.recreate_outcomes)
    }
}

impl HostBackend for FaultBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        self.log.steps.lock().unwrap().push("init_windows");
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
        Ok(())
    }

    fn recreate_renderer(&mut self) -> Result<(), UiError> {
        self.log.recreate_attempts.fetch_add(1, Ordering::SeqCst);
        self.log.steps.lock().unwrap().push("recreate_renderer");
        match self.recreate_outcomes.lock().unwrap().pop_front() {
            Some(res) => res,
            None => Ok(()),
        }
    }

    fn sync_window_size(&mut self, width_dip: f32, height_dip: f32) -> Result<(), RenderError> {
        self.log
            .size_syncs
            .lock()
            .unwrap()
            .push((width_dip, height_dip));
        Ok(())
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        self.monitors.clone()
    }

    fn apply_window_placement(&mut self, _rect: PixelRect, _dpi: u32) -> Result<(), RenderError> {
        self.log
            .steps
            .lock()
            .unwrap()
            .push("apply_window_placement");
        match self.placement_outcomes.lock().unwrap().pop_front() {
            Some(res) => res,
            None => Ok(()),
        }
    }

    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
        self.log.steps.lock().unwrap().push("render_frame");
        if let Some(res) = self.render_outcomes.lock().unwrap().pop_front() {
            res?;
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

    fn run_event_loop(&mut self, controller: &mut HostController) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(step) => {
                    let should_exit = match step {
                        ScriptStep::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                        ScriptStep::SessionLock(locked) => {
                            dispatch_session_lock(self, controller, locked)
                        }
                        ScriptStep::PowerSuspend(suspended) => {
                            dispatch_power_suspend(self, controller, suspended)
                        }
                        ScriptStep::DisplayPower(off) => {
                            dispatch_display_power(self, controller, off)
                        }
                        ScriptStep::DeviceChange => {
                            dispatch_device_change(controller);
                            false
                        }
                        ScriptStep::SettingChange => dispatch_setting_change(self, controller),
                        ScriptStep::RevealHighlightTick => {
                            dispatch_reveal_highlight_tick(self, controller)
                        }
                        ScriptStep::MenuCommand(cmd) => {
                            dispatch_menu_command(self, controller, cmd)
                        }
                        ScriptStep::DpiChanged { new_dpi, suggested } => {
                            dispatch_dpi_changed(self, controller, new_dpi, suggested)
                        }
                        ScriptStep::DisplayChange => dispatch_display_change(self, controller),
                        ScriptStep::Barrier(done) => {
                            let _ = done.send(());
                            false
                        }
                    };
                    if should_exit {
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
        self.log.steps.lock().unwrap().push("destroy_tray");
    }

    fn destroy_renderer(&mut self) {
        self.log.destroyed_renderer.store(true, Ordering::SeqCst);
        self.log.steps.lock().unwrap().push("destroy_renderer");
    }

    fn destroy_desktop_layer(&mut self) {
        self.log
            .destroyed_desktop_layer
            .store(true, Ordering::SeqCst);
        self.log.steps.lock().unwrap().push("destroy_desktop_layer");
    }

    fn destroy_windows(&mut self) {
        self.log.destroyed_windows.store(true, Ordering::SeqCst);
        self.log.steps.lock().unwrap().push("destroy_windows");
    }
}

fn sync_barrier(tx: &mpsc::Sender<ScriptStep>) {
    let (done_tx, done_rx) = mpsc::channel();
    tx.send(ScriptStep::Barrier(done_tx)).unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("host loop should reach barrier");
}

#[test]
fn host_render_pause_suppresses_redraws_emits_transitions_only_and_renders_once_on_resume() {
    let (backend, log) = FaultBackend::new();
    let tx = backend.sender();
    let light_flag = backend.light_flag();

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

    let snap_bg = Arc::clone(&snap_slot);
    let events_cb = Arc::clone(&events);
    let log_bg = log.clone();
    let mut worker: Option<thread::JoinHandle<()>> = None;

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
                // Initial frame rendered (1), initial snapshot read (1).
                assert_eq!(log_bg.rendered_scenes.lock().unwrap().len(), 1);
                let initial_reads = snap_bg.read_count();

                // Initial display-on broadcast from RegisterPowerSettingNotification -> 0 events, 0 frames.
                tx.send(ScriptStep::DisplayPower(false)).unwrap();
                sync_barrier(&tx);
                assert_eq!(log_bg.rendered_scenes.lock().unwrap().len(), 1);

                // Enter Render Pause via session lock -> emits PowerPauseChanged { paused: true }.
                tx.send(ScriptStep::SessionLock(true)).unwrap();
                // Duplicate lock + overlapping suspend & display off -> 0 extra events.
                tx.send(ScriptStep::SessionLock(true)).unwrap();
                tx.send(ScriptStep::PowerSuspend(true)).unwrap();
                tx.send(ScriptStep::DisplayPower(true)).unwrap();
                sync_barrier(&tx);

                // During Render Pause: snapshot wakeups, theme changes, and reveal ticks MUST NOT redraw.
                snap_bg.set(Some(snapshot_with_cpu(77.0)));
                h.notify_snapshot();
                sync_barrier(&tx);
                snap_bg.set(Some(snapshot_with_cpu(88.0)));
                h.notify_snapshot();
                light_flag.store(true, Ordering::SeqCst);
                tx.send(ScriptStep::SettingChange).unwrap();
                tx.send(ScriptStep::RevealHighlightTick).unwrap();
                sync_barrier(&tx);

                assert_eq!(
                    log_bg.rendered_scenes.lock().unwrap().len(),
                    1,
                    "zero frames may be rendered while Render Pause is active"
                );
                assert_eq!(
                    snap_bg.read_count(),
                    initial_reads,
                    "snapshot_slot should not even be polled while paused"
                );

                // Partial unpauses while another pause source remains active -> still paused, 0 frames.
                tx.send(ScriptStep::PowerSuspend(false)).unwrap();
                tx.send(ScriptStep::DisplayPower(false)).unwrap();
                sync_barrier(&tx);
                assert_eq!(log_bg.rendered_scenes.lock().unwrap().len(), 1);

                // Final pause source cleared -> emits PowerPauseChanged { paused: false },
                // polls snapshot_slot once, rebuilds scene (including light theme), and renders ONCE!
                tx.send(ScriptStep::SessionLock(false)).unwrap();
                // Duplicate unlock -> 0 extra events and 0 extra frames.
                tx.send(ScriptStep::SessionLock(false)).unwrap();
                sync_barrier(&tx);

                let scenes = log_bg.rendered_scenes.lock().unwrap();
                assert_eq!(
                    scenes.len(),
                    2,
                    "exiting Render Pause must render exactly ONE frame with latest state"
                );
                assert_eq!(scenes[1].theme, ResolvedTheme::Light);
                assert_eq!(scenes[1].layout.rings[0].primary_text, "88%");
                assert_eq!(snap_bg.read_count(), initial_reads + 1);
                drop(scenes);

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
    assert!(res.is_ok(), "host exited with error: {res:?}");
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            UiEvent::PowerPauseChanged { paused: true },
            UiEvent::PowerPauseChanged { paused: false },
        ]
    );
}

#[test]
fn exiting_render_pause_while_user_hidden_defers_render_until_shown() {
    let (backend, log) = FaultBackend::new();
    let tx = backend.sender();
    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);

    let snap_bg = Arc::clone(&snap_slot);
    let log_bg = log.clone();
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
                // User hides Compact View via tray toggle.
                tx.send(ScriptStep::MenuCommand(
                    MenuCommand::ToggleCompactVisibility,
                ))
                .unwrap();
                // Enter Render Pause, update snapshot, exit Render Pause while still hidden.
                tx.send(ScriptStep::DisplayPower(true)).unwrap();
                snap_bg.set(Some(snapshot_with_cpu(55.0)));
                h.notify_snapshot();
                tx.send(ScriptStep::DisplayPower(false)).unwrap();
                sync_barrier(&tx);

                assert_eq!(
                    log_bg.rendered_scenes.lock().unwrap().len(),
                    1,
                    "hidden Compact View must not render on unpause"
                );

                // User shows Compact View again -> renders the fresh 55% scene once.
                tx.send(ScriptStep::MenuCommand(
                    MenuCommand::ToggleCompactVisibility,
                ))
                .unwrap();
                sync_barrier(&tx);

                let scenes = log_bg.rendered_scenes.lock().unwrap();
                assert_eq!(scenes.len(), 2);
                assert_eq!(scenes[1].layout.rings[0].primary_text, "55%");
                drop(scenes);

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());
}

#[test]
fn device_change_forwards_every_event_verbatim_without_debouncing_even_while_paused() {
    let (backend, _log) = FaultBackend::new();
    let tx = backend.sender();
    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let events_cb = Arc::clone(&events);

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
                // 3 rapid WM_DEVICECHANGE events while active.
                tx.send(ScriptStep::DeviceChange).unwrap();
                tx.send(ScriptStep::DeviceChange).unwrap();
                tx.send(ScriptStep::DeviceChange).unwrap();
                // 2 more while paused.
                tx.send(ScriptStep::SessionLock(true)).unwrap();
                tx.send(ScriptStep::DeviceChange).unwrap();
                tx.send(ScriptStep::DeviceChange).unwrap();
                sync_barrier(&tx);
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
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            UiEvent::DeviceTopologyChanged,
            UiEvent::DeviceTopologyChanged,
            UiEvent::DeviceTopologyChanged,
            UiEvent::PowerPauseChanged { paused: true },
            UiEvent::DeviceTopologyChanged,
            UiEvent::DeviceTopologyChanged,
        ]
    );
}

#[test]
fn transient_device_lost_recovers_and_resets_consecutive_failure_counter() {
    let (backend, log) = FaultBackend::new();
    let tx = backend.sender();
    let render_q = backend.render_queue();
    let recreate_q = backend.recreate_queue();

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);
    let log_bg = log.clone();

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
                // Burst 1: render hits D2DERR_RECREATE_TARGET; recreate fails twice, succeeds 3rd time.
                render_q
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "D2DERR_RECREATE_TARGET".into(),
                    )));
                render_q.lock().unwrap().push_back(Ok(()));
                {
                    let mut rq = recreate_q.lock().unwrap();
                    rq.push_back(Err(UiError::RendererInitFailed("fail 1".into())));
                    rq.push_back(Err(UiError::RendererInitFailed("fail 2".into())));
                    rq.push_back(Ok(()));
                }
                snap_bg.set(Some(snapshot_with_cpu(31.0)));
                h.notify_snapshot();
                sync_barrier(&tx);

                assert_eq!(log_bg.recreate_attempts.load(Ordering::SeqCst), 3);
                assert_eq!(
                    log_bg
                        .rendered_scenes
                        .lock()
                        .unwrap()
                        .last()
                        .unwrap()
                        .layout
                        .rings[0]
                        .primary_text,
                    "31%"
                );

                // Burst 2: DXGI_ERROR_DEVICE_REMOVED; recreate fails twice AGAIN then succeeds.
                // Must STILL recover because Burst 1's success reset the counter to 0!
                render_q
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_REMOVED".into(),
                    )));
                render_q.lock().unwrap().push_back(Ok(()));
                {
                    let mut rq = recreate_q.lock().unwrap();
                    rq.push_back(Err(UiError::RendererInitFailed("fail 1b".into())));
                    rq.push_back(Err(UiError::RendererInitFailed("fail 2b".into())));
                    rq.push_back(Ok(()));
                }
                snap_bg.set(Some(snapshot_with_cpu(64.0)));
                h.notify_snapshot();
                sync_barrier(&tx);

                assert_eq!(log_bg.recreate_attempts.load(Ordering::SeqCst), 6);
                assert_eq!(
                    log_bg
                        .rendered_scenes
                        .lock()
                        .unwrap()
                        .last()
                        .unwrap()
                        .layout
                        .rings[0]
                        .primary_text,
                    "64%"
                );

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(
        res.is_ok(),
        "transient device-lost bursts with reset counter must recover cleanly: {res:?}"
    );
}

#[test]
fn device_lost_during_placement_resize_recovers_and_redraws_fresh_swap_chain() {
    let (mut backend, log) = FaultBackend::new();
    backend.monitors = vec![MonitorDescriptor {
        device_path: r"\\?\DISPLAY#PRIMARY".into(),
        is_primary: true,
        work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
        dpi: 144,
    }];
    let tx = backend.sender();
    let placement_q = backend.placement_queue();
    let recreate_q = backend.recreate_queue();

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let log_bg = log.clone();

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
                // Inject DeviceLost during WM_DPICHANGED swap-chain resize; first recreate fails, second succeeds.
                placement_q
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_RESET".into(),
                    )));
                placement_q.lock().unwrap().push_back(Ok(()));
                {
                    let mut rq = recreate_q.lock().unwrap();
                    rq.push_back(Err(UiError::RendererInitFailed("resize rebuild 1".into())));
                    rq.push_back(Ok(()));
                }
                tx.send(ScriptStep::DpiChanged {
                    new_dpi: 144,
                    suggested: PixelRect {
                        x: 100,
                        y: 100,
                        width: 432,
                        height: 240,
                    },
                })
                .unwrap();
                sync_barrier(&tx);

                assert_eq!(log_bg.recreate_attempts.load(Ordering::SeqCst), 2);
                assert_eq!(log_bg.rendered_scenes.lock().unwrap().len(), 2);

                // Also verify WM_DISPLAYCHANGE with DeviceLost recovers cleanly.
                placement_q
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_REMOVED".into(),
                    )));
                placement_q.lock().unwrap().push_back(Ok(()));
                recreate_q.lock().unwrap().push_back(Ok(()));
                tx.send(ScriptStep::DisplayChange).unwrap();
                sync_barrier(&tx);

                assert_eq!(log_bg.recreate_attempts.load(Ordering::SeqCst), 3);
                assert_eq!(
                    log_bg.rendered_scenes.lock().unwrap().len(),
                    3,
                    "recreated swap chain after resize device-lost must render immediately"
                );

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok(), "placement resize device-lost failed: {res:?}");
}

#[test]
fn three_consecutive_recreate_failures_tear_down_everything_and_return_device_lost_exhausted() {
    let (backend, log) = FaultBackend::new();
    let render_q = backend.render_queue();
    let recreate_q = backend.recreate_queue();

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                render_q
                    .lock()
                    .unwrap()
                    .push_back(Err(RenderError::DeviceLost(
                        "DXGI_ERROR_DEVICE_REMOVED".into(),
                    )));
                {
                    let mut rq = recreate_q.lock().unwrap();
                    rq.push_back(Err(UiError::RendererInitFailed("fail 1".into())));
                    rq.push_back(Err(UiError::RendererInitFailed("fail 2".into())));
                    rq.push_back(Err(UiError::RendererInitFailed("fail 3".into())));
                }
                snap_bg.set(Some(snapshot_with_cpu(99.0)));
                h.notify_snapshot();
            }));
        },
        |_| {},
    )
    .expect_err("3 consecutive recovery failures must return DeviceLostExhausted");

    if let Some(w) = worker {
        w.join().unwrap();
    }

    assert!(matches!(err, UiError::DeviceLostExhausted));
    assert_eq!(log.recreate_attempts.load(Ordering::SeqCst), 3);
    assert!(log.destroyed_tray.load(Ordering::SeqCst));
    assert!(log.destroyed_renderer.load(Ordering::SeqCst));
    assert!(log.destroyed_desktop_layer.load(Ordering::SeqCst));
    assert!(log.destroyed_windows.load(Ordering::SeqCst));

    // Verify teardown ordering: tray, renderer, desktop_layer strictly before destroy_windows.
    let steps = log.steps.lock().unwrap();
    let idx = |name: &str| {
        steps
            .iter()
            .rposition(|&s| s == name)
            .unwrap_or_else(|| panic!("missing teardown step {name}"))
    };
    assert!(idx("destroy_tray") < idx("destroy_windows"));
    assert!(idx("destroy_renderer") < idx("destroy_windows"));
    assert!(idx("destroy_desktop_layer") < idx("destroy_windows"));
}

#[test]
fn persistent_device_lost_after_recreate_exhausts_after_three_attempts() {
    let (backend, log) = FaultBackend::new();
    let render_q = backend.render_queue();

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Initial render succeeds; next snapshot hits DeviceLost and all 3 retry renders
                // after recreate_renderer() ALSO return DeviceLost -> must exhaust after 3 tries!
                let mut q = render_q.lock().unwrap();
                for i in 0..4 {
                    q.push_back(Err(RenderError::DeviceLost(format!("lost #{i}"))));
                }
                drop(q);
                snap_bg.set(Some(snapshot_with_cpu(42.0)));
                h.notify_snapshot();
            }));
        },
        |_| {},
    )
    .expect_err("persistent DeviceLost after 3 recreates must exhaust");

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(matches!(err, UiError::DeviceLostExhausted));
    assert_eq!(log.recreate_attempts.load(Ordering::SeqCst), 3);
    assert!(log.destroyed_tray.load(Ordering::SeqCst));
    assert!(log.destroyed_renderer.load(Ordering::SeqCst));
    assert!(log.destroyed_desktop_layer.load(Ordering::SeqCst));
    assert!(log.destroyed_windows.load(Ordering::SeqCst));
}

#[test]
fn non_device_lost_fatal_render_error_exits_without_retrying_recreate() {
    let (backend, log) = FaultBackend::new();
    let render_q = backend.render_queue();

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                render_q.lock().unwrap().push_back(Err(RenderError::Fatal(
                    UiError::RendererInitFailed("unexpected fatal error".into()),
                )));
                snap_bg.set(Some(snapshot_with_cpu(12.0)));
                h.notify_snapshot();
            }));
        },
        |_| {},
    )
    .expect_err("fatal render error must exit with that error");

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(matches!(err, UiError::RendererInitFailed(ref s) if s.contains("unexpected fatal")));
    assert_eq!(log.recreate_attempts.load(Ordering::SeqCst), 0);
    assert!(log.destroyed_tray.load(Ordering::SeqCst));
    assert!(log.destroyed_renderer.load(Ordering::SeqCst));
    assert!(log.destroyed_desktop_layer.load(Ordering::SeqCst));
    assert!(log.destroyed_windows.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// Slice 4 (#52): Shared GPU device stack ownership, drop order, and recovery
// ---------------------------------------------------------------------------

struct TrackedSharedDevices {
    generation: usize,
    backend_kind: RendererBackendKind,
    events: Arc<Mutex<Vec<String>>>,
}

impl Drop for TrackedSharedDevices {
    fn drop(&mut self) {
        self.events
            .lock()
            .unwrap()
            .push(format!("drop_shared:{}", self.generation));
    }
}

struct TrackedWindowRenderer {
    generation: usize,
    events: Arc<Mutex<Vec<String>>>,
}

impl Drop for TrackedWindowRenderer {
    fn drop(&mut self) {
        self.events
            .lock()
            .unwrap()
            .push(format!("drop_window:{}", self.generation));
    }
}

#[test]
fn shared_gpu_stack_creates_shared_before_window_and_drops_window_before_shared() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut stack: SharedGpuStack<TrackedSharedDevices, TrackedWindowRenderer> =
        SharedGpuStack::new();
    assert!(!stack.is_initialized());
    assert!(stack.shared().is_none());
    assert!(stack.parts_mut().is_none());

    let ev_shared = Arc::clone(&events);
    let ev_window = Arc::clone(&events);
    stack
        .init(
            move || {
                let (generation, kind) = select_d3d_device_with_fallback(|kind| match kind {
                    RendererBackendKind::Hardware => Err("hw unavailable"),
                    RendererBackendKind::Warp => Ok(1usize),
                })?;
                ev_shared
                    .lock()
                    .unwrap()
                    .push(format!("create_shared:{generation}:{kind:?}"));
                Ok(TrackedSharedDevices {
                    generation,
                    backend_kind: kind,
                    events: Arc::clone(&ev_shared),
                })
            },
            move |shared| {
                ev_window
                    .lock()
                    .unwrap()
                    .push(format!("create_window:{}", shared.generation));
                Ok(TrackedWindowRenderer {
                    generation: shared.generation,
                    events: Arc::clone(&ev_window),
                })
            },
        )
        .expect("init with WARP fallback should succeed");

    assert!(stack.is_initialized());
    assert_eq!(
        stack.shared().unwrap().backend_kind,
        RendererBackendKind::Warp
    );
    let (shared, window) = stack.parts_mut().expect("parts_mut should be Some");
    assert_eq!(shared.generation, 1);
    assert_eq!(window.generation, 1);

    let ev_flush = Arc::clone(&events);
    stack.destroy(move |shared| {
        ev_flush
            .lock()
            .unwrap()
            .push(format!("flush_shared:{}", shared.generation));
    });
    assert!(!stack.is_initialized());

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "create_shared:1:Warp",
            "create_window:1",
            "drop_window:1",
            "flush_shared:1",
            "drop_shared:1",
        ]
    );
}

#[test]
fn shared_gpu_stack_implicit_drop_also_drops_window_before_shared() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let mut stack: SharedGpuStack<TrackedSharedDevices, TrackedWindowRenderer> =
            SharedGpuStack::new();
        let ev_s = Arc::clone(&events);
        let ev_w = Arc::clone(&events);
        stack
            .init(
                move || {
                    ev_s.lock().unwrap().push("create_shared:1".into());
                    Ok(TrackedSharedDevices {
                        generation: 1,
                        backend_kind: RendererBackendKind::Hardware,
                        events: Arc::clone(&ev_s),
                    })
                },
                move |shared| {
                    ev_w.lock()
                        .unwrap()
                        .push(format!("create_window:{}", shared.generation));
                    Ok(TrackedWindowRenderer {
                        generation: shared.generation,
                        events: Arc::clone(&ev_w),
                    })
                },
            )
            .unwrap();
    }

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "create_shared:1",
            "create_window:1",
            "drop_window:1",
            "drop_shared:1",
        ]
    );
}

#[test]
fn shared_gpu_stack_rolls_back_shared_devices_if_window_init_fails() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut stack: SharedGpuStack<TrackedSharedDevices, TrackedWindowRenderer> =
        SharedGpuStack::new();

    let ev_s = Arc::clone(&events);
    let err = stack
        .init(
            move || {
                ev_s.lock().unwrap().push("create_shared:1".into());
                Ok(TrackedSharedDevices {
                    generation: 1,
                    backend_kind: RendererBackendKind::Hardware,
                    events: Arc::clone(&ev_s),
                })
            },
            |_shared| Err(UiError::RendererInitFailed("swap chain failed".into())),
        )
        .expect_err("window init failure must propagate");

    assert!(matches!(err, UiError::RendererInitFailed(ref s) if s.contains("swap chain failed")));
    assert!(
        !stack.is_initialized(),
        "failed window init must not retain orphaned shared devices"
    );
    assert_eq!(
        *events.lock().unwrap(),
        vec!["create_shared:1", "drop_shared:1"]
    );
}

#[test]
fn shared_gpu_stack_recreate_tears_down_old_stack_then_rebuilds_shared_before_window() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut stack: SharedGpuStack<TrackedSharedDevices, TrackedWindowRenderer> =
        SharedGpuStack::new();

    let make_shared = |generation: usize, events: Arc<Mutex<Vec<String>>>| {
        move || {
            events
                .lock()
                .unwrap()
                .push(format!("create_shared:{generation}"));
            Ok(TrackedSharedDevices {
                generation,
                backend_kind: RendererBackendKind::Hardware,
                events: Arc::clone(&events),
            })
        }
    };
    let make_window = |events: Arc<Mutex<Vec<String>>>| {
        move |shared: &TrackedSharedDevices| {
            events
                .lock()
                .unwrap()
                .push(format!("create_window:{}", shared.generation));
            Ok(TrackedWindowRenderer {
                generation: shared.generation,
                events: Arc::clone(&events),
            })
        }
    };

    stack
        .init(
            make_shared(1, Arc::clone(&events)),
            make_window(Arc::clone(&events)),
        )
        .unwrap();

    // Recreate generation 1 -> generation 2: old window must drop, flush runs, old shared drops,
    // then new shared creates, then new window creates.
    let ev_flush = Arc::clone(&events);
    stack
        .recreate(
            move |shared| {
                ev_flush
                    .lock()
                    .unwrap()
                    .push(format!("flush_shared:{}", shared.generation));
            },
            make_shared(2, Arc::clone(&events)),
            make_window(Arc::clone(&events)),
        )
        .unwrap();

    assert_eq!(stack.shared().unwrap().generation, 2);

    // Failed recreate on shared device creation (both Hardware & WARP fail) leaves stack empty
    // and preserves RendererInitFailed semantics.
    let ev_flush2 = Arc::clone(&events);
    let err = stack
        .recreate(
            move |shared| {
                ev_flush2
                    .lock()
                    .unwrap()
                    .push(format!("flush_shared:{}", shared.generation));
            },
            || {
                select_d3d_device_with_fallback::<TrackedSharedDevices, _, _>(|kind| match kind {
                    RendererBackendKind::Hardware => Err("hw lost"),
                    RendererBackendKind::Warp => Err("warp lost"),
                })
                .map(|(d, _)| d)
            },
            make_window(Arc::clone(&events)),
        )
        .expect_err("both hardware and WARP failing must return RendererInitFailed");

    assert!(
        matches!(err, UiError::RendererInitFailed(ref msg) if msg.contains("hw lost") && msg.contains("warp lost"))
    );
    assert!(!stack.is_initialized());

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "create_shared:1",
            "create_window:1",
            "drop_window:1",
            "flush_shared:1",
            "drop_shared:1",
            "create_shared:2",
            "create_window:2",
            "drop_window:2",
            "flush_shared:2",
            "drop_shared:2",
        ]
    );
}

#[test]
fn host_recovery_with_shared_gpu_stack_rebuilds_shared_before_window_and_exhausts_at_three() {
    struct SharedStackBackend {
        rx: mpsc::Receiver<ScriptStep>,
        poster: Arc<TestPoster>,
        gpu: SharedGpuStack<TrackedSharedDevices, TrackedWindowRenderer>,
        next_gen: usize,
        shared_failures: Arc<Mutex<VecDeque<Result<(), UiError>>>>,
        render_failures: Arc<Mutex<VecDeque<Result<(), RenderError>>>>,
        events: Arc<Mutex<Vec<String>>>,
    }

    impl HostBackend for SharedStackBackend {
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
            let gen_id = self.next_gen;
            self.next_gen += 1;
            let events_s = Arc::clone(&self.events);
            let events_w = Arc::clone(&self.events);
            self.gpu.init(
                move || {
                    events_s
                        .lock()
                        .unwrap()
                        .push(format!("create_shared:{gen_id}"));
                    Ok(TrackedSharedDevices {
                        generation: gen_id,
                        backend_kind: RendererBackendKind::Hardware,
                        events: Arc::clone(&events_s),
                    })
                },
                move |shared| {
                    events_w
                        .lock()
                        .unwrap()
                        .push(format!("create_window:{}", shared.generation));
                    Ok(TrackedWindowRenderer {
                        generation: shared.generation,
                        events: Arc::clone(&events_w),
                    })
                },
            )
        }

        fn recreate_renderer(&mut self) -> Result<(), UiError> {
            let gen_id = self.next_gen;
            self.next_gen += 1;
            let next_shared_outcome = self.shared_failures.lock().unwrap().pop_front();
            let events_f = Arc::clone(&self.events);
            let events_s = Arc::clone(&self.events);
            let events_w = Arc::clone(&self.events);
            self.gpu.recreate(
                move |shared| {
                    events_f
                        .lock()
                        .unwrap()
                        .push(format!("flush_shared:{}", shared.generation));
                },
                move || {
                    if let Some(Err(err)) = next_shared_outcome {
                        events_s
                            .lock()
                            .unwrap()
                            .push(format!("create_shared_failed:{gen_id}"));
                        return Err(err);
                    }
                    events_s
                        .lock()
                        .unwrap()
                        .push(format!("create_shared:{gen_id}"));
                    Ok(TrackedSharedDevices {
                        generation: gen_id,
                        backend_kind: RendererBackendKind::Hardware,
                        events: Arc::clone(&events_s),
                    })
                },
                move |shared| {
                    events_w
                        .lock()
                        .unwrap()
                        .push(format!("create_window:{}", shared.generation));
                    Ok(TrackedWindowRenderer {
                        generation: shared.generation,
                        events: Arc::clone(&events_w),
                    })
                },
            )
        }

        fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
            let (shared, window) = self.gpu.parts_mut().ok_or_else(|| {
                RenderError::Fatal(UiError::RendererInitFailed("gpu stack missing".into()))
            })?;
            assert_eq!(shared.generation, window.generation);
            if let Some(outcome) = self.render_failures.lock().unwrap().pop_front() {
                return outcome;
            }
            self.events
                .lock()
                .unwrap()
                .push(format!("render:{}", shared.generation));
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
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                match self.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(ScriptStep::Wakeup(msg)) => {
                        if dispatch_wakeup(self, controller, msg) {
                            break;
                        }
                    }
                    Ok(ScriptStep::Barrier(done)) => {
                        let _ = done.send(());
                    }
                    Ok(_) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        fn destroy_renderer(&mut self) {
            let events_f = Arc::clone(&self.events);
            self.gpu.destroy(move |shared| {
                events_f
                    .lock()
                    .unwrap()
                    .push(format!("flush_shared:{}", shared.generation));
            });
        }
        fn destroy_windows(&mut self) {}
    }

    let (tx, rx) = mpsc::channel();
    let poster = Arc::new(TestPoster {
        tx: Mutex::new(tx.clone()),
    });
    let shared_failures = Arc::new(Mutex::new(VecDeque::new()));
    let render_failures = Arc::new(Mutex::new(VecDeque::new()));
    let events = Arc::new(Mutex::new(Vec::new()));

    let backend = SharedStackBackend {
        rx,
        poster,
        gpu: SharedGpuStack::new(),
        next_gen: 1,
        shared_failures: Arc::clone(&shared_failures),
        render_failures: Arc::clone(&render_failures),
        events: Arc::clone(&events),
    };

    let snap_slot = TestSlot::new(None);
    let inv_slot = TestSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);
    let sf_bg = Arc::clone(&shared_failures);
    let rf_bg = Arc::clone(&render_failures);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let err = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Burst 1: DeviceLost -> 1 shared rebuild failure -> 2nd succeeds & renders gen 3.
                rf_bg.lock().unwrap().push_back(Err(RenderError::DeviceLost(
                    "D2DERR_RECREATE_TARGET".into(),
                )));
                sf_bg
                    .lock()
                    .unwrap()
                    .push_back(Err(UiError::RendererInitFailed("transient".into())));
                sf_bg.lock().unwrap().push_back(Ok(()));
                snap_bg.set(Some(snapshot_with_cpu(40.0)));
                h.notify_snapshot();
                sync_barrier(&tx);

                // Burst 2: DeviceLost -> 3 consecutive shared rebuild failures -> DeviceLostExhausted.
                rf_bg.lock().unwrap().push_back(Err(RenderError::DeviceLost(
                    "DXGI_ERROR_DEVICE_REMOVED".into(),
                )));
                {
                    let mut sf = sf_bg.lock().unwrap();
                    sf.push_back(Err(UiError::RendererInitFailed("fail 1".into())));
                    sf.push_back(Err(UiError::RendererInitFailed("fail 2".into())));
                    sf.push_back(Err(UiError::RendererInitFailed("fail 3".into())));
                }
                snap_bg.set(Some(snapshot_with_cpu(80.0)));
                h.notify_snapshot();
            }));
        },
        |_| {},
    )
    .expect_err("3 consecutive shared rebuild failures must return DeviceLostExhausted");

    if let Some(w) = worker {
        w.join().unwrap();
    }

    assert!(matches!(err, UiError::DeviceLostExhausted));
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "create_shared:1",
            "create_window:1",
            "render:1",
            // Burst 1: old gen 1 tears down cleanly before attempting gen 2 (fails) and gen 3 (succeeds).
            "drop_window:1",
            "flush_shared:1",
            "drop_shared:1",
            "create_shared_failed:2",
            "create_shared:3",
            "create_window:3",
            "render:3",
            // Burst 2: old gen 3 tears down cleanly before 3 consecutive shared rebuild failures.
            "drop_window:3",
            "flush_shared:3",
            "drop_shared:3",
            "create_shared_failed:4",
            "create_shared_failed:5",
            "create_shared_failed:6",
        ]
    );
}
