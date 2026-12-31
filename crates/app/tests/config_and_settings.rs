use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use app::ports::{
    ClipboardError, ClipboardPort, Clock, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, ConfigWarning, CpuMetrics, HardwareInventory,
    InventoryState, LogLevel, MetricSnapshot, MetricValue, MetricsSelection, OpacityPreset,
    RefreshInterval, StorageMode, ThemeMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;

struct NoopLogGuard;

struct FakeAppConfigPort {
    load_outcome: Mutex<Option<Result<ConfigLoadOutcome, ConfigError>>>,
    reconcile_result: Mutex<Option<Result<AutostartStatus, ConfigError>>>,
    save_results: Mutex<VecDeque<Result<(), ConfigError>>>,
    saved_configs: Arc<Mutex<Vec<AppConfig>>>,
    save_delay: Duration,
    save_done_tx: Mutex<Option<mpsc::Sender<()>>>,
    sync_results: Mutex<VecDeque<Result<AutostartStatus, ConfigError>>>,
    sync_thread_ids: Arc<Mutex<Vec<ThreadId>>>,
    query_results: Mutex<VecDeque<Result<AutostartStatus, ConfigError>>>,
}

impl FakeAppConfigPort {
    fn with_outcome(outcome: ConfigLoadOutcome, autostart: AutostartStatus) -> Self {
        Self {
            load_outcome: Mutex::new(Some(Ok(outcome))),
            reconcile_result: Mutex::new(Some(Ok(autostart))),
            save_results: Mutex::new(VecDeque::new()),
            saved_configs: Arc::new(Mutex::new(Vec::new())),
            save_delay: Duration::ZERO,
            save_done_tx: Mutex::new(None),
            sync_results: Mutex::new(VecDeque::new()),
            sync_thread_ids: Arc::new(Mutex::new(Vec::new())),
            query_results: Mutex::new(VecDeque::new()),
        }
    }
}

impl SettingsPort for FakeAppConfigPort {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        if !self.save_delay.is_zero() {
            std::thread::sleep(self.save_delay);
        }
        self.saved_configs.lock().unwrap().push(config.clone());
        let res = self
            .save_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(()));
        if let Some(tx) = self.save_done_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
        res
    }

    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError> {
        self.sync_thread_ids
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        self.sync_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(if enabled {
                AutostartStatus::Enabled
            } else {
                AutostartStatus::Disabled
            }))
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        self.query_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(AutostartStatus::Disabled))
    }
}

impl ConfigPort for FakeAppConfigPort {
    type LogGuard = NoopLogGuard;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        self.load_outcome.lock().unwrap().take().unwrap()
    }

    fn init_logging(
        &self,
        _cli_override: Option<LogLevel>,
        _config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        Ok(NoopLogGuard)
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        self.reconcile_result.lock().unwrap().take().unwrap()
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

fn run_test_app<H: UiHost, C: Clock>(
    port: FakeAppConfigPort,
    factory: SpySamplerFactory,
    host: H,
    clock: C,
) -> i32 {
    run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: port,
            sampler_factory: factory,
            inventory_scanner: StubInventoryScanner,
            ui_host: host,
            clock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    )
}

type SavedConfigLog = Arc<Mutex<Vec<AppConfig>>>;

#[derive(Clone, Default)]
struct TestUiNotifier {
    snapshot_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    autostart_tx: Arc<Mutex<Option<mpsc::Sender<AutostartStatus>>>>,
    autostart_updates: Arc<Mutex<Vec<AutostartStatus>>>,
    notices: Arc<Mutex<Vec<(String, String)>>>,
    exit_requested: Arc<AtomicBool>,
    saved_configs_on_exit: Arc<Mutex<Option<SavedConfigLog>>>,
    saved_count_at_exit_request: Arc<Mutex<Option<usize>>>,
}

