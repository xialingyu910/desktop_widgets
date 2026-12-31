use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use app::metrics_worker::{DEVICE_CHANGE_DEBOUNCE, RESUME_WARMUP_DELAY};
use app::ports::{
    ClipboardError, ClipboardPort, Clock, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, CpuInventory, CpuMetrics, DiskMetrics,
    HardwareInventory, InventoryState, LogLevel, MemoryMetrics, MetricSnapshot, MetricValue,
    MetricsSelection, NetworkMetrics, RefreshInterval, StorageMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;

struct NoopLogGuard;

struct FakeConfigPort {
    config: AppConfig,
}

impl FakeConfigPort {
    fn new(config: AppConfig) -> Self {
        Self { config }
    }
}

impl SettingsPort for FakeConfigPort {
    fn save(&self, _config: &AppConfig) -> Result<(), ConfigError> {
        Ok(())
    }

    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError> {
        Ok(if enabled {
            AutostartStatus::Enabled
        } else {
            AutostartStatus::Disabled
        })
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }
}

impl ConfigPort for FakeConfigPort {
    type LogGuard = NoopLogGuard;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        Ok(ConfigLoadOutcome {
            config: self.config.clone(),
            storage_mode: StorageMode::Standard,
            warning: None,
        })
    }

    fn init_logging(
        &self,
        _cli_override: Option<LogLevel>,
        _config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        Ok(NoopLogGuard)
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn logs_dir(&self) -> PathBuf {
        PathBuf::from("test-logs")
    }
}

struct StubClipboard;

impl ClipboardPort for StubClipboard {
    fn try_write_unicode_text(&self, _text: &str) -> Result<(), ClipboardError> {
        Ok(())
    }
}

struct StubShell;

impl ShellPort for StubShell {
    fn open_directory(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }
}

fn sample_inventory(cpu_name: &str) -> HardwareInventory {
    HardwareInventory {
        cpu: CpuInventory {
            name: Some(cpu_name.to_owned()),
            ..CpuInventory::default()
        },
        ..HardwareInventory::default()
    }
}

struct ScriptedScanStep {
    entered_tx: Option<mpsc::Sender<()>>,
    release_rx: Option<mpsc::Receiver<()>>,
    result: Result<HardwareInventory, InventoryError>,
}

impl ScriptedScanStep {
    fn immediate(result: Result<HardwareInventory, InventoryError>) -> Self {
        Self {
            entered_tx: None,
            release_rx: None,
            result,
        }
    }

    fn gated(
        result: Result<HardwareInventory, InventoryError>,
    ) -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Self {
                entered_tx: Some(entered_tx),
                release_rx: Some(release_rx),
                result,
            },
            entered_rx,
            release_tx,
        )
    }
}

struct ScriptedInventoryScanner {
    steps: Mutex<VecDeque<ScriptedScanStep>>,
    scan_calls: Arc<AtomicUsize>,
}

impl ScriptedInventoryScanner {
    fn new(steps: Vec<ScriptedScanStep>) -> (Self, Arc<AtomicUsize>) {
        let scan_calls = Arc::new(AtomicUsize::new(0));
        (
            Self {
                steps: Mutex::new(VecDeque::from(steps)),
                scan_calls: Arc::clone(&scan_calls),
            },
            scan_calls,
        )
    }
}

impl InventoryScanning for ScriptedInventoryScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        self.scan_calls.fetch_add(1, Ordering::SeqCst);
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra inventory scan() call");
        if let Some(entered) = step.entered_tx {
            let _ = entered.send(());
        }
        if let Some(release) = step.release_rx {
            let _ = release.recv();
        }
        step.result
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        current.clone()
    }
}

struct ManualClockInner {
    origin: Instant,
    elapsed: Duration,
    waiters: Vec<Arc<Condvar>>,
    recorded_waits: Vec<(Duration, Duration)>,
    last_target: Option<Instant>,
}

#[derive(Clone)]
struct DeterministicManualClock {
    state: Arc<Mutex<ManualClockInner>>,
    waiter_entered: Arc<Condvar>,
}

