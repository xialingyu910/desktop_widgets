use std::any::Any;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use app::panic_hook::{
    PANIC_EXIT_CODE, PanicReport, build_panic_report, extract_panic_payload, format_panic_log_line,
    handle_panic_report, has_tray_cleanup_handle, install, redact_sensitive_text,
};
use app::ports::{
    ClipboardError, ClipboardPort, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::{ConfigError, LogHandle};
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, HardwareInventory, InventoryState, LogLevel,
    MetricSnapshot, MetricValue, MetricsSelection, StorageMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;
use tempfile::TempDir;

#[test]
fn redacts_windows_user_profile_paths_guids_and_mac_addresses() {
    let raw = r"failed reading C:\Users\SecretAlice\AppData\Local\file.txt for adapter {A1B2C3D4-E5F6-7890-ABCD-EF1234567890} mac 00:1A:2B:3C:4D:5E and 00-1a-2b-3c-4d-5f";
    let redacted = redact_sensitive_text(raw);

    assert!(
        redacted.contains(r"%USERPROFILE%\AppData\Local\file.txt"),
        "expected redacted user profile path, got: {redacted}"
    );
    assert!(
        redacted.contains("{[REDACTED-GUID]}"),
        "expected redacted GUID, got: {redacted}"
    );
    assert!(
        redacted.contains("mac [REDACTED-MAC] and [REDACTED-MAC]"),
        "expected redacted colon and hyphen MACs, got: {redacted}"
    );
    assert!(!redacted.contains("SecretAlice"));
    assert!(!redacted.contains("A1B2C3D4-E5F6-7890-ABCD-EF1234567890"));
    assert!(!redacted.contains("00:1A:2B:3C:4D:5E"));
    assert!(!redacted.contains("00-1a-2b-3c-4d-5f"));
}

#[test]
fn redacts_variant_user_profile_path_forms_and_preserves_non_user_paths() {
    assert_eq!(
        redact_sensitive_text("D:/users/Bob/work/main.rs"),
        "%USERPROFILE%/work/main.rs"
    );
    assert_eq!(
        redact_sensitive_text(r"C:\\Users\\Carol\\docs\\a.toml"),
        r"%USERPROFILE%\\docs\\a.toml"
    );
    assert_eq!(
        redact_sensitive_text(r"\\?\C:\Users\Dave\cfg.toml"),
        r"%USERPROFILE%\cfg.toml"
    );
    assert_eq!(
        redact_sensitive_text(r"C:\Users\John Doe\Desktop\x.rs"),
        r"%USERPROFILE%\Desktop\x.rs"
    );
    assert_eq!(
        redact_sensitive_text(r"home=C:\Users\Alice"),
        "home=%USERPROFILE%"
    );
    assert_eq!(
        redact_sensitive_text(r"C:\Users\测试用户\Desktop\file.rs"),
        r"%USERPROFILE%\Desktop\file.rs"
    );
    assert_eq!(
        redact_sensitive_text(r"D:\Dev\desktop_widgets\crates\app\src\main.rs"),
        r"D:\Dev\desktop_widgets\crates\app\src\main.rs"
    );
}

#[test]
fn does_not_falsely_redact_embedded_hex_or_overlong_mac_sequences() {
    let overlong_guid = "ffA1B2C3D4-E5F6-7890-ABCD-EF1234567890";
    assert_eq!(redact_sensitive_text(overlong_guid), overlong_guid);

    let seven_octet = "00:11:22:33:44:55:66";
    assert_eq!(redact_sensitive_text(seven_octet), seven_octet);

    let mixed_delim = "00:11-22:33-44:55";
    assert_eq!(redact_sensitive_text(mixed_delim), mixed_delim);
}

#[test]
fn extracts_str_string_and_unknown_panic_payloads() {
    let str_payload: Box<dyn Any + Send> = Box::new("static panic message");
    assert_eq!(
        extract_panic_payload(str_payload.as_ref()),
        "static panic message"
    );

    let string_payload: Box<dyn Any + Send> = Box::new(String::from("owned panic message"));
    assert_eq!(
        extract_panic_payload(string_payload.as_ref()),
        "owned panic message"
    );

    let int_payload: Box<dyn Any + Send> = Box::new(42_i32);
    assert_eq!(
        extract_panic_payload(int_payload.as_ref()),
        "<non-string panic payload>"
    );
}

#[test]
fn builds_and_formats_redacted_panic_report_for_message_location_and_thread_name() {
    let report = build_panic_report(
        Some(r"worker-C:\Users\Alice\id-11111111-2222-3333-4444-555555555555"),
        Some((
            r"C:\Users\Alice\repo\crates\app\src\metrics_worker.rs",
            88,
            13,
        )),
        "boom on adapter aa:bb:cc:dd:ee:ff",
    );

    assert_eq!(
        report,
        PanicReport {
            thread_name: r"worker-%USERPROFILE%\id-[REDACTED-GUID]".to_owned(),
            location: r"%USERPROFILE%\repo\crates\app\src\metrics_worker.rs:88:13".to_owned(),
            message: "boom on adapter [REDACTED-MAC]".to_owned(),
        }
    );

    let line = format_panic_log_line(&report);
    assert!(line.contains("worker-%USERPROFILE%\\id-[REDACTED-GUID]"));
    assert!(line.contains(r"%USERPROFILE%\repo\crates\app\src\metrics_worker.rs:88:13"));
    assert!(line.contains("boom on adapter [REDACTED-MAC]"));
    assert!(!line.contains("Alice"));
    assert!(!line.contains("aa:bb:cc:dd:ee:ff"));

    let unknown = build_panic_report(None, None, "plain panic");
    assert_eq!(unknown.thread_name, "<unnamed>");
    assert_eq!(unknown.location, "<unknown>");
    assert_eq!(unknown.message, "plain panic");
}

#[test]
fn panic_handler_pre_on_ready_skips_tray_cleanup_and_exits_101() {
    let report = build_panic_report(
        Some("main"),
        Some((r"C:\Users\Alice\src\main.rs", 12, 5)),
        "startup failure",
    );

    let events: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let exit_code: Mutex<Option<i32>> = Mutex::new(None);

    handle_panic_report(
        &report,
        |line| {
            assert!(line.contains("%USERPROFILE%\\src\\main.rs:12:5"));
            assert!(!line.contains("Alice"));
            events.lock().unwrap().push("log_and_flush".to_owned());
        },
        None::<fn()>,
        |code| {
            *exit_code.lock().unwrap() = Some(code);
            events.lock().unwrap().push(format!("exit:{code}"));
        },
    );

    assert_eq!(PANIC_EXIT_CODE, 101);
    assert_eq!(*exit_code.lock().unwrap(), Some(101));
    assert_eq!(*events.lock().unwrap(), vec!["log_and_flush", "exit:101"]);
}

#[test]
fn panic_handler_post_on_ready_logs_cleans_tray_and_exits_101_in_order() {
    let report = build_panic_report(
        Some("metrics-worker"),
        Some(("crates/app/src/metrics_worker.rs", 99, 1)),
        "counter overflow",
    );

    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log_events = Arc::clone(&events);
    let tray_events = Arc::clone(&events);
    let exit_events = Arc::clone(&events);

    handle_panic_report(
        &report,
        move |line| {
            assert!(line.contains("metrics-worker"));
            assert!(line.contains("crates/app/src/metrics_worker.rs:99:1"));
            assert!(line.contains("counter overflow"));
            log_events.lock().unwrap().push("log_and_flush".to_owned());
        },
        Some(move || {
            tray_events.lock().unwrap().push("cleanup_tray".to_owned());
        }),
        move |code| {
            exit_events.lock().unwrap().push(format!("exit:{code}"));
        },
    );

    assert_eq!(
        *events.lock().unwrap(),
        vec!["log_and_flush", "cleanup_tray", "exit:101"]
    );
}

#[test]
fn workspace_release_profile_keeps_panic_unwind_to_avoid_wer_dialog() {
    let root_cargo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/app should live two levels below workspace root")
        .join("Cargo.toml");
    let raw = fs::read_to_string(&root_cargo)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", root_cargo.display()));
    let doc: toml::Value = raw.parse().expect("parse root Cargo.toml");

    let panic_strategy = doc
        .get("profile")
        .and_then(|p| p.get("release"))
        .and_then(|r| r.get("panic"))
        .and_then(toml::Value::as_str);

    assert_eq!(
        panic_strategy,
        Some("unwind"),
        "[profile.release] must explicitly keep panic = \"unwind\" (never \"abort\")"
    );
}

struct DummyConfigPort;

impl SettingsPort for DummyConfigPort {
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

impl ConfigPort for DummyConfigPort {
    type LogGuard = ();

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        Ok(ConfigLoadOutcome {
            config: AppConfig::default(),
            storage_mode: StorageMode::Standard,
            warning: None,
        })
    }

    fn init_logging(
        &self,
        _cli_override: Option<LogLevel>,
        _config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        Ok(())
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn logs_dir(&self) -> PathBuf {
        PathBuf::from("test-logs")
    }
}

struct DummySampler;

impl MetricsSampling for DummySampler {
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

struct DummySamplerFactory;

impl MetricsSamplerFactory for DummySamplerFactory {
    type Sampler = DummySampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(DummySampler)
    }
}

struct DummyInventoryScanner;

impl InventoryScanning for DummyInventoryScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        Ok(HardwareInventory::default())
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        current.clone()
    }
}

