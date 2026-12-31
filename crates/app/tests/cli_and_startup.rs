use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use app::cli::parse_cli_args;
use app::ports::{
    ClipboardError, ClipboardPort, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, CpuMetrics, HardwareInventory, InventoryState,
    LogLevel, MetricSnapshot, MetricValue, MetricsSelection, RefreshInterval, StorageMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;

#[test]
fn parses_log_level_case_insensitively_and_ignores_other_arguments() {
    let cases = [
        (["--log-level", "error"], LogLevel::Error),
        (["--log-level", "WARN"], LogLevel::Warn),
        (["--log-level", "Info"], LogLevel::Info),
        (["--log-level", "DeBuG"], LogLevel::Debug),
        (["--log-level", "TRACE"], LogLevel::Trace),
    ];

    for (args, expected) in cases {
        let parsed = parse_cli_args(args);
        assert_eq!(parsed.log_level, Some(expected));
        assert!(
            parsed.warnings.is_empty(),
            "unexpected warnings: {:?}",
            parsed.warnings
        );
    }

    let equals_form = parse_cli_args(["--unrelated", "foo", "--log-level=DEBUG", "--flag"]);
    assert_eq!(equals_form.log_level, Some(LogLevel::Debug));
    assert!(equals_form.warnings.is_empty());

    let no_log_level = parse_cli_args(["--foo", "bar", "positional"]);
    assert_eq!(no_log_level.log_level, None);
    assert!(no_log_level.warnings.is_empty());
}

#[test]
fn invalid_or_missing_log_level_is_ignored_with_warning() {
    let invalid = parse_cli_args(["--log-level", "verbose"]);
    assert_eq!(invalid.log_level, None);
    assert_eq!(invalid.warnings.len(), 1);
    assert!(invalid.warnings[0].contains("verbose"));

    let invalid_equals = parse_cli_args(["--log-level=loud"]);
    assert_eq!(invalid_equals.log_level, None);
    assert_eq!(invalid_equals.warnings.len(), 1);
    assert!(invalid_equals.warnings[0].contains("loud"));

    let missing_value = parse_cli_args(["--log-level"]);
    assert_eq!(missing_value.log_level, None);
    assert_eq!(missing_value.warnings.len(), 1);

    let valid_then_invalid = parse_cli_args(["--log-level", "info", "--log-level", "bogus"]);
    assert_eq!(valid_then_invalid.log_level, Some(LogLevel::Info));
    assert_eq!(valid_then_invalid.warnings.len(), 1);
}

struct DropTrackingLogGuard {
    dropped: Arc<AtomicBool>,
}

impl Drop for DropTrackingLogGuard {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

struct FakeConfigPort {
    load_result: Mutex<Option<Result<ConfigLoadOutcome, ConfigError>>>,
    init_logging_error: Option<String>,
    reconcile_result: Mutex<Option<Result<AutostartStatus, ConfigError>>>,
    query_result: Mutex<Option<Result<AutostartStatus, ConfigError>>>,
    seen_cli_log_level: Arc<Mutex<Option<Option<LogLevel>>>>,
    log_guard_dropped: Arc<AtomicBool>,
    query_called: Arc<AtomicBool>,
}

impl FakeConfigPort {
    fn healthy(config: AppConfig, autostart: AutostartStatus) -> Self {
        Self {
            load_result: Mutex::new(Some(Ok(ConfigLoadOutcome {
                config,
                storage_mode: StorageMode::Standard,
                warning: None,
            }))),
            init_logging_error: None,
            reconcile_result: Mutex::new(Some(Ok(autostart))),
            query_result: Mutex::new(Some(Ok(AutostartStatus::Disabled))),
            seen_cli_log_level: Arc::new(Mutex::new(None)),
            log_guard_dropped: Arc::new(AtomicBool::new(false)),
            query_called: Arc::new(AtomicBool::new(false)),
        }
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
        self.query_called.store(true, Ordering::SeqCst);
        self.query_result.lock().unwrap().take().unwrap()
    }
}

impl ConfigPort for FakeConfigPort {
    type LogGuard = DropTrackingLogGuard;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        self.load_result.lock().unwrap().take().unwrap()
    }

    fn init_logging(
        &self,
        cli_override: Option<LogLevel>,
        _config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        *self.seen_cli_log_level.lock().unwrap() = Some(cli_override);
        if let Some(msg) = &self.init_logging_error {
            return Err(ConfigError::Io(msg.clone()));
        }
        Ok(DropTrackingLogGuard {
            dropped: Arc::clone(&self.log_guard_dropped),
        })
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

fn run_test_app<H: UiHost>(
    args: impl IntoIterator<Item = impl AsRef<str>>,
    config_port: FakeConfigPort,
    sampler_factory: TestSamplerFactory,
    ui_host: H,
) -> i32 {
    run_app(
        args,
        RuntimePorts {
            config: config_port,
            sampler_factory,
            inventory_scanner: StubInventoryScanner,
            ui_host,
            clock: SystemClock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    )
}

#[derive(Clone, Default)]
struct TestUiNotifier {
    snapshot_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    notice_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    notices: Arc<Mutex<Vec<(String, String)>>>,
    exit_requested: Arc<AtomicBool>,
}

impl TestUiNotifier {
    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }

    fn exit_requested(&self) -> bool {
        self.exit_requested.load(Ordering::SeqCst)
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

    fn show_tray_notice(&self, title: &str, body: &str) {
        self.notices
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
        if let Some(tx) = self.notice_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    fn reveal_compact_view(&self) {}

    fn request_exit(&self) {
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct TestSampler {
    dropped: Arc<AtomicBool>,
}

impl Drop for TestSampler {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl MetricsSampling for TestSampler {
    fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: 33.0,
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
    fn update_selection(&mut self, _selection: MetricsSelection) {}
    fn refresh_devices(&mut self) {}
}

struct TestSamplerFactory {
    fail: bool,
    attempts: Arc<AtomicUsize>,
    seen_selection: Arc<Mutex<Option<MetricsSelection>>>,
    sampler_dropped: Arc<AtomicBool>,
}

impl TestSamplerFactory {
    fn succeeding() -> Self {
        Self {
            fail: false,
            attempts: Arc::new(AtomicUsize::new(0)),
            seen_selection: Arc::new(Mutex::new(None)),
            sampler_dropped: Arc::new(AtomicBool::new(false)),
        }
    }

    fn failing() -> Self {
        Self {
            fail: true,
            attempts: Arc::new(AtomicUsize::new(0)),
            seen_selection: Arc::new(Mutex::new(None)),
            sampler_dropped: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl MetricsSamplerFactory for TestSamplerFactory {
    type Sampler = TestSampler;

    fn create(&self, selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        *self.seen_selection.lock().unwrap() = Some(selection);
        if self.fail {
            Err(MetricsInitError::ChannelSetupFailed("no pdh".to_owned()))
        } else {
            Ok(TestSampler {
                dropped: Arc::clone(&self.sampler_dropped),
            })
        }
    }
}

struct UiLoopContext<'a> {
    initial_config: AppConfig,
    initial_autostart: AutostartStatus,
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
        initial_config: AppConfig,
        initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        let mut ctx = UiLoopContext {
            initial_config,
            initial_autostart,
            snapshot_slot,
            inventory_slot,
            notifier: self.notifier,
            on_ready: Some(Box::new(on_ready)),
            on_event: Box::new(on_event),
        };
        (self.driver)(&mut ctx)
    }
}

#[test]
fn startup_happy_path_wires_config_autostart_metrics_and_clean_exit() {
    let cfg = AppConfig {
        refresh_interval: RefreshInterval::TwoSec,
        selection: MetricsSelection {
            gpu_id: Some("gpu-discrete-0".to_owned()),
            nic_id: None,
        },
        ..AppConfig::default()
    };

    let config_port = FakeConfigPort::healthy(cfg.clone(), AutostartStatus::Enabled);
    let seen_cli = Arc::clone(&config_port.seen_cli_log_level);
    let log_dropped = Arc::clone(&config_port.log_guard_dropped);
    let query_called = Arc::clone(&config_port.query_called);

    let factory = TestSamplerFactory::succeeding();
    let seen_selection = Arc::clone(&factory.seen_selection);
    let sampler_dropped = Arc::clone(&factory.sampler_dropped);

    let (snap_tx, snap_rx) = mpsc::channel();
    let notifier = TestUiNotifier {
        snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
        ..Default::default()
    };

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.initial_config, cfg);
        assert_eq!(ctx.initial_autostart, AutostartStatus::Enabled);
        assert_eq!(ctx.inventory_slot.read_latest(), InventoryState::Loading);

        ctx.ready();
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("metrics worker must deliver initial snapshot");
        assert!(ctx.snapshot_slot.read_latest().is_some());

        ctx.emit(UiEvent::ExitRequested);
        assert!(
            ctx.notifier.exit_requested(),
            "ExitRequested must invoke wakeup.request_exit()"
        );
        Ok(())
    });

    let code = run_test_app(["--log-level", "DEBUG"], config_port, factory, host);

    assert_eq!(code, 0);
    assert_eq!(*seen_cli.lock().unwrap(), Some(Some(LogLevel::Debug)));
    assert!(!query_called.load(Ordering::SeqCst));
    assert_eq!(
        *seen_selection.lock().unwrap(),
        Some(MetricsSelection {
            gpu_id: Some("gpu-discrete-0".to_owned()),
            nic_id: None,
        })
    );
    assert!(
        sampler_dropped.load(Ordering::SeqCst),
        "metrics worker must be stopped"
    );
    assert!(
        log_dropped.load(Ordering::SeqCst),
        "LogHandle must be dropped before exit"
    );
    assert!(notifier.notices().is_empty());
}

#[test]
fn startup_load_or_init_error_falls_back_to_default_config_and_notifies_after_on_ready() {
    let config_port = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Disabled);
    *config_port.load_result.lock().unwrap() =
        Some(Err(ConfigError::Io("permission denied".into())));
    let log_dropped = Arc::clone(&config_port.log_guard_dropped);

    let notifier = TestUiNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.initial_config, AppConfig::default());
        assert!(
            ctx.notifier.notices().is_empty(),
            "notice must not fire before on_ready"
        );
        ctx.ready();
        assert_eq!(
            ctx.notifier.notices().len(),
            1,
            "load_or_init failure must emit one tray notice after on_ready"
        );
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_test_app(
        std::iter::empty::<&str>(),
        config_port,
        TestSamplerFactory::succeeding(),
        host,
    );
    assert_eq!(code, 0);
    assert!(log_dropped.load(Ordering::SeqCst));
}

#[test]
fn startup_init_logging_error_continues_without_file_log() {
    let mut config_port = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Disabled);
    config_port.init_logging_error = Some("disk read-only".to_owned());

    let notifier = TestUiNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_test_app(
        std::iter::empty::<&str>(),
        config_port,
        TestSamplerFactory::succeeding(),
        host,
    );
    assert_eq!(code, 0);
    assert!(notifier.notices().is_empty());
}

#[test]
fn startup_autostart_reconcile_failure_falls_back_to_query_then_disabled() {
    // Case A: reconcile fails -> query succeeds with DisabledBySystem
    let port_a = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Enabled);
    *port_a.reconcile_result.lock().unwrap() =
        Some(Err(ConfigError::Registry("access denied".into())));
    *port_a.query_result.lock().unwrap() = Some(Ok(AutostartStatus::DisabledBySystem));
    let query_called_a = Arc::clone(&port_a.query_called);
    let notifier_a = TestUiNotifier::default();

    let host_a = ScriptedUiHost::new(notifier_a.clone(), move |ctx| {
        assert_eq!(ctx.initial_autostart, AutostartStatus::DisabledBySystem);
        ctx.ready();
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    assert_eq!(
        run_test_app(
            std::iter::empty::<&str>(),
            port_a,
            TestSamplerFactory::succeeding(),
            host_a,
        ),
        0
    );
    assert!(query_called_a.load(Ordering::SeqCst));
    assert!(notifier_a.notices().is_empty());

    // Case B: reconcile fails -> query fails -> Disabled without tray notice
    let port_b = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Enabled);
    *port_b.reconcile_result.lock().unwrap() = Some(Err(ConfigError::Registry("err1".into())));
    *port_b.query_result.lock().unwrap() = Some(Err(ConfigError::Registry("err2".into())));
    let notifier_b = TestUiNotifier::default();

    let host_b = ScriptedUiHost::new(notifier_b.clone(), move |ctx| {
        assert_eq!(ctx.initial_autostart, AutostartStatus::Disabled);
        ctx.ready();
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    assert_eq!(
        run_test_app(
            std::iter::empty::<&str>(),
            port_b,
            TestSamplerFactory::succeeding(),
            host_b,
        ),
        0
    );
    assert!(notifier_b.notices().is_empty());
}

#[test]
fn startup_metrics_sampler_failure_notifies_once_and_keeps_snapshot_slot_none() {
    let config_port = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Disabled);
    let factory = TestSamplerFactory::failing();
    let attempts = Arc::clone(&factory.attempts);

    let (notice_tx, notice_rx) = mpsc::channel();
    let notifier = TestUiNotifier {
        notice_tx: Arc::new(Mutex::new(Some(notice_tx))),
        ..Default::default()
    };

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        notice_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected tray notice from failed metrics sampler init");
        assert_eq!(ctx.snapshot_slot.read_latest(), None);
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_test_app(std::iter::empty::<&str>(), config_port, factory, host);

    assert_eq!(code, 0);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(notifier.notices().len(), 1);
}

#[test]
fn ui_errors_including_device_lost_exhausted_exit_with_code_1_and_cleanup() {
    // Error before on_ready (WindowInitFailed)
    let port_early = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Disabled);
    let log_dropped_early = Arc::clone(&port_early.log_guard_dropped);
    let host_early = ScriptedUiHost::new(TestUiNotifier::default(), move |_ctx| {
        Err(UiError::WindowInitFailed("headless".into()))
    });

    assert_eq!(
        run_test_app(
            std::iter::empty::<&str>(),
            port_early,
            TestSamplerFactory::succeeding(),
            host_early,
        ),
        1
    );
    assert!(log_dropped_early.load(Ordering::SeqCst));

    // Error after on_ready (DeviceLostExhausted) must stop running metrics worker and drop LogHandle
    let port_lost = FakeConfigPort::healthy(AppConfig::default(), AutostartStatus::Disabled);
    let log_dropped_lost = Arc::clone(&port_lost.log_guard_dropped);
    let factory = TestSamplerFactory::succeeding();
    let sampler_dropped = Arc::clone(&factory.sampler_dropped);
    let (snap_tx, snap_rx) = mpsc::channel();
    let notifier = TestUiNotifier {
        snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
        ..Default::default()
    };

    let host_lost = ScriptedUiHost::new(notifier, move |ctx| {
        ctx.ready();
        snap_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should start before DeviceLostExhausted");
        Err(UiError::DeviceLostExhausted)
    });

    assert_eq!(
        run_test_app(std::iter::empty::<&str>(), port_lost, factory, host_lost),
        1
    );
    assert!(
        sampler_dropped.load(Ordering::SeqCst),
        "metrics worker must be stopped even on UiError::DeviceLostExhausted"
    );
    assert!(log_dropped_lost.load(Ordering::SeqCst));
}