impl DeterministicManualClock {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ManualClockInner {
                origin: Instant::now(),
                elapsed: Duration::ZERO,
                waiters: Vec::new(),
                recorded_waits: Vec::new(),
                last_target: None,
            })),
            waiter_entered: Arc::new(Condvar::new()),
        }
    }

    fn origin(&self) -> Instant {
        self.state.lock().unwrap().origin
    }

    fn advance(&self, delta: Duration) {
        let waiters = {
            let mut guard = self.state.lock().unwrap();
            guard.elapsed += delta;
            guard.waiters.clone()
        };
        for cvar in waiters {
            cvar.notify_all();
        }
    }

    fn wait_for_recorded_wait_count(&self, expected_count: usize) {
        let mut guard = self.state.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while guard.recorded_waits.len() < expected_count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {expected_count} recorded waits (got {:?})",
                guard.recorded_waits
            );
            let (next_guard, _) = self.waiter_entered.wait_timeout(guard, remaining).unwrap();
            guard = next_guard;
        }
    }

    fn recorded_waits(&self) -> Vec<(Duration, Duration)> {
        self.state.lock().unwrap().recorded_waits.clone()
    }

    /// Runs `f` while holding the clock state lock so an idle worker blocked in
    /// `rx.recv()` (no armed timers) cannot read `clock.now()` and arm
    /// `wait_until` mid-burst before all burst events are enqueued.
    fn with_frozen_clock(&self, f: impl FnOnce()) {
        let _guard = self.state.lock().unwrap();
        f();
    }
}

impl Clock for DeterministicManualClock {
    fn now(&self) -> Instant {
        let guard = self.state.lock().unwrap();
        guard.origin + guard.elapsed
    }

    fn wait_until<'a, T>(
        &self,
        cvar: &Arc<Condvar>,
        guard: MutexGuard<'a, T>,
        deadline: Instant,
    ) -> MutexGuard<'a, T> {
        {
            let mut st = self.state.lock().unwrap();
            let now = st.origin + st.elapsed;
            if now >= deadline {
                return guard;
            }
            let elapsed = st.elapsed;
            let timeout = deadline.saturating_duration_since(now);
            if st.last_target != Some(deadline) {
                st.recorded_waits.push((elapsed, timeout));
                st.last_target = Some(deadline);
            }
            if !st
                .waiters
                .iter()
                .any(|existing| Arc::ptr_eq(existing, cvar))
            {
                st.waiters.push(Arc::clone(cvar));
            }
            self.waiter_entered.notify_all();
        }
        let (next_guard, _) = cvar
            .wait_timeout(guard, Duration::from_millis(5))
            .unwrap_or_else(|err| err.into_inner());
        next_guard
    }
}

type NoticeMessage = (String, String);

struct TestUiChannels {
    snapshot_rx: mpsc::Receiver<()>,
    inventory_rx: mpsc::Receiver<()>,
    notice_rx: mpsc::Receiver<NoticeMessage>,
}

#[derive(Clone, Default)]
struct TestUiNotifier {
    snapshot_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    inventory_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    notice_tx: Arc<Mutex<Option<mpsc::Sender<NoticeMessage>>>>,
    exit_requested: Arc<AtomicBool>,
}

impl TestUiNotifier {
    fn with_channels() -> (Self, TestUiChannels) {
        let (snap_tx, snapshot_rx) = mpsc::channel();
        let (inv_tx, inventory_rx) = mpsc::channel();
        let (notice_tx, notice_rx) = mpsc::channel();
        (
            Self {
                snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
                inventory_tx: Arc::new(Mutex::new(Some(inv_tx))),
                notice_tx: Arc::new(Mutex::new(Some(notice_tx))),
                exit_requested: Arc::new(AtomicBool::new(false)),
            },
            TestUiChannels {
                snapshot_rx,
                inventory_rx,
                notice_rx,
            },
        )
    }
}

impl UiNotifier for TestUiNotifier {
    fn notify_snapshot(&self) {
        if let Some(tx) = self.snapshot_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    fn notify_inventory(&self) {
        if let Some(tx) = self.inventory_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    fn notify_autostart(&self, _status: AutostartStatus) {}

    fn show_tray_notice(&self, title: &str, body: &str) {
        if let Some(tx) = self.notice_tx.lock().unwrap().as_ref() {
            let _ = tx.send((title.to_owned(), body.to_owned()));
        }
    }

    fn reveal_compact_view(&self) {}

    fn request_exit(&self) {
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct UiLoopContext<'a> {
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    notifier: TestUiNotifier,
    on_ready: Option<Box<dyn FnOnce(TestUiNotifier) + 'a>>,
    on_event: Box<dyn FnMut(UiEvent)>,
}

impl UiLoopContext<'_> {
    fn ready(&mut self) {
        let cb = self.on_ready.take().expect("on_ready already called");
        cb(self.notifier.clone());
    }

    fn emit(&mut self, event: UiEvent) {
        (self.on_event)(event);
    }
}

struct ScriptedUiHost<F> {
    notifier: TestUiNotifier,
    driver: F,
}

impl<F> ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    fn new(notifier: TestUiNotifier, driver: F) -> Self {
        Self { notifier, driver }
    }
}

impl<F> UiHost for ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    type Notifier = TestUiNotifier;

