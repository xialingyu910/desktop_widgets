use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use app::ports::{
    ClipboardError, ClipboardPort, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app, run_app_with_single_instance};
use app::single_instance::{
    SingleInstanceAcquisition, SingleInstancePort, SingleInstancePrimary, WakeupSendOutcome,
};
use app::slot::OverwriteSlot;
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, ConfigWarning, CpuInventory, CpuMetrics,
    HardwareInventory, InventoryState, LogLevel, MetricSnapshot, MetricValue, MetricsSelection,
    StorageMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;
use tempfile::TempDir;

struct DropLogGuard(Arc<AtomicBool>);

impl Drop for DropLogGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct AcceptanceConfigPort {
    load_result: Mutex<Option<Result<ConfigLoadOutcome, ConfigError>>>,
    logs_dir: PathBuf,
    save_calls: Arc<AtomicUsize>,
    log_guard_dropped: Arc<AtomicBool>,
}

impl AcceptanceConfigPort {
    fn with_outcome(outcome: Result<ConfigLoadOutcome, ConfigError>, logs_dir: PathBuf) -> Self {
        Self {
            load_result: Mutex::new(Some(outcome)),
            logs_dir,
            save_calls: Arc::new(AtomicUsize::new(0)),
            log_guard_dropped: Arc::new(AtomicBool::new(false)),
        }
    }

    fn healthy(config: AppConfig, logs_dir: PathBuf) -> Self {
        Self::with_outcome(
            Ok(ConfigLoadOutcome {
                config,
                storage_mode: StorageMode::Standard,
                warning: None,
            }),
            logs_dir,
        )
    }
}

impl SettingsPort for AcceptanceConfigPort {
    fn save(&self, _config: &AppConfig) -> Result<(), ConfigError> {
        self.save_calls.fetch_add(1, Ordering::SeqCst);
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

impl ConfigPort for AcceptanceConfigPort {
    type LogGuard = DropLogGuard;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        self.load_result.lock().unwrap().take().unwrap()
    }

    fn init_logging(
        &self,
        _cli_override: Option<LogLevel>,
        _config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        Ok(DropLogGuard(Arc::clone(&self.log_guard_dropped)))
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn logs_dir(&self) -> PathBuf {
        self.logs_dir.clone()
    }
}

struct SequenceSampler {
    snapshots: VecDeque<MetricSnapshot>,
    dropped: Arc<AtomicBool>,
}

impl Drop for SequenceSampler {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl MetricsSampling for SequenceSampler {
    fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        self.snapshots.pop_front().unwrap_or(MetricSnapshot {
            cpu: MetricValue::Unsupported,
            memory: MetricValue::Unsupported,
            gpu: MetricValue::Unsupported,
            disk: MetricValue::Unsupported,
            network: MetricValue::Unsupported,
            available_gpus: Vec::new(),
            available_nics: Vec::new(),
        })
    }

    fn reset_baseline(&mut self) {}
    fn update_selection(&mut self, _selection: MetricsSelection) {}
    fn refresh_devices(&mut self) {}
}

struct SequenceSamplerFactory {
    snapshots: Mutex<VecDeque<MetricSnapshot>>,
    sampler_dropped: Arc<AtomicBool>,
}

impl SequenceSamplerFactory {
    fn new(snapshots: Vec<MetricSnapshot>) -> Self {
        Self {
            snapshots: Mutex::new(VecDeque::from(snapshots)),
            sampler_dropped: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl MetricsSamplerFactory for SequenceSamplerFactory {
    type Sampler = SequenceSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        let queue = std::mem::take(&mut *self.snapshots.lock().unwrap());
        Ok(SequenceSampler {
            snapshots: queue,
            dropped: Arc::clone(&self.sampler_dropped),
        })
    }
}

struct QueueInventoryScanner {
    results: Mutex<VecDeque<Result<HardwareInventory, InventoryError>>>,
}

impl QueueInventoryScanner {
    fn new(results: Vec<Result<HardwareInventory, InventoryError>>) -> Self {
        Self {
            results: Mutex::new(VecDeque::from(results)),
        }
    }
}

impl InventoryScanning for QueueInventoryScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        self.results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(HardwareInventory::default()))
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        current.clone()
    }
}

struct QueueClipboard {
    results: Mutex<VecDeque<Result<(), ClipboardError>>>,
    attempts: Arc<AtomicUsize>,
}

impl QueueClipboard {
    fn new(results: Vec<Result<(), ClipboardError>>) -> Self {
        Self {
            results: Mutex::new(VecDeque::from(results)),
            attempts: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl ClipboardPort for QueueClipboard {
    fn try_write_unicode_text(&self, _text: &str) -> Result<(), ClipboardError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
    }
}

struct FailingShell {
    calls: Arc<AtomicUsize>,
    error: String,
}

impl ShellPort for FailingShell {
    fn open_directory(&self, _path: &Path) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(self.error.clone())
    }
}

#[derive(Clone, Default)]
struct AcceptanceNotifier {
    snapshot_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    inventory_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    notices: Arc<Mutex<Vec<(String, String)>>>,
    reveal_calls: Arc<AtomicUsize>,
    exit_requested: Arc<AtomicBool>,
}

impl AcceptanceNotifier {
    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }
}

impl UiNotifier for AcceptanceNotifier {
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
        self.notices
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
    }