impl TestUiNotifier {
    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }

    fn autostart_updates(&self) -> Vec<AutostartStatus> {
        self.autostart_updates.lock().unwrap().clone()
    }
}

impl UiNotifier for TestUiNotifier {
    fn notify_snapshot(&self) {
        if let Some(tx) = self.snapshot_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    fn notify_inventory(&self) {}

    fn notify_autostart(&self, status: AutostartStatus) {
        self.autostart_updates.lock().unwrap().push(status);
        if let Some(tx) = self.autostart_tx.lock().unwrap().as_ref() {
            let _ = tx.send(status);
        }
    }

    fn show_tray_notice(&self, title: &str, body: &str) {
        self.notices
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
    }

    fn reveal_compact_view(&self) {}

    fn request_exit(&self) {
        if let Some(saved) = self.saved_configs_on_exit.lock().unwrap().as_ref() {
            let count = saved.lock().unwrap().len();
            *self.saved_count_at_exit_request.lock().unwrap() = Some(count);
        }
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct SpySampler {
    selections: Arc<Mutex<Vec<MetricsSelection>>>,
    selection_tx: Option<mpsc::Sender<MetricsSelection>>,
}

impl MetricsSampling for SpySampler {
    fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: 12.5,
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

    fn reset_baseline(&mut self) {}

    fn update_selection(&mut self, selection: MetricsSelection) {
        self.selections.lock().unwrap().push(selection.clone());
        if let Some(tx) = self.selection_tx.as_ref() {
            let _ = tx.send(selection);
        }
    }

    fn refresh_devices(&mut self) {}
}

struct SpySamplerFactory {
    selections: Arc<Mutex<Vec<MetricsSelection>>>,
    selection_tx: Mutex<Option<mpsc::Sender<MetricsSelection>>>,
}

impl SpySamplerFactory {
    fn new(selection_tx: Option<mpsc::Sender<MetricsSelection>>) -> Self {
        Self {
            selections: Arc::new(Mutex::new(Vec::new())),
            selection_tx: Mutex::new(selection_tx),
        }
    }
}

impl MetricsSamplerFactory for SpySamplerFactory {
    type Sampler = SpySampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(SpySampler {
            selections: Arc::clone(&self.selections),
            selection_tx: self.selection_tx.lock().unwrap().take(),
        })
    }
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

#[test]
fn startup_config_warnings_each_emit_one_tray_notice_after_on_ready() {
    let cases = [
        (
            ConfigWarning::CorruptBackedUp {
                backup_path: r"C:\portable\config.toml.bak".to_owned(),
            },
            StorageMode::Portable,
            r"config.toml.bak",
        ),
        (
            ConfigWarning::CorruptBackedUp {
                backup_path: String::new(),
            },
            StorageMode::PortableReadOnly,
            "损坏",
        ),
        (
            ConfigWarning::SchemaTooNew { found_version: 7 },
            StorageMode::Standard,
            "7",
        ),
        (
            ConfigWarning::PortableReadOnly,
            StorageMode::PortableReadOnly,
            "只读",
        ),
    ];

    for (warning, storage_mode, expected_substring) in cases {
        let port = FakeAppConfigPort::with_outcome(
            ConfigLoadOutcome {
                config: AppConfig::default(),
                storage_mode,
                warning: Some(warning.clone()),
            },
            AutostartStatus::Disabled,
        );
        let notifier = TestUiNotifier::default();
        let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
            assert!(
                ctx.notifier.notices().is_empty(),
                "warning notice must not fire before on_ready"
            );
            ctx.ready();
            let notices = ctx.notifier.notices();
            assert_eq!(
                notices.len(),
                1,
                "expected exactly one tray notice for {warning:?}, got {notices:?}"
            );
            assert!(
                notices[0].1.contains(expected_substring)
                    || notices[0].0.contains(expected_substring),
                "notice {:?} did not mention expected context '{expected_substring}'",
                notices[0]
            );
            ctx.emit(UiEvent::ExitRequested);
            Ok(())
        });

        let code = run_test_app(port, SpySamplerFactory::new(None), host, SystemClock);
        assert_eq!(code, 0);
    }
}

#[derive(Clone)]
struct AdjustableClock {
    origin: Instant,
    offset: Arc<Mutex<Duration>>,
}

impl AdjustableClock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            offset: Arc::new(Mutex::new(Duration::ZERO)),
        }
    }

    fn advance(&self, delta: Duration) {
        *self.offset.lock().unwrap() += delta;
    }
}

