use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use app::ports::{
    ClipboardError, ClipboardPort, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::{ConfigError, LogHandle};
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, CpuMetrics, DisplayAnchor, EdgeAnchor,
    HardwareInventory, InventoryState, LogLevel, MetricSnapshot, MetricValue, MetricsSelection,
    OpacityPreset, RefreshInterval, ThemeMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::InventoryError;
use metrics::MetricsInitError;
use tempfile::TempDir;

const CHILD_ENV_KEY: &str = "DESKTOP_WIDGETS_CONFIG_E2E_CHILD";

/// Real `config` crate adapter for Portable Mode E2E tests.
///
/// Delegates `load_or_init`, `save`, and `init_logging` directly to `C-03@v1`
/// (`config::*`) while keeping autostart in-memory so automated tests never
/// mutate the host user's Windows `HKCU\...\Run` registry key.
struct RealPortableConfigPort;

impl SettingsPort for RealPortableConfigPort {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        config::save(config)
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

impl ConfigPort for RealPortableConfigPort {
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

fn run_portable_app<H: UiHost>(args: impl IntoIterator<Item = impl AsRef<str>>, host: H) -> i32 {
    run_app(
        args,
        RuntimePorts {
            config: RealPortableConfigPort,
            sampler_factory: StubSamplerFactory,
            inventory_scanner: StubInventoryScanner,
            ui_host: host,
            clock: SystemClock,
            clipboard: StubClipboard,
            shell: StubShell,
        },
    )
}

#[derive(Clone, Default)]
struct RecordingNotifier {
    notices: Arc<Mutex<Vec<(String, String)>>>,
    exit_requested: Arc<AtomicBool>,
}

impl RecordingNotifier {
    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }
}

impl UiNotifier for RecordingNotifier {
    fn notify_snapshot(&self) {}
    fn notify_inventory(&self) {}
    fn notify_autostart(&self, _status: AutostartStatus) {}

    fn show_tray_notice(&self, title: &str, body: &str) {
        self.notices
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
    }

    fn reveal_compact_view(&self) {}

    fn request_exit(&self) {
        self.exit_requested.store(true, Ordering::SeqCst);
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct StubSampler;

impl MetricsSampling for StubSampler {
    fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: 5.0,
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

struct StubSamplerFactory;

impl MetricsSamplerFactory for StubSamplerFactory {
    type Sampler = StubSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(StubSampler)
    }
}

struct UiLoopContext<'a> {
    initial_config: AppConfig,
    notifier: RecordingNotifier,
    on_ready: Option<Box<dyn FnOnce(RecordingNotifier) + 'a>>,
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
    notifier: RecordingNotifier,
    driver: F,
}

impl<F> ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    fn new(notifier: RecordingNotifier, driver: F) -> Self {
        Self { notifier, driver }
    }
}

impl<F> UiHost for ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    type Notifier = RecordingNotifier;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        _snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        _inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        let mut ctx = UiLoopContext {
            initial_config,
            notifier: self.notifier,
            on_ready: Some(Box::new(on_ready)),
            on_event: Box::new(on_event),
        };
        (self.driver)(&mut ctx)
    }
}

fn expected_persisted_config() -> AppConfig {
    AppConfig {
        refresh_interval: RefreshInterval::TwoSec,
        selection: MetricsSelection {
            gpu_id: Some("gpu-rtx-0".to_owned()),
            nic_id: Some("nic-wifi-0".to_owned()),
        },
        locked: true,
        theme: ThemeMode::Dark,
        opacity: OpacityPreset::Alpha70,
        display_anchor: Some(DisplayAnchor {
            monitor_device_path: r"\\?\DISPLAY#TEST#1".to_owned(),
            is_primary: true,
            offset_x_dip: 48.0,
            offset_y_dip: 24.0,
            anchor: EdgeAnchor::TopRight,
        }),
        ..AppConfig::default()
    }
}

fn run_child_in_portable_dir(temp_dir: &TempDir, child_test_name: &str) {
    let self_exe = std::env::current_exe().expect("resolve current test exe");
    let copied_exe = temp_dir.path().join("config_e2e_child.exe");
    if !copied_exe.exists() {
        fs::copy(&self_exe, &copied_exe).expect("copy test binary into portable temp dir");
    }

    let output = Command::new(&copied_exe)
        .args(["--exact", child_test_name, "--ignored", "--nocapture"])
        .env(CHILD_ENV_KEY, "1")
        .current_dir(temp_dir.path())
        .output()
        .expect("spawn portable e2e child test");

    assert!(
        output.status.success(),
        "portable child test '{child_test_name}' failed ({:?})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn e2e_portable_config_persists_latest_changes_and_reloads_on_restart() {
    let temp_dir = TempDir::new().expect("create portable temp dir");
    fs::write(temp_dir.path().join("portable"), b"").expect("create portable marker");

    // Launch 1: initialize defaults, apply multiple rapid ConfigChanged updates, exit cleanly.
    run_child_in_portable_dir(&temp_dir, "child_portable_write_and_exit");

    assert!(
        temp_dir.path().join("config.toml").is_file(),
        "portable config.toml must be written in temp dir"
    );

    // Launch 2: reload persisted config.toml from the same portable directory.
    run_child_in_portable_dir(&temp_dir, "child_portable_reload_and_verify");
}

#[test]
#[ignore = "invoked by parent e2e test in portable temp dir"]
fn child_portable_write_and_exit() {
    if std::env::var_os(CHILD_ENV_KEY).is_none() {
        return;
    }

    let notifier = RecordingNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.initial_config, AppConfig::default());
        ctx.ready();
        assert!(ctx.notifier.notices().is_empty());

        // Emit consecutive config updates; settings worker must persist the latest before exit.
        let intermediate = AppConfig {
            opacity: OpacityPreset::Alpha30,
            ..AppConfig::default()
        };
        ctx.emit(UiEvent::ConfigChanged(intermediate));

        ctx.emit(UiEvent::ConfigChanged(expected_persisted_config()));
        ctx.emit(UiEvent::ExitRequested);
        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        Ok(())
    });

    let code = run_portable_app(["--log-level", "info"], host);
    assert_eq!(code, 0);
    assert!(notifier.notices().is_empty());
}