    fn run_message_loop(
        self,
        _initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        let mut ctx = UiLoopContext {
            snapshot_slot,
            inventory_slot,
            notifier: self.notifier,
            on_ready: Some(Box::new(on_ready)),
            on_event: Box::new(on_event),
        };
        (self.driver)(&mut ctx)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SamplerEvent {
    ResetBaseline,
    Sample {
        at: Duration,
        differential_ready: bool,
    },
    UpdateSelection(MetricsSelection),
    RefreshDevices {
        at: Duration,
    },
}

struct E2eSampler {
    clock: DeterministicManualClock,
    last_sample_at: Option<Instant>,
    events: Arc<Mutex<Vec<SamplerEvent>>>,
    refresh_tx: mpsc::Sender<Duration>,
    selection_tx: mpsc::Sender<MetricsSelection>,
    seq: u32,
}

impl MetricsSampling for E2eSampler {
    fn sample(&mut self, now: Instant) -> MetricSnapshot {
        self.seq += 1;
        let dt_valid = match self.last_sample_at {
            None => false,
            Some(prev) => now
                .checked_duration_since(prev)
                .is_some_and(|dt| !dt.is_zero()),
        };
        if self.last_sample_at.is_none() || dt_valid {
            self.last_sample_at = Some(now);
        }

        self.events.lock().unwrap().push(SamplerEvent::Sample {
            at: now.duration_since(self.clock.origin()),
            differential_ready: dt_valid,
        });

        let memory = MetricValue::Available(MemoryMetrics {
            used_bytes: 4 * 1024 * 1024 * 1024,
            total_bytes: 16 * 1024 * 1024 * 1024,
            usage_percent: 25.0,
        });

        if dt_valid {
            MetricSnapshot {
                cpu: MetricValue::Available(CpuMetrics {
                    usage_percent: (self.seq as f32) * 5.0,
                    frequency_ghz: MetricValue::Available(3.8),
                }),
                memory,
                gpu: MetricValue::Unsupported,
                disk: MetricValue::Available(DiskMetrics {
                    read_bytes_per_sec: 128,
                    write_bytes_per_sec: 256,
                }),
                network: MetricValue::Available(NetworkMetrics {
                    download_bytes_per_sec: 512,
                    upload_bytes_per_sec: 64,
                }),
                available_gpus: Vec::new(),
                available_nics: Vec::new(),
            }
        } else {
            MetricSnapshot {
                cpu: MetricValue::Unsupported,
                memory,
                gpu: MetricValue::Unsupported,
                disk: MetricValue::Unsupported,
                network: MetricValue::Unsupported,
                available_gpus: Vec::new(),
                available_nics: Vec::new(),
            }
        }
    }

    fn reset_baseline(&mut self) {
        self.last_sample_at = None;
        self.events
            .lock()
            .unwrap()
            .push(SamplerEvent::ResetBaseline);
    }

    fn update_selection(&mut self, selection: MetricsSelection) {
        self.events
            .lock()
            .unwrap()
            .push(SamplerEvent::UpdateSelection(selection.clone()));
        let _ = self.selection_tx.send(selection);
    }

    fn refresh_devices(&mut self) {
        let at = self.clock.now().duration_since(self.clock.origin());
        self.events
            .lock()
            .unwrap()
            .push(SamplerEvent::RefreshDevices { at });
        let _ = self.refresh_tx.send(at);
    }
}

struct E2eSamplerFactory {
    clock: DeterministicManualClock,
    events: Arc<Mutex<Vec<SamplerEvent>>>,
    refresh_tx: Mutex<Option<mpsc::Sender<Duration>>>,
    selection_tx: Mutex<Option<mpsc::Sender<MetricsSelection>>>,
}

impl MetricsSamplerFactory for E2eSamplerFactory {
    type Sampler = E2eSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(E2eSampler {
            clock: self.clock.clone(),
            last_sample_at: None,
            events: Arc::clone(&self.events),
            refresh_tx: self.refresh_tx.lock().unwrap().take().unwrap(),
            selection_tx: self.selection_tx.lock().unwrap().take().unwrap(),
            seq: 0,
        })
    }
}

#[test]
fn device_change_debounce_burst_triggers_single_refresh_and_inventory_scan_preserving_ready() {
    assert_eq!(DEVICE_CHANGE_DEBOUNCE, Duration::from_secs(2));

    let inv_v1 = sample_inventory("CPU Before Hotplug");
    let inv_v2 = sample_inventory("CPU After Hotplug");
    let step1 = ScriptedScanStep::immediate(Ok(inv_v1.clone()));
    let (step2, entered2_rx, release2_tx) = ScriptedScanStep::gated(Ok(inv_v2.clone()));
    let (scanner, scan_calls) = ScriptedInventoryScanner::new(vec![step1, step2]);
    let scan_calls_ui = Arc::clone(&scan_calls);

    let clock = DeterministicManualClock::new();
    let test_clock = clock.clone();
    let sampler_events = Arc::new(Mutex::new(Vec::new()));
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let (sel_tx, sel_rx) = mpsc::channel();
    let factory = E2eSamplerFactory {
        clock: clock.clone(),
        events: Arc::clone(&sampler_events),
        refresh_tx: Mutex::new(Some(refresh_tx)),
        selection_tx: Mutex::new(Some(sel_tx)),
    };

    let (notifier, channels) = TestUiNotifier::with_channels();
    let snap_rx = channels.snapshot_rx;
    let inv_rx = channels.inventory_rx;
    let _notice_rx = channels.notice_rx;
    let inv_v1_ui = inv_v1.clone();
    let inv_v2_ui = inv_v2.clone();
    let initial_cfg = AppConfig {
        refresh_interval: RefreshInterval::FiveSec,
        ..AppConfig::default()
    };
    let cfg_for_ui = initial_cfg.clone();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();

        // 1. Initial sample at t=0s (interval=5s) and eager initial inventory scan -> Ready(v1).
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial sample must notify UI");
        let _ = ctx.snapshot_slot.read_latest();
        test_clock.wait_for_recorded_wait_count(1);

        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial inventory scan must notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui.clone())
        );
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        // 2. Burst of undebounced WM_DEVICECHANGE events spanning > 2s total with < 2s gaps:
        //    t=0.5s -> deadline 2.5s
        //    t=1.8s -> deadline 3.8s (restarts 2s window)
        //    t=3.1s (+ rapid burst) -> deadline 5.1s (restarts 2s window, no max-wait cap!)
        test_clock.advance(Duration::from_millis(500));
        ctx.emit(UiEvent::DeviceTopologyChanged);
        test_clock.wait_for_recorded_wait_count(2);
        assert_eq!(
            test_clock.recorded_waits()[1],
            (Duration::from_millis(500), DEVICE_CHANGE_DEBOUNCE)
        );

        test_clock.advance(Duration::from_millis(1_300));
        ctx.emit(UiEvent::DeviceTopologyChanged);
        test_clock.wait_for_recorded_wait_count(3);
        assert_eq!(
            test_clock.recorded_waits()[2],
            (Duration::from_millis(1_800), DEVICE_CHANGE_DEBOUNCE)
        );

        test_clock.advance(Duration::from_millis(1_300));
        for _ in 0..8 {
            ctx.emit(UiEvent::DeviceTopologyChanged);
        }
        // Synchronize FIFO processing so all 8 rapid events are guaranteed drained at t=3.1s.
        let mut sync_cfg = cfg_for_ui.clone();
        sync_cfg.selection = MetricsSelection {
            gpu_id: Some("gpu-burst-sync".to_owned()),
            nic_id: None,
        };
        ctx.emit(UiEvent::ConfigChanged(sync_cfg));
        sel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker must drain rapid DeviceTopologyChanged burst at t=3.1s");
        // Next earliest deadline is regular sample at t=5.0s (1.9s away), before debounce at 5.1s.
        test_clock.wait_for_recorded_wait_count(4);
        assert_eq!(
            test_clock.recorded_waits()[3],
            (Duration::from_millis(3_100), Duration::from_millis(1_900))
        );

        // 3. Regular sample fires on cadence at t=5.0s without triggering device refresh early.
        test_clock.advance(Duration::from_millis(1_900));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("regular t=5.0s sample must notify UI");
        let _ = ctx.snapshot_slot.read_latest();
        test_clock.wait_for_recorded_wait_count(5);
        assert_eq!(
            test_clock.recorded_waits()[4],
            (Duration::from_secs(5), Duration::from_millis(100))
        );

        // Advance to t=5.099s (1.999s after last burst event): still must NOT have fired.
        test_clock.advance(Duration::from_millis(99));
        assert!(refresh_rx.try_recv().is_err());
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        // 4. Advance final 1ms -> t=5.100s (exact 2s quiet window):
        //    fires ONE refresh_devices() AND ONE full inventory scan().
        test_clock.advance(Duration::from_millis(1));
        let refreshed_at = refresh_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("refresh_devices must fire at exact 2s quiet window");
        assert_eq!(refreshed_at, Duration::from_millis(5_100));

        // Inventory scan #2 starts; slot MUST keep Ready(inv_v1) without flashing Loading!
        entered2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("debounced inventory full scan must start");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui),
            "debounced rescan must keep Ready(old) without flashing Loading"
        );
        assert!(
            inv_rx.try_recv().is_err(),
            "must not emit Loading notification while debounced scan is in flight"
        );

        release2_tx.send(()).unwrap();
        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("completed debounced scan must notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v2_ui)
        );
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 2);
        assert!(refresh_rx.try_recv().is_err());

        ctx.emit(UiEvent::ExitRequested);
        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::new(initial_cfg),
            sampler_factory: factory,
            inventory_scanner: scanner,
            ui_host: host,
            clock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    );

    assert_eq!(code, 0);
    assert_eq!(scan_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *sampler_events.lock().unwrap(),
        vec![
            SamplerEvent::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerEvent::UpdateSelection(MetricsSelection {
                gpu_id: Some("gpu-burst-sync".to_owned()),
                nic_id: None,
            }),
            SamplerEvent::Sample {
                at: Duration::from_secs(5),
                differential_ready: true,
            },
            SamplerEvent::RefreshDevices {
                at: Duration::from_millis(5_100),
            },
        ]
    );
}