impl Clock for AdjustableClock {
    fn now(&self) -> Instant {
        self.origin + *self.offset.lock().unwrap()
    }
}

#[test]
fn config_changed_diffs_authoritative_config_dispatches_metrics_and_flushes_before_exit() {
    let initial = AppConfig {
        refresh_interval: RefreshInterval::FiveSec,
        selection: MetricsSelection::default(),
        ..AppConfig::default()
    };
    let mut port = FakeAppConfigPort::with_outcome(
        ConfigLoadOutcome {
            config: initial.clone(),
            storage_mode: StorageMode::Standard,
            warning: None,
        },
        AutostartStatus::Disabled,
    );
    port.save_delay = Duration::from_millis(20);
    let saved_configs = Arc::clone(&port.saved_configs);

    let (sel_tx, sel_rx) = mpsc::channel();
    let factory = SpySamplerFactory::new(Some(sel_tx));
    let recorded_selections = Arc::clone(&factory.selections);

    let (snap_tx, snap_rx) = mpsc::channel();
    let notifier = TestUiNotifier {
        snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
        saved_configs_on_exit: Arc::new(Mutex::new(Some(Arc::clone(&saved_configs)))),
        ..Default::default()
    };
    let clock = AdjustableClock::new();
    let test_clock = clock.clone();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial snapshot must arrive");
        // Drain the slot so the next sample triggers a fresh notification.
        let _ = ctx.snapshot_slot.read_latest();

        // 1. Change non-metrics field only -> must NOT call update_selection.
        let mut cfg = initial.clone();
        cfg.locked = true;
        ctx.emit(UiEvent::ConfigChanged(cfg.clone()));

        // 2. Change selection -> must dispatch update_selection once.
        cfg.selection = MetricsSelection {
            gpu_id: Some("gpu-discrete-1".to_owned()),
            nic_id: Some("nic-lan".to_owned()),
        };
        ctx.emit(UiEvent::ConfigChanged(cfg.clone()));
        let seen_sel = sel_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("metrics worker must receive UpdateSelection");
        assert_eq!(seen_sel, cfg.selection);

        // 3. Change theme with unchanged selection -> must NOT re-dispatch update_selection.
        cfg.theme = ThemeMode::Dark;
        ctx.emit(UiEvent::ConfigChanged(cfg.clone()));

        // 4. Advance virtual clock by 2s and shorten interval 5s -> 1s (overdue) ->
        //    runtime must dispatch SetInterval and metrics worker must sample immediately.
        test_clock.advance(Duration::from_secs(2));
        cfg.refresh_interval = RefreshInterval::OneSec;
        cfg.opacity = OpacityPreset::Alpha50;
        ctx.emit(UiEvent::ConfigChanged(cfg.clone()));
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("shortening interval to overdue must trigger immediate sample");

        // 5. ExitRequested must flush latest config BEFORE calling request_exit().
        ctx.emit(UiEvent::ExitRequested);

        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        let count_at_exit = ctx
            .notifier
            .saved_count_at_exit_request
            .lock()
            .unwrap()
            .expect("request_exit must have recorded saved count");
        let saved_now = saved_configs.lock().unwrap();
        assert!(count_at_exit >= 1);
        assert_eq!(
            saved_now.last(),
            Some(&cfg),
            "latest config must already be flushed to disk before request_exit()"
        );
        Ok(())
    });

    let code = run_test_app(port, factory, host, clock);
    assert_eq!(code, 0);
    assert_eq!(
        recorded_selections.lock().unwrap().len(),
        1,
        "selection must be dispatched only when selection actually changes"
    );
    assert!(notifier.notices().is_empty());
}

