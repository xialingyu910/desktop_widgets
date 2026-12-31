use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use app::metrics_worker::RESUME_WARMUP_DELAY;
use app::ports::{
    ClipboardError, ClipboardPort, Clock, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, RealMetricsSamplerFactory, SettingsPort, ShellPort, SystemClock, UiHost,
    UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, CpuMetrics, DiskMetrics, HardwareInventory,
    InventoryState, LogLevel, MemoryMetrics, MetricSnapshot, MetricValue, MetricsSelection,
    NetworkMetrics, RefreshInterval, StorageMode, UiEvent,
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

struct StubInventoryScanner;

impl InventoryScanning for StubInventoryScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        Ok(HardwareInventory::default())
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        current.clone()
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

struct ManualClockInner {
    origin: Instant,
    elapsed: Duration,
    waiters: Vec<Arc<Condvar>>,
    recorded_waits: Vec<(Duration, Duration)>,
    last_target: Option<Instant>,
}

/// Deterministic manual clock that drives `run_app`'s metrics worker waits
/// without any real wall-clock sleeping.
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
        // Wakes immediately when `advance()` notifies `cvar` or a command arrives;
        // the short timeout guards against a notify racing between `state` unlock
        // and entering `wait_timeout`, while `recv_timeout` never fires until
        // `clock.now() >= deadline`.
        let (next_guard, _) = cvar
            .wait_timeout(guard, Duration::from_millis(5))
            .unwrap_or_else(|err| err.into_inner());
        next_guard
    }
}

#[derive(Clone, Default)]
struct TestUiNotifier {
    snapshot_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    exit_requested: Arc<AtomicBool>,
}

impl TestUiNotifier {
    fn with_snapshot_channel() -> (Self, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                snapshot_tx: Arc::new(Mutex::new(Some(tx))),
                exit_requested: Arc::new(AtomicBool::new(false)),
            },
            rx,
        )
    }
}

impl UiNotifier for TestUiNotifier {
    fn notify_snapshot(&self) {
        if let Some(tx) = self.snapshot_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    fn notify_inventory(&self) {}
    fn notify_autostart(&self, _status: AutostartStatus) {}
    fn show_tray_notice(&self, _title: &str, _body: &str) {}
    fn reveal_compact_view(&self) {}

    fn request_exit(&self) {
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct UiLoopContext<'a> {
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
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
        _inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        let mut ctx = UiLoopContext {
            snapshot_slot,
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
        selection: MetricsSelection,
    },
    UpdateSelection(MetricsSelection),
}

struct E2eDifferentialSampler {
    origin: Instant,
    active_selection: MetricsSelection,
    last_sample_at: Option<Instant>,
    events: Arc<Mutex<Vec<SamplerEvent>>>,
    selection_tx: mpsc::Sender<MetricsSelection>,
    seq: u32,
}

impl MetricsSampling for E2eDifferentialSampler {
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
            at: now.duration_since(self.origin),
            differential_ready: dt_valid,
            selection: self.active_selection.clone(),
        });

        let memory = MetricValue::Available(MemoryMetrics {
            used_bytes: 4 * 1024 * 1024 * 1024,
            total_bytes: 16 * 1024 * 1024 * 1024,
            usage_percent: 25.0,
        });