struct DummyClipboard;

impl ClipboardPort for DummyClipboard {
    fn try_write_unicode_text(&self, _text: &str) -> Result<(), ClipboardError> {
        Ok(())
    }
}

struct DummyShell;

impl ShellPort for DummyShell {
    fn open_directory(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct PanicTrackingNotifier {
    registered_for_panic: Arc<AtomicBool>,
}

impl UiNotifier for PanicTrackingNotifier {
    fn notify_snapshot(&self) {}
    fn notify_inventory(&self) {}
    fn notify_autostart(&self, _status: AutostartStatus) {}
    fn show_tray_notice(&self, _title: &str, _body: &str) {}
    fn reveal_compact_view(&self) {}
    fn request_exit(&self) {}
    fn cleanup_tray_best_effort(&self) {}

    fn register_for_panic_tray_cleanup(&self) {
        self.registered_for_panic.store(true, Ordering::SeqCst);
    }
}

struct ReadyOrFailUiHost {
    notifier: PanicTrackingNotifier,
    call_on_ready: bool,
}

impl UiHost for ReadyOrFailUiHost {
    type Notifier = PanicTrackingNotifier;

    fn run_message_loop(
        self,
        _initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        _snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        _inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        mut on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        if self.call_on_ready {
            on_ready(self.notifier);
            on_event(UiEvent::ExitRequested);
            Ok(())
        } else {
            Err(UiError::WindowInitFailed("pre-ready failure".into()))
        }
    }
}

#[test]
fn runtime_registers_panic_tray_cleanup_handle_only_after_on_ready() {
    let notifier_early = PanicTrackingNotifier::default();
    let code_early = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: DummyConfigPort,
            sampler_factory: DummySamplerFactory,
            inventory_scanner: DummyInventoryScanner,
            ui_host: ReadyOrFailUiHost {
                notifier: notifier_early.clone(),
                call_on_ready: false,
            },
            clock: SystemClock,
            clipboard: DummyClipboard,
            shell: DummyShell,
        },
    );
    assert_eq!(code_early, 1);
    assert!(
        !notifier_early.registered_for_panic.load(Ordering::SeqCst),
        "must not register panic tray cleanup handle before on_ready"
    );

