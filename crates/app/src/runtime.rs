use std::sync::{Arc, Mutex};

use contracts::{AppConfig, AutostartStatus, ConfigWarning, InventoryState, UiEvent};
use inventory::InventoryScanner;

use crate::actions::{copy_inventory_summary, open_logs_dir, reset_position_to_primary};
use crate::cli::{CliOptions, parse_cli_args};
use crate::inventory_worker::InventoryWorkerHandle;
use crate::metrics_worker::MetricsWorkerHandle;
use crate::ports::{
    ClipboardPort, Clock, ConfigPort, InventoryScanning, MetricsSamplerFactory, RealClipboardPort,
    RealConfigPort, RealDesktopUiHost, RealMetricsSamplerFactory, RealShellPort, ShellPort,
    SystemClock, UiHost, UiNotifier,
};
use crate::settings_worker::{SETTINGS_SHUTDOWN_TIMEOUT, SettingsWorkerHandle};
use crate::single_instance::{
    NoopSingleInstancePort, SingleInstanceAcquisition, SingleInstancePort, SingleInstancePrimary,
    WakeupRelay, Win32SingleInstancePort,
};
use crate::slot::OverwriteSlot;

/// Info log line emitted in `on_ready` right after the first frame is presented
/// (used by cold-start first-frame latency verification).
pub const ON_READY_LOG_MARKER: &str = "desktop UI ready (first frame presented)";

const CONFIG_LOAD_FAILED_TITLE: &str = "配置加载失败";
const CONFIG_LOAD_FAILED_BODY: &str = "无法加载配置文件，已使用默认配置继续运行。";

/// Injectable runtime dependencies for [`run_app`].
pub struct RuntimePorts<P, F, I, H, C, B, S> {
    pub config: P,
    pub sampler_factory: F,
    pub inventory_scanner: I,
    pub ui_host: H,
    pub clock: C,
    pub clipboard: B,
    pub shell: S,
}

/// Deferred tray notice queued during startup before the UI host is ready.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupNotice {
    pub title: String,
    pub body: String,
}

fn notice_for_config_warning(warning: &ConfigWarning) -> StartupNotice {
    match warning {
        ConfigWarning::CorruptBackedUp { backup_path } => {
            let body = if backup_path.is_empty() {
                "配置文件已损坏，已使用默认配置继续运行。".to_owned()
            } else {
                format!("配置文件已损坏，已备份至 {backup_path} 并使用默认配置继续运行。")
            };
            StartupNotice {
                title: "配置文件已重置".to_owned(),
                body,
            }
        }
        ConfigWarning::SchemaTooNew { found_version } => StartupNotice {
            title: "配置文件版本较新".to_owned(),
            body: format!(
                "配置文件版本（v{found_version}）高于当前程序支持版本，已暂用默认配置运行；保存修改时将先备份原文件。"
            ),
        },
        ConfigWarning::PortableReadOnly => StartupNotice {
            title: "便携目录只读".to_owned(),
            body: "当前便携模式目录不可写，本次会话的设置更改将不会保存到磁盘。".to_owned(),
        },
    }
}

/// Output of the pre-UI startup sequence.
pub struct BootstrapState<L> {
    pub config: AppConfig,
    pub autostart: AutostartStatus,
    pub log_guard: Option<L>,
    pub startup_notices: Vec<StartupNotice>,
}