        if dt_valid {
            MetricSnapshot {
                cpu: MetricValue::Available(CpuMetrics {
                    usage_percent: (self.seq as f32) * 7.5,
                    frequency_ghz: MetricValue::Available(4.0),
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
        self.active_selection = selection.clone();
        self.events
            .lock()
            .unwrap()
            .push(SamplerEvent::UpdateSelection(selection.clone()));
        let _ = self.selection_tx.send(selection);
    }

    fn refresh_devices(&mut self) {}
}

struct E2eSamplerFactory {
    origin: Instant,
    events: Arc<Mutex<Vec<SamplerEvent>>>,
    selection_tx: Mutex<Option<mpsc::Sender<MetricsSelection>>>,
}

impl MetricsSamplerFactory for E2eSamplerFactory {
    type Sampler = E2eDifferentialSampler;

    fn create(&self, selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(E2eDifferentialSampler {
            origin: self.origin,
            active_selection: selection,
            last_sample_at: None,
            events: Arc::clone(&self.events),
            selection_tx: self.selection_tx.lock().unwrap().take().unwrap(),
            seq: 0,
        })
    }
}

#[test]
fn power_pause_and_resume_warmup_e2e_with_manual_clock() {
    let initial_cfg = AppConfig {
        refresh_interval: RefreshInterval::TwoSec,
        selection: MetricsSelection::default(),
        ..AppConfig::default()
    };

    let clock = DeterministicManualClock::new();
    let test_clock = clock.clone();
    let sampler_events = Arc::new(Mutex::new(Vec::new()));
    let (sel_tx, sel_rx) = mpsc::channel();
    let factory = E2eSamplerFactory {
        origin: clock.origin(),
        events: Arc::clone(&sampler_events),
        selection_tx: Mutex::new(Some(sel_tx)),
    };
    let (notifier, snap_rx) = TestUiNotifier::with_snapshot_channel();
    let events_for_ui = Arc::clone(&sampler_events);

    let updated_selection = MetricsSelection {
        gpu_id: Some("gpu-0".to_owned()),
        nic_id: Some("nic-0".to_owned()),
    };
    let updated_selection_for_assert = updated_selection.clone();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();

        // 1. Initial sample at t=0s (baseline: differential metrics Unsupported).
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial sample must notify UI");
        let snap0 = ctx.snapshot_slot.read_latest().unwrap();
        assert_eq!(snap0.cpu, MetricValue::Unsupported);
        assert!(matches!(snap0.memory, MetricValue::Available(_)));
        test_clock.wait_for_recorded_wait_count(1);

        // 2. Advance 2s -> regular sample at t=2s (differential metrics Available).
        test_clock.advance(Duration::from_secs(2));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("t=2s sample must notify UI");
        let snap1 = ctx.snapshot_slot.read_latest().unwrap();
        assert!(matches!(snap1.cpu, MetricValue::Available(_)));
        test_clock.wait_for_recorded_wait_count(2);

        // 3. Advance 500ms (t=2.5s) and enter power pause.
        test_clock.advance(Duration::from_millis(500));
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });

        // Also update config (selection + interval=1s) while paused:
        // waiting on `sel_rx` confirms FIFO processing of Pause + UpdateSelection.
        let mut paused_cfg = initial_cfg.clone();
        paused_cfg.refresh_interval = RefreshInterval::OneSec;
        paused_cfg.selection = updated_selection.clone();
        ctx.emit(UiEvent::ConfigChanged(paused_cfg));
        assert_eq!(
            sel_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            updated_selection
        );

        // 4. Advance virtual clock by 10 minutes during pause + send duplicate pause.
        test_clock.advance(Duration::from_secs(600));
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });

        // Zero timer wakeups and zero samples during the 10-minute pause.
        assert_eq!(
            test_clock.recorded_waits().len(),
            2,
            "no timed waits may be scheduled while paused"
        );
        assert!(
            snap_rx.try_recv().is_err(),
            "no snapshots may be published while paused"
        );
        assert_eq!(
            events_for_ui
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, SamplerEvent::Sample { .. }))
                .count(),
            2
        );

        // 5. Resume at t=602.5s -> immediate reset_baseline() + baseline sample (differential `—`).
        ctx.emit(UiEvent::PowerPauseChanged { paused: false });
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("resume must immediately publish baseline snapshot");
        let baseline_snap = ctx.snapshot_slot.read_latest().unwrap();
        assert_eq!(baseline_snap.cpu, MetricValue::Unsupported);
        assert_eq!(baseline_snap.disk, MetricValue::Unsupported);
        assert_eq!(baseline_snap.network, MetricValue::Unsupported);
        assert!(matches!(baseline_snap.memory, MetricValue::Available(_)));

        // Worker must now be sleeping on the exact 250ms warmup wait.
        test_clock.wait_for_recorded_wait_count(3);
        assert_eq!(
            test_clock.recorded_waits()[2],
            (Duration::from_millis(602_500), RESUME_WARMUP_DELAY)
        );

        // Advance 200ms (still < 250ms) -> no warmup completion yet.
        test_clock.advance(Duration::from_millis(200));
        assert!(snap_rx.try_recv().is_err());

        // 6. Advance final 50ms -> t=602.75s real warmup sample published!
        test_clock.advance(Duration::from_millis(50));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("+250ms warmup sample must notify UI");
        let real_snap = ctx.snapshot_slot.read_latest().unwrap();
        assert!(matches!(real_snap.cpu, MetricValue::Available(_)));
        assert!(matches!(real_snap.disk, MetricValue::Available(_)));
        assert!(matches!(real_snap.network, MetricValue::Available(_)));

        // Next wait must restart regular cadence (1s from updated config) at t=602.75s.
        test_clock.wait_for_recorded_wait_count(4);
        assert_eq!(
            test_clock.recorded_waits()[3],
            (Duration::from_millis(602_750), Duration::from_secs(1))
        );

        // 7. Advance 1s -> t=603.75s regular cadence sample.
        test_clock.advance(Duration::from_secs(1));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("post-warmup regular cadence sample must notify UI");
        let cadence_snap = ctx.snapshot_slot.read_latest().unwrap();
        assert!(matches!(cadence_snap.cpu, MetricValue::Available(_)));

        ctx.emit(UiEvent::ExitRequested);
        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::new(AppConfig {
                refresh_interval: RefreshInterval::TwoSec,
                selection: MetricsSelection::default(),
                ..AppConfig::default()
            }),
            sampler_factory: factory,
            inventory_scanner: StubInventoryScanner,
            ui_host: host,
            clock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    );

    assert_eq!(code, 0);
    assert_eq!(
        *sampler_events.lock().unwrap(),
        vec![
            SamplerEvent::Sample {
                at: Duration::ZERO,
                differential_ready: false,
                selection: MetricsSelection::default(),
            },
            SamplerEvent::Sample {
                at: Duration::from_secs(2),
                differential_ready: true,
                selection: MetricsSelection::default(),
            },
            SamplerEvent::UpdateSelection(updated_selection_for_assert.clone()),
            SamplerEvent::ResetBaseline,
            SamplerEvent::Sample {
                at: Duration::from_millis(602_500),
                differential_ready: false,
                selection: updated_selection_for_assert.clone(),
            },
            SamplerEvent::Sample {
                at: Duration::from_millis(602_750),
                differential_ready: true,
                selection: updated_selection_for_assert.clone(),
            },
            SamplerEvent::Sample {
                at: Duration::from_millis(603_750),
                differential_ready: true,
                selection: updated_selection_for_assert,
            },
        ]
    );
}