    fn reveal_compact_view(&self) {
        self.reveal_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn request_exit(&self) {
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct UiContext<'a> {
    initial_config: AppConfig,
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    notifier: AcceptanceNotifier,
    on_ready: Option<Box<dyn FnOnce(AcceptanceNotifier) + 'a>>,
    on_event: Box<dyn FnMut(UiEvent)>,
}

impl UiContext<'_> {
    fn ready(&mut self) {
        let cb = self.on_ready.take().expect("on_ready already invoked");
        cb(self.notifier.clone());
    }

    fn emit(&mut self, event: UiEvent) {
        (self.on_event)(event);
    }
}

struct ScriptedHost<F> {
    notifier: AcceptanceNotifier,
    driver: F,
}

impl<F> ScriptedHost<F>
where
    F: FnOnce(&mut UiContext<'_>) -> Result<(), UiError>,
{
    fn new(notifier: AcceptanceNotifier, driver: F) -> Self {
        Self { notifier, driver }
    }
}

impl<F> UiHost for ScriptedHost<F>
where
    F: FnOnce(&mut UiContext<'_>) -> Result<(), UiError>,
{
    type Notifier = AcceptanceNotifier;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        let mut ctx = UiContext {
            initial_config,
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
fn workspace_has_no_tokio_dependency_and_exports_run_production() {
    // Type-level check that the public composition entrypoint exists.
    let _prod_fn: fn(std::iter::Empty<&'static str>) -> i32 = app::run_production;

    let app_manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let app_toml = fs::read_to_string(&app_manifest).expect("read crates/app/Cargo.toml");
    assert!(
        !app_toml.contains("tokio"),
        "app crate must not depend on tokio (ADR-0002)"
    );

    let lock_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join("Cargo.lock");
    let lock_text = fs::read_to_string(&lock_path).expect("read workspace Cargo.lock");
    assert!(
        !lock_text.contains("name = \"tokio\""),
        "workspace must not pull in tokio async runtime (ADR-0002)"
    );
}

#[test]
fn all_ui_error_variants_exit_with_code_1_and_clean_up_workers_and_logs() {
    let make_errors = || {
        vec![
            UiError::WindowInitFailed("window failed".into()),
            UiError::RendererInitFailed("d2d failed".into()),
            UiError::TrayInitFailed("tray failed".into()),
            UiError::DeviceLostExhausted,
        ]
    };

    // Pre-on_ready failures for every declared UiError variant.
    for err in make_errors() {
        let config_port = AcceptanceConfigPort::healthy(AppConfig::default(), PathBuf::from("log"));
        let log_dropped = Arc::clone(&config_port.log_guard_dropped);
        let host = ScriptedHost::new(AcceptanceNotifier::default(), move |_ctx| Err(err));

        let code = run_app(
            std::iter::empty::<&str>(),
            RuntimePorts {
                config: config_port,
                sampler_factory: SequenceSamplerFactory::new(Vec::new()),
                inventory_scanner: QueueInventoryScanner::new(Vec::new()),
                ui_host: host,
                clock: SystemClock,
                clipboard: QueueClipboard::new(Vec::new()),
                shell: FailingShell {
                    calls: Arc::new(AtomicUsize::new(0)),
                    error: String::new(),
                },
            },
        );
        assert_eq!(code, 1);
        assert!(log_dropped.load(Ordering::SeqCst));
    }

    // Post-on_ready failures for every declared UiError variant stop running workers too.
    for err in make_errors() {
        let config_port = AcceptanceConfigPort::healthy(AppConfig::default(), PathBuf::from("log"));
        let log_dropped = Arc::clone(&config_port.log_guard_dropped);
        let factory = SequenceSamplerFactory::new(Vec::new());
        let sampler_dropped = Arc::clone(&factory.sampler_dropped);
        let (snap_tx, snap_rx) = mpsc::channel();
        let notifier = AcceptanceNotifier {
            snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
            ..Default::default()
        };

        let host = ScriptedHost::new(notifier, move |ctx| {
            ctx.ready();
            snap_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("metrics worker should publish initial sample");
            Err(err)
        });

        let code = run_app(
            std::iter::empty::<&str>(),
            RuntimePorts {
                config: config_port,
                sampler_factory: factory,
                inventory_scanner: QueueInventoryScanner::new(Vec::new()),
                ui_host: host,
                clock: SystemClock,
                clipboard: QueueClipboard::new(Vec::new()),
                shell: FailingShell {
                    calls: Arc::new(AtomicUsize::new(0)),
                    error: String::new(),
                },
            },
        );
        assert_eq!(code, 1);
        assert!(sampler_dropped.load(Ordering::SeqCst));
        assert!(log_dropped.load(Ordering::SeqCst));
    }
}

#[test]
fn load_or_init_all_config_error_variants_fallback_to_default_and_notify_once() {
    let errors = vec![
        ConfigError::ReadOnlyPortable("portable".into()),
        ConfigError::SchemaTooNew { found_version: 99 },
        ConfigError::Io("io denied".into()),
        ConfigError::Registry("reg denied".into()),
    ];

    for err in errors {
        let config_port = AcceptanceConfigPort::with_outcome(Err(err), PathBuf::from("logs"));
        let notifier = AcceptanceNotifier::default();
        let host = ScriptedHost::new(notifier.clone(), |ctx| {
            assert_eq!(ctx.initial_config, AppConfig::default());
            assert!(ctx.notifier.notices().is_empty());
            ctx.ready();
            assert_eq!(ctx.notifier.notices().len(), 1);
            ctx.emit(UiEvent::ExitRequested);
            Ok(())
        });

        let code = run_app(
            std::iter::empty::<&str>(),
            RuntimePorts {
                config: config_port,
                sampler_factory: SequenceSamplerFactory::new(Vec::new()),
                inventory_scanner: QueueInventoryScanner::new(Vec::new()),
                ui_host: host,
                clock: SystemClock,
                clipboard: QueueClipboard::new(Vec::new()),
                shell: FailingShell {
                    calls: Arc::new(AtomicUsize::new(0)),
                    error: String::new(),
                },
            },
        );
        assert_eq!(code, 0);
    }
}

#[test]
fn schema_too_new_without_user_change_never_calls_save() {
    let config_port = AcceptanceConfigPort::with_outcome(
        Ok(ConfigLoadOutcome {
            config: AppConfig::default(),
            storage_mode: StorageMode::Standard,
            warning: Some(ConfigWarning::SchemaTooNew { found_version: 42 }),
        }),
        PathBuf::from("logs"),
    );
    let save_calls = Arc::clone(&config_port.save_calls);
    let (snap_tx, snap_rx) = mpsc::channel();
    let (inv_tx, inv_rx) = mpsc::channel();
    let notifier = AcceptanceNotifier {
        snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
        inventory_tx: Arc::new(Mutex::new(Some(inv_tx))),
        ..Default::default()
    };

    let host = ScriptedHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        assert_eq!(ctx.notifier.notices().len(), 1);
        snap_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: config_port,
            sampler_factory: SequenceSamplerFactory::new(Vec::new()),
            inventory_scanner: QueueInventoryScanner::new(Vec::new()),
            ui_host: host,
            clock: SystemClock,
            clipboard: QueueClipboard::new(Vec::new()),
            shell: FailingShell {
                calls: Arc::new(AtomicUsize::new(0)),
                error: String::new(),
            },
        },
    );

    assert_eq!(code, 0);
    assert_eq!(
        save_calls.load(Ordering::SeqCst),
        0,
        "SchemaTooNew without explicit ConfigChanged must never overwrite disk"
    );
}

type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

struct CallbackPrimaryGuard {
    callback_slot: Arc<Mutex<Option<WakeupCallback>>>,
    fail_listener: bool,
}

impl SingleInstancePrimary for CallbackPrimaryGuard {
    type ListenerGuard = ();

    fn start_listener(&self, on_wakeup: WakeupCallback) -> Result<(), String> {
        if self.fail_listener {
            return Err("simulated HWND_MESSAGE creation failure".to_owned());
        }
        *self.callback_slot.lock().unwrap() = Some(on_wakeup);
        Ok(())
    }
}

struct CustomSingleInstancePort {
    callback_slot: Arc<Mutex<Option<WakeupCallback>>>,
    fail_listener: bool,
}

impl SingleInstancePort for CustomSingleInstancePort {
    type Primary = CallbackPrimaryGuard;

    fn acquire(&self) -> SingleInstanceAcquisition<Self::Primary> {
        SingleInstanceAcquisition::Primary(CallbackPrimaryGuard {
            callback_slot: Arc::clone(&self.callback_slot),
            fail_listener: self.fail_listener,
        })
    }

    fn notify_primary(&self) -> WakeupSendOutcome {
        WakeupSendOutcome::Sent
    }
}

#[test]
fn instance_wakeup_never_triggers_config_save_and_listener_init_error_is_non_fatal() {
    // Subcase A: Wakeups before and after on_ready reveal Compact View without saving config.
    let locked_ct_cfg = AppConfig {
        locked: true,
        click_through: true,
        ..AppConfig::default()
    };
    let config_port = AcceptanceConfigPort::healthy(locked_ct_cfg, PathBuf::from("logs"));
    let save_calls = Arc::clone(&config_port.save_calls);
    let callback_slot: Arc<Mutex<Option<WakeupCallback>>> = Arc::new(Mutex::new(None));
    let cb_for_ui = Arc::clone(&callback_slot);
    let notifier = AcceptanceNotifier::default();

    let host = ScriptedHost::new(notifier.clone(), move |ctx| {
        let trigger = cb_for_ui.lock().unwrap().clone().unwrap();
        trigger();
        ctx.ready();
        trigger();
        assert_eq!(ctx.notifier.reveal_calls.load(Ordering::SeqCst), 2);
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app_with_single_instance(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: config_port,
            sampler_factory: SequenceSamplerFactory::new(Vec::new()),
            inventory_scanner: QueueInventoryScanner::new(Vec::new()),
            ui_host: host,
            clock: SystemClock,
            clipboard: QueueClipboard::new(Vec::new()),
            shell: FailingShell {
                calls: Arc::new(AtomicUsize::new(0)),
                error: String::new(),
            },
        },
        CustomSingleInstancePort {
            callback_slot,
            fail_listener: false,
        },
    );
    assert_eq!(code, 0);
    assert_eq!(
        save_calls.load(Ordering::SeqCst),
        0,
        "Instance Wakeup must never mutate or persist config"
    );

    // Subcase B: Listener window startup failure is logged and non-fatal.
    let config_port_b = AcceptanceConfigPort::healthy(AppConfig::default(), PathBuf::from("logs"));
    let host_b = ScriptedHost::new(AcceptanceNotifier::default(), |ctx| {
        ctx.ready();
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });
    let code_b = run_app_with_single_instance(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: config_port_b,
            sampler_factory: SequenceSamplerFactory::new(Vec::new()),
            inventory_scanner: QueueInventoryScanner::new(Vec::new()),
            ui_host: host_b,
            clock: SystemClock,
            clipboard: QueueClipboard::new(Vec::new()),
            shell: FailingShell {
                calls: Arc::new(AtomicUsize::new(0)),
                error: String::new(),
            },
        },
        CustomSingleInstancePort {
            callback_slot: Arc::new(Mutex::new(None)),
            fail_listener: true,
        },
    );
    assert_eq!(code_b, 0);
}

#[test]
fn run_app_handles_clipboard_busy_failure_failed_none_and_open_logs_dir_shell_error() {
    let temp = TempDir::new().unwrap();
    let logs_dir = temp.path().join("missing_logs");

    let ready_inv = HardwareInventory {
        cpu: CpuInventory {
            name: Some("Acceptance CPU".to_owned()),
            ..CpuInventory::default()
        },
        ..HardwareInventory::default()
    };

    let scanner = QueueInventoryScanner::new(vec![
        Err(InventoryError::SourceFailed("initial failure".into())),
        Ok(ready_inv),
    ]);
    let clipboard = QueueClipboard::new(vec![Err(ClipboardError::Busy("locked".into())); 6]);
    let clipboard_attempts = Arc::clone(&clipboard.attempts);
    let shell_calls = Arc::new(AtomicUsize::new(0));
    let shell = FailingShell {
        calls: Arc::clone(&shell_calls),
        error: "ShellExecuteW failed with code 5".to_owned(),
    };

    let (inv_tx, inv_rx) = mpsc::channel();
    let notifier = AcceptanceNotifier {
        inventory_tx: Arc::new(Mutex::new(Some(inv_tx))),
        ..Default::default()
    };
    let logs_dir_check = logs_dir.clone();

    let host = ScriptedHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        // Wait for initial scan failure -> Failed { cached: None }.
        inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Failed { cached: None, .. }
        ));

        // 1. Copy while Failed { cached: None } -> 「清单尚未就绪」, clipboard untouched.
        ctx.emit(UiEvent::CopyInventorySummary);
        assert_eq!(clipboard_attempts.load(Ordering::SeqCst), 0);
        assert_eq!(ctx.notifier.notices().len(), 1);
        assert!(ctx.notifier.notices()[0].0.contains("清单尚未就绪"));

        // 2. Rescan succeeds -> Ready, then Copy exhausts 5x20ms Busy retries -> failure notice.
        ctx.emit(UiEvent::RequestInventoryRefresh);
        inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(_)
        ));