/// Executes the startup sequence prior to entering the UI message loop:
/// `load_or_init` -> `init_logging` -> deferred warning flush ->
/// `reconcile_autostart_on_startup` (with `query_autostart` -> `Disabled` fallback).
pub fn bootstrap<P: ConfigPort>(cli: &CliOptions, config_port: &P) -> BootstrapState<P::LogGuard> {
    let mut deferred_warnings = cli.warnings.clone();
    let mut startup_notices = Vec::new();

    let config = match config_port.load_or_init() {
        Ok(outcome) => {
            if let Some(warning) = outcome.warning {
                deferred_warnings.push(format!("config loaded with warning: {warning:?}"));
                startup_notices.push(notice_for_config_warning(&warning));
            }
            outcome.config
        }
        Err(err) => {
            deferred_warnings.push(format!(
                "failed to load or initialize config ({err}); continuing with default config"
            ));
            startup_notices.push(StartupNotice {
                title: CONFIG_LOAD_FAILED_TITLE.to_owned(),
                body: CONFIG_LOAD_FAILED_BODY.to_owned(),
            });
            AppConfig::default()
        }
    };

    let log_guard = config_port.init_logging(cli.log_level, &config).ok();

    for warning in deferred_warnings {
        log::warn!("{warning}");
    }

    let autostart = match config_port.reconcile_autostart_on_startup() {
        Ok(status) => status,
        Err(reconcile_err) => {
            log::warn!("failed to reconcile autostart on startup: {reconcile_err}");
            match config_port.query_autostart() {
                Ok(status) => status,
                Err(query_err) => {
                    log::warn!(
                        "failed to query autostart after reconcile failure ({query_err}); defaulting to Disabled"
                    );
                    AutostartStatus::Disabled
                }
            }
        }
    };

    BootstrapState {
        config,
        autostart,
        log_guard,
        startup_notices,
    }
}

struct RuntimeShared<U> {
    config: AppConfig,
    wakeup: Option<U>,
    metrics_worker: Option<MetricsWorkerHandle>,
    inventory_worker: Option<InventoryWorkerHandle>,
    settings_worker: Option<SettingsWorkerHandle>,
}

impl<U> RuntimeShared<U> {
    fn new(config: AppConfig) -> Self {
        Self {
            config,
            wakeup: None,
            metrics_worker: None,
            inventory_worker: None,
            settings_worker: None,
        }
    }
}

fn stop_workers<U>(shared: &Mutex<RuntimeShared<U>>) {
    let (metrics_worker, inventory_worker, settings_worker) = {
        let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
        (
            guard.metrics_worker.take(),
            guard.inventory_worker.take(),
            guard.settings_worker.take(),
        )
    };
    if let Some(mut inventory) = inventory_worker {
        // Signals stop without joining (ADR-0001: a hung WMI call cannot be cancelled).
        inventory.stop();
    }
    if let Some(mut worker) = metrics_worker {
        worker.stop();
    }
    if let Some(mut settings) = settings_worker {
        let _ = settings.shutdown(SETTINGS_SHUTDOWN_TIMEOUT);
    }
}

fn handle_config_changed<U>(shared: &Mutex<RuntimeShared<U>>, new_cfg: AppConfig) {
    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    let interval_changed = new_cfg.refresh_interval != guard.config.refresh_interval;
    let selection_changed = new_cfg.selection != guard.config.selection;
    guard.config = new_cfg.clone();

    if let Some(metrics_worker) = guard.metrics_worker.as_ref() {
        if selection_changed {
            metrics_worker.update_selection(new_cfg.selection.clone());
        }
        if interval_changed {
            metrics_worker.set_interval(new_cfg.refresh_interval);
        }
    }

    if let Some(settings_worker) = guard.settings_worker.as_ref() {
        settings_worker.save_config(new_cfg);
    } else {
        log::warn!("received ConfigChanged before settings worker was ready; dropping save");
    }
}

fn handle_toggle_autostart<U>(shared: &Mutex<RuntimeShared<U>>, enabled: bool) {
    let guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(settings_worker) = guard.settings_worker.as_ref() {
        settings_worker.toggle_autostart(enabled);
    } else {
        log::warn!("received ToggleAutostart before settings worker was ready; ignoring");
    }
}

fn handle_request_inventory_refresh<U>(shared: &Mutex<RuntimeShared<U>>) {
    let guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(inventory_worker) = guard.inventory_worker.as_ref() {
        inventory_worker.request_full_scan();
    } else {
        log::warn!("received RequestInventoryRefresh before inventory worker was ready; ignoring");
    }
}

fn handle_request_volume_refresh<U>(shared: &Mutex<RuntimeShared<U>>) {
    let guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(inventory_worker) = guard.inventory_worker.as_ref() {
        inventory_worker.request_volume_refresh();
    } else {
        log::warn!("received RequestVolumeRefresh before inventory worker was ready; ignoring");
    }
}