#[test]
fn power_pause_resume_warmup_e2e_with_real_metrics_sampler() {
    let (notifier, snap_rx) = TestUiNotifier::with_snapshot_channel();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();

        // Wait for initial sample from real MetricsSampler.
        snap_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("real MetricsSampler initial sample must arrive");
        let _ = ctx.snapshot_slot.read_latest();

        // Pause, then resume to trigger Resume Warmup on real MetricsSampler.
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });
        ctx.emit(UiEvent::PowerPauseChanged { paused: false });

        // First post-resume snapshot: immediate baseline after reset_baseline().
        // Differential CPU metric must be Unsupported (`—`), memory Available.
        snap_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("baseline snapshot must arrive immediately on resume");
        let baseline = ctx.snapshot_slot.read_latest().unwrap();
        assert_eq!(
            baseline.cpu,
            MetricValue::Unsupported,
            "real MetricsSampler must report differential CPU as Unsupported immediately after reset_baseline()"
        );
        assert!(matches!(baseline.memory, MetricValue::Available(_)));

        // Second post-resume snapshot: +250 ms real sample.
        let warmup_started = Instant::now();
        snap_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("+250ms warmup snapshot must arrive from real MetricsSampler");
        let elapsed = warmup_started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(180),
            "warmup real sample arrived too early ({elapsed:?}); expected ~250ms"
        );
        let warmed = ctx.snapshot_slot.read_latest().unwrap();
        assert!(
            matches!(warmed.cpu, MetricValue::Available(_)),
            "real MetricsSampler must report Available CPU after 250ms warmup, got {:?}",
            warmed.cpu
        );

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::new(AppConfig {
                refresh_interval: RefreshInterval::FiveSec,
                ..AppConfig::default()
            }),
            sampler_factory: RealMetricsSamplerFactory,
            inventory_scanner: StubInventoryScanner,
            ui_host: host,
            clock: SystemClock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    );
    assert_eq!(code, 0);
}