#[test]
fn device_change_during_power_pause_defers_until_after_resume_warmup_e2e() {
    let inv_v1 = sample_inventory("CPU Pre-Sleep");
    let inv_v2 = sample_inventory("CPU Post-Sleep Dock");
    let step1 = ScriptedScanStep::immediate(Ok(inv_v1.clone()));
    let (step2, entered2_rx, release2_tx) = ScriptedScanStep::gated(Ok(inv_v2.clone()));
    let (scanner, scan_calls) = ScriptedInventoryScanner::new(vec![step1, step2]);
    let scan_calls_ui = Arc::clone(&scan_calls);

    let clock = DeterministicManualClock::new();
    let test_clock = clock.clone();
    let sampler_events = Arc::new(Mutex::new(Vec::new()));
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let (sel_tx, sel_rx) = mpsc::channel();
    let factory = E2eSamplerFactory {
        clock: clock.clone(),
        events: Arc::clone(&sampler_events),
        refresh_tx: Mutex::new(Some(refresh_tx)),
        selection_tx: Mutex::new(Some(sel_tx)),
    };

    let (notifier, channels) = TestUiNotifier::with_channels();
    let snap_rx = channels.snapshot_rx;
    let inv_rx = channels.inventory_rx;
    let _notice_rx = channels.notice_rx;
    let inv_v1_ui = inv_v1.clone();
    let inv_v2_ui = inv_v2.clone();
    let initial_cfg = AppConfig {
        refresh_interval: RefreshInterval::FiveSec,
        ..AppConfig::default()
    };
    let cfg_for_ui = initial_cfg.clone();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();

        // 1. Initial sample and eager initial inventory scan -> Ready(v1).
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial sample must notify UI");
        let _ = ctx.snapshot_slot.read_latest();
        test_clock.wait_for_recorded_wait_count(1);

        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial inventory scan must notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui.clone())
        );

        // 2. Enter power pause at t=1.0s and emit DeviceTopologyChanged events during a 10-minute pause.
        test_clock.advance(Duration::from_secs(1));
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });
        ctx.emit(UiEvent::DeviceTopologyChanged);

        test_clock.advance(Duration::from_secs(600));
        ctx.emit(UiEvent::DeviceTopologyChanged);

        // Synchronize FIFO processing on the metrics worker via a selection change while paused.
        let mut sync_cfg = cfg_for_ui.clone();
        sync_cfg.selection = MetricsSelection {
            gpu_id: Some("gpu-dock".to_owned()),
            nic_id: None,
        };
        ctx.emit(UiEvent::ConfigChanged(sync_cfg));
        sel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("paused worker must process queued commands in FIFO order");

        // Zero timer wakeups, zero refresh_devices, and zero extra inventory scans during pause.
        assert_eq!(
            test_clock.recorded_waits().len(),
            1,
            "DeviceTopologyChanged during pause must schedule zero timed waits"
        );
        assert!(refresh_rx.try_recv().is_err());
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        // 3. Resume at t=601.0s -> immediate baseline sample + 250ms Resume Warmup.
        ctx.emit(UiEvent::PowerPauseChanged { paused: false });
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("resume must immediately publish baseline snapshot");
        let baseline = ctx.snapshot_slot.read_latest().unwrap();
        assert_eq!(baseline.cpu, MetricValue::Unsupported);

        test_clock.wait_for_recorded_wait_count(2);
        assert_eq!(
            test_clock.recorded_waits()[1],
            (Duration::from_secs(601), RESUME_WARMUP_DELAY)
        );

        // Advance 200ms into Resume Warmup (still < 250ms):
        // pause-time device change must remain deferred until Resume Warmup finishes!
        test_clock.advance(Duration::from_millis(200));
        assert!(refresh_rx.try_recv().is_err());
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        // 4. Advance final 50ms (t=601.25s) -> Resume Warmup completes:
        //    real sample published FIRST, then deferred refresh_devices() + inventory scan().
        test_clock.advance(Duration::from_millis(50));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("+250ms real warmup snapshot must notify UI");
        let warmed = ctx.snapshot_slot.read_latest().unwrap();
        assert!(matches!(warmed.cpu, MetricValue::Available(_)));

        let refreshed_at = refresh_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("deferred refresh_devices must fire after Resume Warmup completes");
        assert_eq!(refreshed_at, Duration::from_millis(601_250));

        // Inventory scan #2 starts without flashing Loading, then transitions Ready(v1) -> Ready(v2).
        entered2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("deferred inventory scan must start after Resume Warmup");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui)
        );
        release2_tx.send(()).unwrap();
        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("deferred inventory scan completion must notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v2_ui)
        );
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 2);

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::new(initial_cfg),
            sampler_factory: factory,
            inventory_scanner: scanner,
            ui_host: host,
            clock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    );

    assert_eq!(code, 0);
    assert_eq!(scan_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *sampler_events.lock().unwrap(),
        vec![
            SamplerEvent::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerEvent::UpdateSelection(MetricsSelection {
                gpu_id: Some("gpu-dock".to_owned()),
                nic_id: None,
            }),
            SamplerEvent::ResetBaseline,
            SamplerEvent::Sample {
                at: Duration::from_secs(601),
                differential_ready: false,
            },
            SamplerEvent::Sample {
                at: Duration::from_millis(601_250),
                differential_ready: true,
            },
            SamplerEvent::RefreshDevices {
                at: Duration::from_millis(601_250),
            },
        ]
    );
}