fn handle_power_pause_changed<U>(shared: &Mutex<RuntimeShared<U>>, paused: bool) {
    let guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(metrics_worker) = guard.metrics_worker.as_ref() {
        metrics_worker.set_power_paused(paused);
    } else {
        log::warn!(
            "received PowerPauseChanged(paused={paused}) before metrics worker was ready; ignoring"
        );
    }
}

fn handle_device_topology_changed<U>(shared: &Mutex<RuntimeShared<U>>) {
    let guard = shared.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(metrics_worker) = guard.metrics_worker.as_ref() {
        metrics_worker.notify_device_topology_changed();
    } else {
        log::warn!("received DeviceTopologyChanged before metrics worker was ready; ignoring");
    }
}

fn current_wakeup<U: Clone>(shared: &Mutex<RuntimeShared<U>>) -> Option<U> {
    shared
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .wakeup
        .clone()
}

/// Runs the full application lifecycle with injected seams and a no-op
/// single-instance guard (suitable for deterministic tests that run in parallel
/// without contending on OS mutexes).
pub fn run_app<P, F, I, H, C, B, S>(
    args: impl IntoIterator<Item = impl AsRef<str>>,
    ports: RuntimePorts<P, F, I, H, C, B, S>,
) -> i32
where
    P: ConfigPort,
    F: MetricsSamplerFactory,
    I: InventoryScanning,
    H: UiHost,
    C: Clock,
    B: ClipboardPort,
    S: ShellPort,
{
    run_app_with_single_instance(args, ports, NoopSingleInstancePort)
}