#[test]
#[ignore = "invoked by parent e2e test in portable temp dir"]
fn child_portable_reload_and_verify() {
    if std::env::var_os(CHILD_ENV_KEY).is_none() {
        return;
    }

    let notifier = RecordingNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.initial_config, expected_persisted_config());
        ctx.ready();
        assert!(ctx.notifier.notices().is_empty());
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_portable_app(["--log-level", "info"], host);
    assert_eq!(code, 0);
    assert!(notifier.notices().is_empty());
}

#[test]
fn e2e_portable_corrupt_config_backs_up_notifies_and_persists_changes() {
    let temp_dir = TempDir::new().expect("create portable temp dir");
    fs::write(temp_dir.path().join("portable"), b"").expect("create portable marker");
    let corrupt_contents = "this is not valid toml = = = [";
    fs::write(temp_dir.path().join("config.toml"), corrupt_contents)
        .expect("seed corrupt config.toml");

    run_child_in_portable_dir(&temp_dir, "child_portable_corrupt_recovery");

    let bak = fs::read_to_string(temp_dir.path().join("config.toml.bak"))
        .expect("corrupt config.toml must be backed up to config.toml.bak");
    assert_eq!(bak, corrupt_contents);

    let saved = fs::read_to_string(temp_dir.path().join("config.toml"))
        .expect("updated config.toml must exist");
    assert!(
        saved.contains("theme = \"light\""),
        "user change after recovery must persist; got:\n{saved}"
    );
}

#[test]
#[ignore = "invoked by parent e2e test in portable temp dir"]
fn child_portable_corrupt_recovery() {
    if std::env::var_os(CHILD_ENV_KEY).is_none() {
        return;
    }

    let notifier = RecordingNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.initial_config, AppConfig::default());
        assert!(
            ctx.notifier.notices().is_empty(),
            "startup warning notice must not fire before on_ready"
        );
        ctx.ready();

        let notices = ctx.notifier.notices();
        assert_eq!(notices.len(), 1, "expected one CorruptBackedUp notice");
        assert!(
            notices[0].1.contains("config.toml.bak"),
            "notice should mention backup path: {:?}",
            notices[0]
        );

        let updated = AppConfig {
            theme: ThemeMode::Light,
            ..AppConfig::default()
        };
        ctx.emit(UiEvent::ConfigChanged(updated));
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_portable_app(["--log-level", "warn"], host);
    assert_eq!(code, 0);
}

#[test]
fn e2e_portable_schema_too_new_notifies_and_drag_counts_as_active_save() {
    let temp_dir = TempDir::new().expect("create portable temp dir");
    fs::write(temp_dir.path().join("portable"), b"").expect("create portable marker");
    let newer_contents = "schema_version = 99\nlocked = true\n";
    fs::write(temp_dir.path().join("config.toml"), newer_contents)
        .expect("seed schema-too-new config.toml");

    run_child_in_portable_dir(&temp_dir, "child_portable_schema_too_new_drag_save");

    let bak = fs::read_to_string(temp_dir.path().join("config.toml.bak"))
        .expect("active save under SchemaTooNew must back up original config.toml.bak");
    assert_eq!(bak, newer_contents);

    let saved = fs::read_to_string(temp_dir.path().join("config.toml"))
        .expect("active save must write v1 config.toml");
    assert!(
        saved.contains("schema_version = 1"),
        "expected v1 schema_version after active save, got:\n{saved}"
    );
    assert!(
        saved.contains("offset_x_dip = 120.0") && saved.contains("anchor = \"top_left\""),
        "dragged DisplayAnchor must be persisted, got:\n{saved}"
    );
}

#[test]
#[ignore = "invoked by parent e2e test in portable temp dir"]
fn child_portable_schema_too_new_drag_save() {
    if std::env::var_os(CHILD_ENV_KEY).is_none() {
        return;
    }

    let cwd = std::env::current_dir().expect("resolve portable cwd");
    let notifier = RecordingNotifier::default();
    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.initial_config, AppConfig::default());
        ctx.ready();

        let notices = ctx.notifier.notices();
        assert_eq!(notices.len(), 1, "expected one SchemaTooNew startup notice");
        assert!(
            notices[0].1.contains("99"),
            "notice should mention found schema version 99: {:?}",
            notices[0]
        );
        assert!(
            !cwd.join("config.toml.bak").exists(),
            "SchemaTooNew must not overwrite or back up config.toml until user changes something"
        );

        // Simulate user dragging the Compact View (DisplayAnchor update only).
        let dragged = AppConfig {
            display_anchor: Some(DisplayAnchor {
                monitor_device_path: r"\\?\DISPLAY#PRIMARY#0".to_owned(),
                is_primary: true,
                offset_x_dip: 120.0,
                offset_y_dip: 64.0,
                anchor: EdgeAnchor::TopLeft,
            }),
            ..AppConfig::default()
        };
        ctx.emit(UiEvent::ConfigChanged(dragged));
        ctx.emit(UiEvent::ExitRequested);
        Ok(())
    });

    let code = run_portable_app(["--log-level", "warn"], host);
    assert_eq!(code, 0);
}