#[test]
fn device_change_mid_resume_warmup_preserves_trailing_2s_window_e2e() {
    let inv_v1 = sample_inventory("CPU Pre-Wake");
    let inv_v2 = sample_inventory("CPU Post-Wake Hotplug");
    let step1 = ScriptedScanStep::immediate(Ok(inv_v1.clone()));
    let (step2, entered2_rx, release2_tx) = ScriptedScanStep::gated(Ok(inv_v2.clone()));
    let (scanner, scan_calls) = ScriptedInventoryScanner::new(vec![step1, step2]);
    let scan_calls_ui = Arc::clone(&scan_calls);

    let clock = DeterministicManualClock::new();
    let test_clock = clock.clone();
    let sampler_events = Arc::new(Mutex::new(Vec::new()));
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let (sel_tx, sel_rx) = mpsc::channel();
    let factory = E2eSamplerFactory {
        clock: clock.clone(),
        events: Arc::clone(&sampler_events),
        refresh_tx: Mutex::new(Some(refresh_tx)),
        selection_tx: Mutex::new(Some(sel_tx)),
    };

    let (notifier, channels) = TestUiNotifier::with_channels();
    let snap_rx = channels.snapshot_rx;
    let inv_rx = channels.inventory_rx;
    let _notice_rx = channels.notice_rx;
    let inv_v1_ui = inv_v1.clone();
    let inv_v2_ui = inv_v2.clone();
    let initial_cfg = AppConfig {
        refresh_interval: RefreshInterval::FiveSec,
        ..AppConfig::default()
    };
    let cfg_for_ui = initial_cfg.clone();

    let host = ScriptedUiHost::new(notifier, move |ctx| {
        ctx.ready();

        // 1. Initial sample and initial inventory scan -> Ready(v1).
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial sample must notify UI");
        let _ = ctx.snapshot_slot.read_latest();
        test_clock.wait_for_recorded_wait_count(1);

        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial inventory scan must notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui.clone())
        );

        // 2. Pause at t=1.0s, resume at t=10.0s -> enters 250ms Resume Warmup (deadline=10.25s).
        test_clock.advance(Duration::from_secs(1));
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });
        let mut sync_cfg = cfg_for_ui.clone();
        sync_cfg.selection = MetricsSelection {
            gpu_id: Some("gpu-paused-sync".to_owned()),
            nic_id: None,
        };
        ctx.emit(UiEvent::ConfigChanged(sync_cfg));
        sel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("paused worker must drain selection sync");

        test_clock.advance(Duration::from_secs(9)); // t=10.0s
        ctx.emit(UiEvent::PowerPauseChanged { paused: false });
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("resume must immediately publish baseline snapshot");
        let _ = ctx.snapshot_slot.read_latest();
        test_clock.wait_for_recorded_wait_count(2);
        assert_eq!(
            test_clock.recorded_waits()[1],
            (Duration::from_secs(10), RESUME_WARMUP_DELAY)
        );

        // 3. Fresh DeviceTopologyChanged arrives mid-WarmingUp at t=10.1s (resume + 100ms).
        test_clock.advance(Duration::from_millis(100));
        ctx.emit(UiEvent::DeviceTopologyChanged);
        let mut warmup_sync_cfg = cfg_for_ui.clone();
        warmup_sync_cfg.selection = MetricsSelection {
            gpu_id: Some("gpu-warmup-sync".to_owned()),
            nic_id: None,
        };
        ctx.emit(UiEvent::ConfigChanged(warmup_sync_cfg));
        sel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker must process mid-warmup DeviceTopologyChanged at t=10.1s");

        // 4. Advance final 150ms (t=10.25s) -> Resume Warmup completes and publishes real sample,
        //    but does NOT fire refresh_devices or inventory scan yet (debounce=12.1s)!
        test_clock.advance(Duration::from_millis(150));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("+250ms real warmup snapshot must notify UI");
        let warmed = ctx.snapshot_slot.read_latest().unwrap();
        assert!(matches!(warmed.cpu, MetricValue::Available(_)));

        test_clock.wait_for_recorded_wait_count(3);
        assert_eq!(
            test_clock.recorded_waits()[2],
            (Duration::from_millis(10_250), Duration::from_millis(1_850))
        );
        assert!(refresh_rx.try_recv().is_err());
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        // 5. Burst continues after Resume Warmup at t=10.6s -> restarts trailing 2s window to 12.6s.
        test_clock.advance(Duration::from_millis(350)); // t=10.6s
        ctx.emit(UiEvent::DeviceTopologyChanged);
        test_clock.wait_for_recorded_wait_count(4);
        assert_eq!(
            test_clock.recorded_waits()[3],
            (Duration::from_millis(10_600), DEVICE_CHANGE_DEBOUNCE)
        );

        // At t=12.599s: still must NOT have fired.
        test_clock.advance(Duration::from_millis(1_999));
        assert!(refresh_rx.try_recv().is_err());
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        // 6. At exact t=12.600s: collapses entire post-resume burst into ONE refresh + ONE scan.
        test_clock.advance(Duration::from_millis(1));
        let refreshed_at = refresh_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("collapsed post-resume burst must fire at exact 2s quiet window");
        assert_eq!(refreshed_at, Duration::from_millis(12_600));

        entered2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("collapsed post-resume burst must trigger inventory scan");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui)
        );
        release2_tx.send(()).unwrap();
        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("inventory scan completion must notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v2_ui)
        );
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 2);
        assert!(refresh_rx.try_recv().is_err());

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::new(initial_cfg),
            sampler_factory: factory,
            inventory_scanner: scanner,
            ui_host: host,
            clock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    );

    assert_eq!(code, 0);
    assert_eq!(scan_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *sampler_events.lock().unwrap(),
        vec![
            SamplerEvent::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerEvent::UpdateSelection(MetricsSelection {
                gpu_id: Some("gpu-paused-sync".to_owned()),
                nic_id: None,
            }),
            SamplerEvent::ResetBaseline,
            SamplerEvent::Sample {
                at: Duration::from_secs(10),
                differential_ready: false,
            },
            SamplerEvent::UpdateSelection(MetricsSelection {
                gpu_id: Some("gpu-warmup-sync".to_owned()),
                nic_id: None,
            }),
            SamplerEvent::Sample {
                at: Duration::from_millis(10_250),
                differential_ready: true,
            },
            SamplerEvent::RefreshDevices {
                at: Duration::from_millis(12_600),
            },
        ]
    );
}