/// Runs the full application lifecycle with injected seams and a
/// [`SingleInstancePort`], returning the process exit code (`0` on normal exit
/// or secondary-instance handoff, `1` on fatal `UiError`).
///
/// The single-instance check runs before configuration loading or logging
/// initialization. The listener thread is shut down and the logging guard is
/// dropped explicitly before releasing the primary single-instance guard and
/// returning.
pub fn run_app_with_single_instance<P, F, I, H, C, B, S, G>(
    args: impl IntoIterator<Item = impl AsRef<str>>,
    ports: RuntimePorts<P, F, I, H, C, B, S>,
    single_instance: G,
) -> i32
where
    P: ConfigPort,
    F: MetricsSamplerFactory,
    I: InventoryScanning,
    H: UiHost,
    C: Clock,
    B: ClipboardPort,
    S: ShellPort,
    G: SingleInstancePort,
{
    let primary_guard = match single_instance.acquire() {
        SingleInstanceAcquisition::Primary(guard) => guard,
        SingleInstanceAcquisition::AlreadyRunning => {
            let _ = single_instance.notify_primary();
            return 0;
        }
    };

    let RuntimePorts {
        config: config_port,
        sampler_factory,
        inventory_scanner,
        ui_host,
        clock,
        clipboard,
        shell,
    } = ports;

    let wakeup_relay = WakeupRelay::<H::Notifier>::new();
    let relay_for_listener = wakeup_relay.clone();
    let (listener_guard, listener_warning) =
        match primary_guard.start_listener(Arc::new(move || relay_for_listener.trigger())) {
            Ok(guard) => (Some(guard), None),
            Err(err) => (
                None,
                Some(format!("failed to start Instance Wakeup listener: {err}")),
            ),
        };

    let cli = parse_cli_args(args);
    let BootstrapState {
        config,
        autostart,
        log_guard,
        startup_notices,
    } = bootstrap(&cli, &config_port);
    if let Some(warning) = listener_warning {
        log::warn!("{warning}");
    }
    let logs_dir = config_port.logs_dir();

    let snapshot_slot = Arc::new(OverwriteSlot::new(None));
    let inventory_slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let shared: Arc<Mutex<RuntimeShared<H::Notifier>>> =
        Arc::new(Mutex::new(RuntimeShared::new(config.clone())));

    let on_ready_shared = Arc::clone(&shared);
    let on_ready_snapshot_slot = Arc::clone(&snapshot_slot);
    let on_ready_inventory_slot = Arc::clone(&inventory_slot);
    let on_ready_wakeup_relay = wakeup_relay.clone();
    let selection = config.selection.clone();
    let refresh_interval = config.refresh_interval;

    let on_event_shared = Arc::clone(&shared);
    let on_event_inventory_slot = Arc::clone(&inventory_slot);

    let ui_result = ui_host.run_message_loop(
        config,
        autostart,
        snapshot_slot,
        inventory_slot,
        move |wakeup| {
            wakeup.register_for_panic_tray_cleanup();
            log::info!("{ON_READY_LOG_MARKER}");

            for notice in startup_notices {
                wakeup.show_tray_notice(&notice.title, &notice.body);
            }

            let inventory_worker = InventoryWorkerHandle::spawn(
                inventory_scanner,
                on_ready_inventory_slot,
                wakeup.clone(),
            );
            let metrics_worker = MetricsWorkerHandle::spawn(
                sampler_factory,
                selection,
                refresh_interval,
                clock,
                on_ready_snapshot_slot,
                wakeup.clone(),
                inventory_worker.rescan_handle(),
            );
            let settings_worker =
                SettingsWorkerHandle::spawn(config_port, autostart, wakeup.clone());

            let mut guard = on_ready_shared
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            guard.wakeup = Some(wakeup.clone());
            guard.metrics_worker = Some(metrics_worker);
            guard.inventory_worker = Some(inventory_worker);
            guard.settings_worker = Some(settings_worker);
            drop(guard);

            on_ready_wakeup_relay.attach(wakeup);
        },
        move |event| match event {
            UiEvent::ConfigChanged(new_cfg) => handle_config_changed(&on_event_shared, new_cfg),
            UiEvent::ToggleAutostart(enabled) => handle_toggle_autostart(&on_event_shared, enabled),
            UiEvent::RequestInventoryRefresh => handle_request_inventory_refresh(&on_event_shared),
            UiEvent::RequestVolumeRefresh => handle_request_volume_refresh(&on_event_shared),
            UiEvent::CopyInventorySummary => {
                if let Some(wakeup) = current_wakeup(&on_event_shared) {
                    let state = on_event_inventory_slot.peek();
                    copy_inventory_summary(&state, &clipboard, &wakeup);
                } else {
                    log::warn!("received CopyInventorySummary before UI wakeup was ready");
                }
            }
            UiEvent::OpenLogsDir => {
                if let Some(wakeup) = current_wakeup(&on_event_shared) {
                    open_logs_dir(&logs_dir, &shell, &wakeup);
                } else {
                    log::warn!("received OpenLogsDir before UI wakeup was ready");
                }
            }
            UiEvent::ResetPositionToPrimary => reset_position_to_primary(),
            UiEvent::PowerPauseChanged { paused } => {
                handle_power_pause_changed(&on_event_shared, paused);
            }
            UiEvent::DeviceTopologyChanged => {
                handle_device_topology_changed(&on_event_shared);
            }
            UiEvent::ExitRequested => {
                stop_workers(&on_event_shared);
                if let Some(wakeup) = current_wakeup(&on_event_shared) {
                    wakeup.request_exit();
                }
            }
        },
    );

    wakeup_relay.detach();
    drop(listener_guard);
    stop_workers(&shared);

    let exit_code = match ui_result {
        Ok(()) => {
            log::info!("application exiting cleanly");
            0
        }
        Err(err) => {
            log::error!("desktop UI terminated with error: {err}");
            1
        }
    };

    drop(log_guard);
    drop(primary_guard);
    exit_code
}

/// Production entrypoint wiring only real providers (`config`, `metrics`,
/// `inventory`, `desktop_ui`, Win32 clipboard/shell, Win32 single-instance
/// Mutex + `HWND_MESSAGE` listener, `SystemClock`).
pub fn run_production(args: impl IntoIterator<Item = impl AsRef<str>>) -> i32 {
    run_app_with_single_instance(
        args,
        RuntimePorts {
            config: RealConfigPort,
            sampler_factory: RealMetricsSamplerFactory,
            inventory_scanner: InventoryScanner::new(),
            ui_host: RealDesktopUiHost,
            clock: SystemClock,
            clipboard: RealClipboardPort,
            shell: RealShellPort,
        },
        Win32SingleInstancePort::default(),
    )
}