    let notifier_ready = PanicTrackingNotifier::default();
    let code_ready = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: DummyConfigPort,
            sampler_factory: DummySamplerFactory,
            inventory_scanner: DummyInventoryScanner,
            ui_host: ReadyOrFailUiHost {
                notifier: notifier_ready.clone(),
                call_on_ready: true,
            },
            clock: SystemClock,
            clipboard: DummyClipboard,
            shell: DummyShell,
        },
    );
    assert_eq!(code_ready, 0);
    assert!(
        notifier_ready.registered_for_panic.load(Ordering::SeqCst),
        "on_ready must register wakeup handle for panic tray cleanup"
    );
}

const CHILD_ENV_VAR: &str = "DESKTOP_WIDGETS_PANIC_HOOK_SUBPROCESS";

fn read_all_logs(logs_dir: &Path) -> String {
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return String::new();
    };
    let mut combined = String::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("log")
            && let Ok(text) = fs::read_to_string(&path)
        {
            combined.push_str(&text);
        }
    }
    combined
}

fn run_child_panic_case(child_test_name: &str) -> (i32, String) {
    let temp_dir = TempDir::new().expect("create portable temp dir");
    fs::write(temp_dir.path().join("portable"), b"").expect("write portable marker");

    let current_exe = std::env::current_exe().expect("resolve current test executable");
    let child_exe = temp_dir.path().join("panic_hook_child.exe");
    fs::copy(&current_exe, &child_exe).expect("copy test binary into portable temp dir");

    let mut child = Command::new(&child_exe)
        .arg("--exact")
        .arg(child_test_name)
        .arg("--ignored")
        .env(CHILD_ENV_VAR, "1")
        .current_dir(temp_dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child panic test process");

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child process") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child panic test '{child_test_name}' timed out (possible deadlock)");
        }
        thread::sleep(Duration::from_millis(25));
    };

    let logs = read_all_logs(&temp_dir.path().join("logs"));
    let exit_code = status
        .code()
        .unwrap_or_else(|| panic!("child exited without code: {status:?}; logs:\n{logs}"));
    (exit_code, logs)
}