#[test]
fn toggle_autostart_event_executes_off_ui_thread_with_fallback_on_failure() {
    let port = FakeAppConfigPort::with_outcome(
        ConfigLoadOutcome {
            config: AppConfig::default(),
            storage_mode: StorageMode::Standard,
            warning: None,
        },
        AutostartStatus::Disabled,
    );
    *port.sync_results.lock().unwrap() = VecDeque::from([
        Ok(AutostartStatus::Enabled),
        Err(ConfigError::Registry("access denied".into())),
        Err(ConfigError::Registry("still denied".into())),
    ]);
    *port.query_results.lock().unwrap() = VecDeque::from([
        Ok(AutostartStatus::DisabledBySystem),
        Err(ConfigError::Registry("query denied".into())),
    ]);
    let sync_thread_ids = Arc::clone(&port.sync_thread_ids);

    let (auto_tx, auto_rx) = mpsc::channel();
    let notifier = TestUiNotifier {
        autostart_tx: Arc::new(Mutex::new(Some(auto_tx))),
        ..Default::default()
    };
    let ui_thread_id = std::thread::current().id();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();

        ctx.emit(UiEvent::ToggleAutostart(true));
        assert_eq!(
            auto_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            AutostartStatus::Enabled
        );
        assert!(ctx.notifier.notices().is_empty());

        ctx.emit(UiEvent::ToggleAutostart(false));
        assert_eq!(
            auto_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            AutostartStatus::DisabledBySystem
        );
        assert_eq!(ctx.notifier.notices().len(), 1);

        ctx.emit(UiEvent::ToggleAutostart(true));
        assert_eq!(
            auto_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            AutostartStatus::DisabledBySystem
        );
        assert_eq!(ctx.notifier.notices().len(), 2);

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_test_app(port, SpySamplerFactory::new(None), host, SystemClock);
    assert_eq!(code, 0);
    let threads = sync_thread_ids.lock().unwrap();
    assert_eq!(threads.len(), 3);
    assert!(
        threads.iter().all(|&tid| tid != ui_thread_id),
        "sync_autostart must run on settings worker thread, not UI thread"
    );
    assert_eq!(
        notifier.autostart_updates(),
        vec![
            AutostartStatus::Enabled,
            AutostartStatus::DisabledBySystem,
            AutostartStatus::DisabledBySystem,
        ]
    );
}

#[test]
fn runtime_save_failures_deduplicate_tray_notices_per_error_kind() {
    let (done_tx, done_rx) = mpsc::channel();
    let port = FakeAppConfigPort::with_outcome(
        ConfigLoadOutcome {
            config: AppConfig::default(),
            storage_mode: StorageMode::Portable,
            warning: None,
        },
        AutostartStatus::Disabled,
    );
    *port.save_done_tx.lock().unwrap() = Some(done_tx);
    *port.save_results.lock().unwrap() = VecDeque::from([
        Err(ConfigError::ReadOnlyPortable("dir".into())),
        Err(ConfigError::ReadOnlyPortable("dir".into())),
        Err(ConfigError::Io("disk full".into())),
        Err(ConfigError::Io("disk full again".into())),
    ]);

    let notifier = TestUiNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        for i in 0..4 {
            ctx.emit(UiEvent::ConfigChanged(AppConfig {
                locked: i % 2 == 0,
                ..AppConfig::default()
            }));
            done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_test_app(port, SpySamplerFactory::new(None), host, SystemClock);
    assert_eq!(code, 0);
    assert_eq!(
        notifier.notices().len(),
        2,
        "ReadOnlyPortable and Io must each emit exactly one tray notice per session"
    );
}