        ctx.emit(UiEvent::CopyInventorySummary);
        assert_eq!(clipboard_attempts.load(Ordering::SeqCst), 6);
        assert_eq!(ctx.notifier.notices().len(), 2);
        assert!(ctx.notifier.notices()[1].0.contains("失败"));

        // 3. OpenLogsDir creates missing dir, shell fails -> failure notice.
        ctx.emit(UiEvent::OpenLogsDir);
        assert!(logs_dir_check.is_dir());
        assert_eq!(shell_calls.load(Ordering::SeqCst), 1);
        assert_eq!(ctx.notifier.notices().len(), 3);

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: AcceptanceConfigPort::healthy(AppConfig::default(), logs_dir),
            sampler_factory: SequenceSamplerFactory::new(Vec::new()),
            inventory_scanner: scanner,
            ui_host: host,
            clock: SystemClock,
            clipboard,
            shell,
        },
    );
    assert_eq!(code, 0);
}

#[test]
fn pre_ready_ui_events_are_safe_noops_and_boundary_snapshots_publish_cleanly() {
    let restricted_snapshot = MetricSnapshot {
        cpu: MetricValue::PermissionRestricted,
        memory: MetricValue::PermissionRestricted,
        gpu: MetricValue::PermissionRestricted,
        disk: MetricValue::PermissionRestricted,
        network: MetricValue::PermissionRestricted,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    };

    let (snap_tx, snap_rx) = mpsc::channel();
    let notifier = AcceptanceNotifier {
        snapshot_tx: Arc::new(Mutex::new(Some(snap_tx))),
        ..Default::default()
    };
    let expected_snap = restricted_snapshot.clone();

    let host = ScriptedHost::new(notifier.clone(), move |ctx| {
        // Emit every UiEvent variant BEFORE on_ready: must never panic or deadlock.
        ctx.emit(UiEvent::ConfigChanged(AppConfig::default()));
        ctx.emit(UiEvent::ToggleAutostart(true));
        ctx.emit(UiEvent::RequestInventoryRefresh);
        ctx.emit(UiEvent::RequestVolumeRefresh);
        ctx.emit(UiEvent::CopyInventorySummary);
        ctx.emit(UiEvent::ResetPositionToPrimary);
        ctx.emit(UiEvent::OpenLogsDir);
        ctx.emit(UiEvent::PowerPauseChanged { paused: true });
        ctx.emit(UiEvent::DeviceTopologyChanged);
        ctx.emit(UiEvent::ExitRequested);
        assert!(!ctx.notifier.exit_requested.load(Ordering::SeqCst));

        // Now complete normal startup and observe the all-PermissionRestricted boundary snapshot.
        ctx.ready();
        snap_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(ctx.snapshot_slot.read_latest(), Some(expected_snap));

        ctx.emit(UiEvent::ExitRequested);
        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: AcceptanceConfigPort::healthy(AppConfig::default(), PathBuf::from("logs")),
            sampler_factory: SequenceSamplerFactory::new(vec![restricted_snapshot]),
            inventory_scanner: QueueInventoryScanner::new(Vec::new()),
            ui_host: host,
            clock: SystemClock,
            clipboard: QueueClipboard::new(Vec::new()),
            shell: FailingShell {
                calls: Arc::new(AtomicUsize::new(0)),
                error: String::new(),
            },
        },
    );
    assert_eq!(code, 0);
}

