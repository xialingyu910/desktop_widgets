use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app::ports::{
    ClipboardError, ClipboardPort, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app_with_single_instance};
use app::single_instance::{
    MutexClassification, SECONDARY_WAKEUP_POLL_INTERVAL, SECONDARY_WAKEUP_RETRY_TIMEOUT,
    SINGLE_INSTANCE_MUTEX_NAME, SingleInstanceAcquisition, SingleInstancePort,
    SingleInstancePrimary, WAKEUP_LISTENER_STACK_SIZE, WAKEUP_LISTENER_THREAD_NAME, WakeupRelay,
    WakeupSendOutcome, classify_mutex_result, retry_send_wakeup,
};
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, HardwareInventory, InventoryState, LogLevel,
    MetricSnapshot, MetricValue, MetricsSelection, StorageMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;

struct TrackingConfigPort {
    load_calls: Arc<AtomicUsize>,
    init_logging_calls: Arc<AtomicUsize>,
    reconcile_calls: Arc<AtomicUsize>,
    initial_config: AppConfig,
}

impl TrackingConfigPort {
    fn new(initial_config: AppConfig) -> Self {
        Self {
            load_calls: Arc::new(AtomicUsize::new(0)),
            init_logging_calls: Arc::new(AtomicUsize::new(0)),
            reconcile_calls: Arc::new(AtomicUsize::new(0)),
            initial_config,
        }
    }
}

impl SettingsPort for TrackingConfigPort {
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

impl ConfigPort for TrackingConfigPort {
    type LogGuard = ();

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        self.load_calls.fetch_add(1, Ordering::SeqCst);
        Ok(ConfigLoadOutcome {
            config: self.initial_config.clone(),
            storage_mode: StorageMode::Standard,
            warning: None,
        })
    }

    fn init_logging(
        &self,
        _cli_override: Option<LogLevel>,
        _config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        self.init_logging_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        self.reconcile_calls.fetch_add(1, Ordering::SeqCst);
        Ok(AutostartStatus::Disabled)
    }

    fn logs_dir(&self) -> PathBuf {
        PathBuf::from("test-logs")
    }
}

struct StubSampler;