#[test]
fn worker_thread_panic_logs_redacted_context_and_exits_101() {
    let (exit_code, logs) =
        run_child_panic_case("child_worker_thread_panic_after_install_and_logging");

    assert_eq!(
        exit_code, PANIC_EXIT_CODE,
        "expected worker panic to exit 101; logs:\n{logs}"
    );
    assert!(
        logs.contains(r"fatal panic on thread 'metrics-worker-%USERPROFILE%\tail'"),
        "expected redacted worker thread name in log:\n{logs}"
    );
    assert!(
        logs.contains("panic_hook.rs:"),
        "expected source location in log:\n{logs}"
    );
    assert!(
        logs.contains(
            r"worker crash at %USERPROFILE%\state.bin guid [REDACTED-GUID] mac [REDACTED-MAC]"
        ),
        "expected redacted panic message in log:\n{logs}"
    );
    assert!(!logs.contains("SecretAlice"), "leaked username:\n{logs}");
    assert!(!logs.contains("SecretBob"), "leaked username:\n{logs}");
    assert!(
        !logs.contains("12345678-9abc-def0-1234-56789abcdef0"),
        "leaked GUID:\n{logs}"
    );
    assert!(!logs.contains("AA:BB:CC:DD:EE:FF"), "leaked MAC:\n{logs}");
}

#[test]
#[ignore = "subprocess helper invoked by worker_thread_panic_logs_redacted_context_and_exits_101"]
fn child_worker_thread_panic_after_install_and_logging() {
    if std::env::var_os(CHILD_ENV_VAR).is_none() {
        return;
    }

    install();
    let outcome = config::load_or_init().expect("portable load_or_init");
    let _log_guard =
        config::init_logging(Some(LogLevel::Warn), &outcome.config).expect("portable init_logging");

    let handle = thread::Builder::new()
        .name(r"metrics-worker-C:\Users\SecretBob\tail".to_owned())
        .spawn(|| {
            panic!(
                r"worker crash at C:\Users\SecretAlice\state.bin guid 12345678-9abc-def0-1234-56789abcdef0 mac AA:BB:CC:DD:EE:FF"
            );
        })
        .expect("spawn panicking worker thread");

    let _ = handle.join();
}

struct PortableLoggingOnlyConfigPort;

impl SettingsPort for PortableLoggingOnlyConfigPort {
    fn save(&self, _config: &AppConfig) -> Result<(), ConfigError> {
        Ok(())
    }

    fn sync_autostart(&self, _enabled: bool) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }
}

impl ConfigPort for PortableLoggingOnlyConfigPort {
    type LogGuard = LogHandle;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        config::load_or_init()
    }

    fn init_logging(
        &self,
        cli_override: Option<LogLevel>,
        config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        config::init_logging(cli_override, config)
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn logs_dir(&self) -> PathBuf {
        config::logs_dir()
    }
}

struct PreReadyPanickingUiHost;

impl UiHost for PreReadyPanickingUiHost {
    type Notifier = PanicTrackingNotifier;

    fn run_message_loop(
        self,
        _initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        _snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        _inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        _on_ready: impl FnOnce(Self::Notifier),
        _on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        assert!(
            !has_tray_cleanup_handle(),
            "OnceLock tray cleanup handle must be empty before on_ready"
        );
        panic!(
            r"pre-ready boom C:\Users\SecretPreReady\init.dat aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee 11-22-33-44-55-66"
        );
    }
}