#[test]
fn overwrite_slot_preserves_latest_value_under_multithreaded_contention() {
    const WRITES: u32 = 1_000;
    let slot = Arc::new(OverwriteSlot::new(None::<MetricSnapshot>));
    let notifications = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));

    let slot_reader = Arc::clone(&slot);
    let done_reader = Arc::clone(&done);
    let reader = thread::spawn(move || {
        let mut last_seen = 0.0_f32;
        while !done_reader.load(Ordering::Acquire) {
            if let Some(snap) = slot_reader.read_latest()
                && let MetricValue::Available(cpu) = snap.cpu
            {
                assert!(
                    cpu.usage_percent >= last_seen,
                    "snapshot values must never move backwards ({} < {})",
                    cpu.usage_percent,
                    last_seen
                );
                last_seen = cpu.usage_percent;
            }
        }
    });

    for i in 1..=WRITES {
        let snap = MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: i as f32,
                frequency_ghz: MetricValue::Unsupported,
            }),
            memory: MetricValue::Unsupported,
            gpu: MetricValue::Unsupported,
            disk: MetricValue::Unsupported,
            network: MetricValue::Unsupported,
            available_gpus: Vec::new(),
            available_nics: Vec::new(),
        };
        let n = Arc::clone(&notifications);
        slot.publish(Some(snap), || {
            n.fetch_add(1, Ordering::SeqCst);
        });
    }
    done.store(true, Ordering::Release);
    reader.join().unwrap();

    let final_snap = slot.read_latest().expect("final snapshot must be present");
    assert_eq!(
        final_snap.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: WRITES as f32,
            frequency_ghz: MetricValue::Unsupported,
        })
    );
    let total_notifies = notifications.load(Ordering::SeqCst);
    assert!(
        (1..=WRITES as usize).contains(&total_notifies),
        "unexpected notification count: {total_notifies}"
    );
}