impl MetricsSampling for StubSampler {
    fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        MetricSnapshot {
            cpu: MetricValue::Unsupported,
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

struct StubSamplerFactory;

impl MetricsSamplerFactory for StubSamplerFactory {
    type Sampler = StubSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(StubSampler)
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

#[derive(Clone, Default)]
struct RecordingUiNotifier {
    reveal_calls: Arc<AtomicUsize>,
    exit_requested: Arc<AtomicBool>,
}

impl RecordingUiNotifier {
    fn reveal_calls(&self) -> usize {
        self.reveal_calls.load(Ordering::SeqCst)
    }
}

impl UiNotifier for RecordingUiNotifier {
    fn notify_snapshot(&self) {}
    fn notify_inventory(&self) {}
    fn notify_autostart(&self, _status: AutostartStatus) {}
    fn show_tray_notice(&self, _title: &str, _body: &str) {}

    fn reveal_compact_view(&self) {
        self.reveal_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn request_exit(&self) {
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct UiLoopContext<'a> {
    initial_config: AppConfig,
    notifier: RecordingUiNotifier,
    on_ready: Option<Box<dyn FnOnce(RecordingUiNotifier) + 'a>>,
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
    notifier: RecordingUiNotifier,
    entered: Arc<AtomicBool>,
    driver: F,
}

impl<F> ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    fn new(notifier: RecordingUiNotifier, driver: F) -> Self {
        Self {
            notifier,
            entered: Arc::new(AtomicBool::new(false)),
            driver,
        }
    }
}

impl<F> UiHost for ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    type Notifier = RecordingUiNotifier;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        _snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        _inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        self.entered.store(true, Ordering::SeqCst);
        let mut ctx = UiLoopContext {
            initial_config,
            notifier: self.notifier,
            on_ready: Some(Box::new(on_ready)),
            on_event: Box::new(on_event),
        };
        (self.driver)(&mut ctx)
    }
}

type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

struct FakeListenerGuard {
    dropped: Arc<AtomicBool>,
}

impl Drop for FakeListenerGuard {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

struct FakePrimaryGuard {
    callback_slot: Arc<Mutex<Option<WakeupCallback>>>,
    listener_dropped: Arc<AtomicBool>,
    primary_dropped: Arc<AtomicBool>,
}

impl Drop for FakePrimaryGuard {
    fn drop(&mut self) {
        self.primary_dropped.store(true, Ordering::SeqCst);
    }
}

impl SingleInstancePrimary for FakePrimaryGuard {
    type ListenerGuard = FakeListenerGuard;

    fn start_listener(&self, on_wakeup: WakeupCallback) -> Result<Self::ListenerGuard, String> {
        *self.callback_slot.lock().unwrap() = Some(on_wakeup);
        Ok(FakeListenerGuard {
            dropped: Arc::clone(&self.listener_dropped),
        })
    }
}

struct FakeSingleInstancePort {
    already_running: bool,
    notify_outcome: WakeupSendOutcome,
    notify_calls: Arc<AtomicUsize>,
    callback_slot: Arc<Mutex<Option<WakeupCallback>>>,
    listener_dropped: Arc<AtomicBool>,
    primary_dropped: Arc<AtomicBool>,
}

impl FakeSingleInstancePort {
    fn primary() -> Self {
        Self {
            already_running: false,
            notify_outcome: WakeupSendOutcome::Sent,
            notify_calls: Arc::new(AtomicUsize::new(0)),
            callback_slot: Arc::new(Mutex::new(None)),
            listener_dropped: Arc::new(AtomicBool::new(false)),
            primary_dropped: Arc::new(AtomicBool::new(false)),
        }
    }

    fn secondary(outcome: WakeupSendOutcome) -> Self {
        Self {
            already_running: true,
            notify_outcome: outcome,
            notify_calls: Arc::new(AtomicUsize::new(0)),
            callback_slot: Arc::new(Mutex::new(None)),
            listener_dropped: Arc::new(AtomicBool::new(false)),
            primary_dropped: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl SingleInstancePort for FakeSingleInstancePort {
    type Primary = FakePrimaryGuard;

    fn acquire(&self) -> SingleInstanceAcquisition<Self::Primary> {
        if self.already_running {
            SingleInstanceAcquisition::AlreadyRunning
        } else {
            SingleInstanceAcquisition::Primary(FakePrimaryGuard {
                callback_slot: Arc::clone(&self.callback_slot),
                listener_dropped: Arc::clone(&self.listener_dropped),
                primary_dropped: Arc::clone(&self.primary_dropped),
            })
        }
    }

    fn notify_primary(&self) -> WakeupSendOutcome {
        self.notify_calls.fetch_add(1, Ordering::SeqCst);
        self.notify_outcome
    }
}

#[test]
fn wakeup_relay_buffers_pre_ready_wakeup_and_replays_once_on_attach() {
    let relay = WakeupRelay::<RecordingUiNotifier>::new();
    let notifier = RecordingUiNotifier::default();

    // Multiple wakeups before on_ready coalesce into a single replay on attach.
    relay.trigger();
    relay.trigger();
    assert_eq!(notifier.reveal_calls(), 0);

    relay.attach(notifier.clone());
    assert_eq!(notifier.reveal_calls(), 1);

    // Post-ready wakeups forward immediately.
    relay.trigger();
    assert_eq!(notifier.reveal_calls(), 2);

    // After detach, further wakeups do not call the old notifier.
    relay.detach();
    relay.trigger();
    assert_eq!(notifier.reveal_calls(), 2);
}

#[test]
fn secondary_instance_exits_0_without_loading_config_or_initializing_logging() {
    for outcome in [WakeupSendOutcome::Sent, WakeupSendOutcome::TimedOut] {
        let config_port = TrackingConfigPort::new(AppConfig::default());
        let load_calls = Arc::clone(&config_port.load_calls);
        let init_logging_calls = Arc::clone(&config_port.init_logging_calls);
        let reconcile_calls = Arc::clone(&config_port.reconcile_calls);

        let host = ScriptedUiHost::new(RecordingUiNotifier::default(), |_ctx| {
            panic!("secondary instance must never enter UI message loop");
        });
        let ui_entered = Arc::clone(&host.entered);

        let single_instance = FakeSingleInstancePort::secondary(outcome);
        let notify_calls = Arc::clone(&single_instance.notify_calls);

        let exit_code = run_app_with_single_instance(
            ["--log-level", "debug"],
            RuntimePorts {
                config: config_port,
                sampler_factory: StubSamplerFactory,
                inventory_scanner: StubInventoryScanner,
                ui_host: host,
                clock: SystemClock,
                clipboard: StubClipboard,
                shell: StubShell,
            },
            single_instance,
        );

        assert_eq!(exit_code, 0);
        assert_eq!(notify_calls.load(Ordering::SeqCst), 1);
        assert_eq!(load_calls.load(Ordering::SeqCst), 0);
        assert_eq!(init_logging_calls.load(Ordering::SeqCst), 0);
        assert_eq!(reconcile_calls.load(Ordering::SeqCst), 0);
        assert!(!ui_entered.load(Ordering::SeqCst));
    }
}

#[test]
fn primary_instance_replays_pre_ready_wakeup_forwards_post_ready_and_cleans_up_listener() {
    let initial_cfg = AppConfig {
        locked: true,
        click_through: true,
        ..AppConfig::default()
    };
    let config_port = TrackingConfigPort::new(initial_cfg.clone());
    let single_instance = FakeSingleInstancePort::primary();
    let callback_slot = Arc::clone(&single_instance.callback_slot);
    let listener_dropped = Arc::clone(&single_instance.listener_dropped);
    let primary_dropped = Arc::clone(&single_instance.primary_dropped);

    let notifier = RecordingUiNotifier::default();
    let cb_for_driver = Arc::clone(&callback_slot);
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert!(ctx.initial_config.locked);
        assert!(ctx.initial_config.click_through);

        // Simulate Instance Wakeup arriving before on_ready.
        let trigger = cb_for_driver
            .lock()
            .unwrap()
            .clone()
            .expect("listener must be started before UI message loop");
        trigger();
        assert_eq!(
            ctx.notifier.reveal_calls(),
            0,
            "pre-ready wakeup must wait until on_ready attaches UiNotifier"
        );

        ctx.ready();
        assert_eq!(
            ctx.notifier.reveal_calls(),
            1,
            "pre-ready wakeup must be replayed immediately on on_ready"
        );

        // Simulate post-ready Instance Wakeup.
        trigger();
        assert_eq!(
            ctx.notifier.reveal_calls(),
            2,
            "post-ready wakeup must invoke reveal_compact_view immediately"
        );

        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let exit_code = run_app_with_single_instance(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: config_port,
            sampler_factory: StubSamplerFactory,
            inventory_scanner: StubInventoryScanner,
            ui_host: host,
            clock: SystemClock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
        single_instance,
    );

    assert_eq!(exit_code, 0);
    assert!(
        listener_dropped.load(Ordering::SeqCst),
        "listener guard must be shut down before run_app returns"
    );
    assert!(
        primary_dropped.load(Ordering::SeqCst),
        "primary mutex guard must be dropped before run_app returns"
    );

    // Late trigger after teardown must not panic or invoke reveal_compact_view again.
    if let Some(trigger) = callback_slot.lock().unwrap().as_ref() {
        trigger();
    }
    assert_eq!(notifier.reveal_calls(), 2);
}

#[test]
fn primary_instance_cleans_up_listener_and_mutex_even_on_ui_error() {
    let config_port = TrackingConfigPort::new(AppConfig::default());
    let single_instance = FakeSingleInstancePort::primary();
    let listener_dropped = Arc::clone(&single_instance.listener_dropped);
    let primary_dropped = Arc::clone(&single_instance.primary_dropped);

    let host = ScriptedUiHost::new(RecordingUiNotifier::default(), |_ctx| {
        Err(UiError::WindowInitFailed("headless".into()))
    });

    let exit_code = run_app_with_single_instance(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: config_port,
            sampler_factory: StubSamplerFactory,
            inventory_scanner: StubInventoryScanner,
            ui_host: host,
            clock: SystemClock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
        single_instance,
    );

    assert_eq!(exit_code, 1);
    assert!(listener_dropped.load(Ordering::SeqCst));
    assert!(primary_dropped.load(Ordering::SeqCst));
}

#[test]
fn secondary_retry_gives_up_at_one_second_budget_when_listener_absent() {
    assert_eq!(SECONDARY_WAKEUP_RETRY_TIMEOUT, Duration::from_secs(1));
    assert!(
        SECONDARY_WAKEUP_POLL_INTERVAL >= Duration::from_millis(20)
            && SECONDARY_WAKEUP_POLL_INTERVAL <= Duration::from_millis(50),
        "poll interval should stay in the 20..=50 ms range"
    );

    let origin = Instant::now();
    let elapsed = std::cell::Cell::new(Duration::ZERO);
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();

    let outcome = retry_send_wakeup(
        SECONDARY_WAKEUP_RETRY_TIMEOUT,
        SECONDARY_WAKEUP_POLL_INTERVAL,
        || origin + elapsed.get(),
        |step| {
            sleeps.push(step);
            elapsed.set(elapsed.get() + step);
        },
        || {
            attempts += 1;
            false
        },
    );

    assert_eq!(outcome, WakeupSendOutcome::TimedOut);
    assert_eq!(elapsed.get(), Duration::from_secs(1));
    assert!(
        attempts >= 20,
        "expected repeated polling across the 1 s window, got {attempts}"
    );
    assert!(sleeps.iter().all(|&d| d <= SECONDARY_WAKEUP_POLL_INTERVAL));
}

#[test]
fn secondary_retry_succeeds_when_listener_appears_on_later_attempt() {
    let origin = Instant::now();
    let elapsed = std::cell::Cell::new(Duration::ZERO);
    let mut attempts = 0usize;
    let mut sleep_count = 0usize;

    let outcome = retry_send_wakeup(
        SECONDARY_WAKEUP_RETRY_TIMEOUT,
        Duration::from_millis(25),
        || origin + elapsed.get(),
        |step| {
            sleep_count += 1;
            elapsed.set(elapsed.get() + step);
        },
        || {
            attempts += 1;
            attempts == 5
        },
    );

    assert_eq!(outcome, WakeupSendOutcome::Sent);
    assert_eq!(attempts, 5);
    assert_eq!(sleep_count, 4);
    assert_eq!(elapsed.get(), Duration::from_millis(100));
}

#[test]
fn secondary_retry_succeeds_immediately_without_sleeping_when_listener_is_ready() {
    let origin = Instant::now();
    let mut sleep_called = false;

    let outcome = retry_send_wakeup(
        SECONDARY_WAKEUP_RETRY_TIMEOUT,
        SECONDARY_WAKEUP_POLL_INTERVAL,
        || origin,
        |_step| {
            sleep_called = true;
        },
        || true,
    );

    assert_eq!(outcome, WakeupSendOutcome::Sent);
    assert!(!sleep_called);
}

#[test]
fn production_single_instance_constants_match_spec() {
    assert_eq!(
        SINGLE_INSTANCE_MUTEX_NAME,
        r"Local\DesktopWidgets_SingleInstance"
    );
    assert_eq!(WAKEUP_LISTENER_STACK_SIZE, 64 * 1024);
    assert_eq!(WAKEUP_LISTENER_THREAD_NAME, "instance-wakeup-listener");
}

#[test]
fn mutex_classification_treats_already_exists_and_access_denied_as_secondary() {
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const ERROR_INVALID_PARAMETER: u32 = 87;

    assert_eq!(
        classify_mutex_result(false, ERROR_SUCCESS),
        MutexClassification::PrimaryOwned
    );
    assert_eq!(
        classify_mutex_result(false, ERROR_ALREADY_EXISTS),
        MutexClassification::AlreadyRunningCloseHandle
    );
    assert_eq!(
        classify_mutex_result(true, ERROR_ACCESS_DENIED),
        MutexClassification::AlreadyRunningNoHandle
    );
    assert_eq!(
        classify_mutex_result(true, ERROR_INVALID_PARAMETER),
        MutexClassification::UnexpectedError
    );
}

#[cfg(windows)]
mod win32_listener_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use app::single_instance::{
        SingleInstanceAcquisition, SingleInstancePort, SingleInstancePrimary,
        WAKEUP_LISTENER_THREAD_NAME, WakeupSendOutcome, Win32SingleInstanceConfig,
        Win32SingleInstancePort,
    };

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn unique_config(
        label: &str,
        retry_timeout: Duration,
        poll_interval: Duration,
    ) -> Win32SingleInstanceConfig {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let pid = std::process::id();
        Win32SingleInstanceConfig {
            mutex_name: format!(r"Local\DesktopWidgets_Test_{label}_{pid}_{id}"),
            window_class_name: format!("DesktopWidgets_TestClass_{label}_{pid}_{id}"),
            wakeup_message_name: format!("DesktopWidgets_TestWakeup_{label}_{pid}_{id}"),
            retry_timeout,
            poll_interval,
        }
    }

    #[test]
    fn win32_single_instance_mutex_and_hwnd_message_wakeup_roundtrip() {
        let cfg = unique_config(
            "roundtrip",
            Duration::from_secs(1),
            Duration::from_millis(20),
        );
        let port = Win32SingleInstancePort::new(cfg);

        let primary = match port.acquire() {
            SingleInstanceAcquisition::Primary(guard) => guard,
            SingleInstanceAcquisition::AlreadyRunning => {
                panic!("first acquire on unique mutex must succeed as primary")
            }
        };

        // Second acquire while primary holds the mutex must see AlreadyRunning.
        assert!(matches!(
            port.acquire(),
            SingleInstanceAcquisition::AlreadyRunning
        ));

        let (tx, rx) = mpsc::channel();
        let listener = primary
            .start_listener(Arc::new(move || {
                let thread_name = thread::current().name().map(str::to_owned);
                let _ = tx.send(thread_name);
            }))
            .expect("HWND_MESSAGE listener should start cleanly");

        assert_eq!(port.notify_primary(), WakeupSendOutcome::Sent);

        let observed_thread = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("listener must receive posted wakeup message");
        assert_eq!(
            observed_thread.as_deref(),
            Some(WAKEUP_LISTENER_THREAD_NAME)
        );

        // Shutting down listener posts WM_CLOSE and joins cleanly.
        drop(listener);
        // Dropping primary releases the OS mutex so a fresh acquire succeeds again.
        drop(primary);

        assert!(matches!(
            port.acquire(),
            SingleInstanceAcquisition::Primary(_)
        ));
    }

    #[test]
    fn win32_secondary_retries_until_delayed_listener_comes_up() {
        let cfg = unique_config("delayed", Duration::from_secs(1), Duration::from_millis(20));
        let primary_port = Win32SingleInstancePort::new(cfg.clone());
        let secondary_port = Win32SingleInstancePort::new(cfg);

        let primary = match primary_port.acquire() {
            SingleInstanceAcquisition::Primary(guard) => guard,
            SingleInstanceAcquisition::AlreadyRunning => {
                panic!("expected primary acquisition")
            }
        };

        assert!(matches!(
            secondary_port.acquire(),
            SingleInstanceAcquisition::AlreadyRunning
        ));

        let notifier_thread = thread::spawn(move || secondary_port.notify_primary());

        // Delay listener creation so the secondary must retry FindWindowExW.
        thread::sleep(Duration::from_millis(80));
        let (tx, rx) = mpsc::channel();
        let listener = primary
            .start_listener(Arc::new(move || {
                let _ = tx.send(());
            }))
            .expect("delayed listener should start cleanly");

        let outcome = notifier_thread
            .join()
            .expect("secondary notifier thread panicked");
        assert_eq!(outcome, WakeupSendOutcome::Sent);
        rx.recv_timeout(Duration::from_secs(2))
            .expect("delayed listener must receive wakeup from retrying secondary");

        drop(listener);
        drop(primary);
    }

    #[test]
    fn win32_secondary_times_out_when_listener_is_never_created() {
        let cfg = unique_config(
            "timeout",
            Duration::from_millis(120),
            Duration::from_millis(20),
        );
        let port = Win32SingleInstancePort::new(cfg);

        let _primary = match port.acquire() {
            SingleInstanceAcquisition::Primary(guard) => guard,
            SingleInstanceAcquisition::AlreadyRunning => {
                panic!("expected primary acquisition")
            }
        };

        assert!(matches!(
            port.acquire(),
            SingleInstanceAcquisition::AlreadyRunning
        ));

        let started = Instant::now();
        let outcome = port.notify_primary();
        let elapsed = started.elapsed();

        assert_eq!(outcome, WakeupSendOutcome::TimedOut);
        assert!(
            elapsed >= Duration::from_millis(100),
            "expected retry loop to wait near configured timeout, elapsed={elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "retry loop should not overrun budget, elapsed={elapsed:?}"
        );
    }
}