#[test]
fn pre_on_ready_panic_skips_tray_cleanup_and_exits_silently_with_101() {
    let (exit_code, logs) = run_child_panic_case("child_pre_on_ready_panic_in_run_app");

    assert_eq!(
        exit_code, PANIC_EXIT_CODE,
        "expected pre-on_ready panic to exit 101; logs:\n{logs}"
    );
    assert!(
        logs.contains("fatal panic on thread 'child_pre_on_ready_panic_in_run_app'"),
        "expected thread name in log:\n{logs}"
    );
    assert!(
        logs.contains("panic_hook.rs:"),
        "expected source location in log:\n{logs}"
    );
    assert!(
        logs.contains(r"pre-ready boom %USERPROFILE%\init.dat [REDACTED-GUID] [REDACTED-MAC]"),
        "expected redacted pre-ready panic message in log:\n{logs}"
    );
    assert!(!logs.contains("SecretPreReady"), "leaked username:\n{logs}");
    assert!(
        !logs.contains("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
        "leaked GUID:\n{logs}"
    );
    assert!(!logs.contains("11-22-33-44-55-66"), "leaked MAC:\n{logs}");
}

#[test]
#[ignore = "subprocess helper invoked by pre_on_ready_panic_skips_tray_cleanup_and_exits_silently_with_101"]
fn child_pre_on_ready_panic_in_run_app() {
    if std::env::var_os(CHILD_ENV_VAR).is_none() {
        return;
    }

    install();
    let _ = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: PortableLoggingOnlyConfigPort,
            sampler_factory: DummySamplerFactory,
            inventory_scanner: DummyInventoryScanner,
            ui_host: PreReadyPanickingUiHost,
            clock: SystemClock,
            clipboard: DummyClipboard,
            shell: DummyShell,
        },
    );
}

#[test]
fn concurrent_worker_panics_exit_101_without_deadlocking() {
    let (exit_code, logs) = run_child_panic_case("child_concurrent_worker_panics");

    assert_eq!(
        exit_code, PANIC_EXIT_CODE,
        "expected concurrent panics to exit 101; logs:\n{logs}"
    );
    assert_eq!(
        logs.matches("fatal panic on thread 'worker-").count(),
        1,
        "expected exactly one primary panic log entry under concurrent panics; logs:\n{logs}"
    );
    assert!(
        logs.contains("concurrent boom"),
        "expected panic payload in log:\n{logs}"
    );
}

#[test]
#[ignore = "subprocess helper invoked by concurrent_worker_panics_exit_101_without_deadlocking"]
fn child_concurrent_worker_panics() {
    if std::env::var_os(CHILD_ENV_VAR).is_none() {
        return;
    }

    install();
    let outcome = config::load_or_init().expect("portable load_or_init");
    let _log_guard =
        config::init_logging(Some(LogLevel::Warn), &outcome.config).expect("portable init_logging");

    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);

    let t1 = thread::Builder::new()
        .name("worker-alpha".to_owned())
        .spawn(move || {
            b1.wait();
            panic!("concurrent boom alpha");
        })
        .expect("spawn worker-alpha");

    let t2 = thread::Builder::new()
        .name("worker-beta".to_owned())
        .spawn(move || {
            b2.wait();
            panic!("concurrent boom beta");
        })
        .expect("spawn worker-beta");

    let _ = t1.join();
    let _ = t2.join();
}

#[test]
fn panic_before_logging_init_exits_silently_with_101() {
    let (exit_code, logs) = run_child_panic_case("child_panic_before_logging_init");
    assert_eq!(exit_code, PANIC_EXIT_CODE);
    assert!(
        logs.is_empty(),
        "no log file should exist when panic happens before init_logging; got:\n{logs}"
    );
}

#[test]
#[ignore = "subprocess helper invoked by panic_before_logging_init_exits_silently_with_101"]
fn child_panic_before_logging_init() {
    if std::env::var_os(CHILD_ENV_VAR).is_none() {
        return;
    }

    install();
    assert!(!has_tray_cleanup_handle());
    panic!("early panic before init_logging");
}