struct FailingSamplerFactory;

impl MetricsSamplerFactory for FailingSamplerFactory {
    type Sampler = E2eSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Err(MetricsInitError::ChannelSetupFailed(
            "simulated startup failure".to_owned(),
        ))
    }
}

#[test]
fn device_change_when_metrics_sampler_init_fails_still_debounces_inventory_e2e() {
    let inv_v1 = sample_inventory("CPU Only");
    let inv_v2 = sample_inventory("CPU + Hotplugged Drive");
    let inv_v3 = sample_inventory("CPU + Post-Sleep Dock");
    let step1 = ScriptedScanStep::immediate(Ok(inv_v1.clone()));
    let (step2, entered2_rx, release2_tx) = ScriptedScanStep::gated(Ok(inv_v2.clone()));
    let step3 = ScriptedScanStep::immediate(Ok(inv_v3.clone()));
    let (scanner, scan_calls) = ScriptedInventoryScanner::new(vec![step1, step2, step3]);
    let scan_calls_ui = Arc::clone(&scan_calls);

    let clock = DeterministicManualClock::new();
    let test_clock = clock.clone();
    let (notifier, channels) = TestUiNotifier::with_channels();
    let inv_rx = channels.inventory_rx;
    let notice_rx = channels.notice_rx;
    let inv_v1_ui = inv_v1.clone();
    let inv_v2_ui = inv_v2.clone();
    let inv_v3_ui = inv_v3.clone();

    let host = ScriptedUiHost::new(notifier, move |ctx| {
        ctx.ready();

        let (title, _body) = notice_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("sampler init failure must emit tray notice");
        assert!(!title.is_empty());

        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial inventory scan must still succeed");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui.clone())
        );
        assert_eq!(ctx.snapshot_slot.read_latest(), None);
        assert!(test_clock.recorded_waits().is_empty());

        // 1. Burst of DeviceTopologyChanged after metrics init failure still triggers ONE
        //    debounced inventory scan after exact 2s while snapshot_slot stays None.
        test_clock.advance(Duration::from_millis(500));
        test_clock.with_frozen_clock(|| {
            for _ in 0..40 {
                ctx.emit(UiEvent::DeviceTopologyChanged);
            }
        });
        test_clock.wait_for_recorded_wait_count(1);
        assert_eq!(
            test_clock.recorded_waits()[0],
            (Duration::from_millis(500), DEVICE_CHANGE_DEBOUNCE)
        );

        test_clock.advance(Duration::from_millis(1_999));
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 1);

        test_clock.advance(Duration::from_millis(1));
        entered2_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("degraded metrics worker must still trigger debounced inventory scan at 2s");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v1_ui),
            "debounced rescan must keep Ready(old) without flashing Loading"
        );
        release2_tx.send(()).unwrap();
        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("debounced inventory scan must complete and notify UI");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v2_ui)
        );
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 2);
        assert_eq!(ctx.snapshot_slot.read_latest(), None);

        // 2. Power pause defers DeviceTopologyChanged with zero timers and triggers immediately on resume.
        test_clock.advance(Duration::from_secs(1));
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });
        ctx.emit(UiEvent::DeviceTopologyChanged);
        test_clock.advance(Duration::from_secs(60));
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 2);
        assert_eq!(test_clock.recorded_waits().len(), 1);

        ctx.emit(UiEvent::PowerPauseChanged { paused: false });
        inv_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("degraded worker must immediately trigger deferred inventory scan on resume");
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(inv_v3_ui)
        );
        assert_eq!(scan_calls_ui.load(Ordering::SeqCst), 3);
        assert_eq!(ctx.snapshot_slot.read_latest(), None);
        assert_eq!(
            test_clock.recorded_waits().len(),
            1,
            "degraded resume must not arm a 250ms sampler warmup timer"
        );

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::new(AppConfig::default()),
            sampler_factory: FailingSamplerFactory,
            inventory_scanner: scanner,
            ui_host: host,
            clock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    );

    assert_eq!(code, 0);
    assert_eq!(scan_calls.load(Ordering::SeqCst), 3);
}
