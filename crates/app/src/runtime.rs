use std::sync::{Arc, Mutex};

use contracts::{AppConfig, AutostartStatus, InventoryState, UiEvent};

use crate::cli::{CliOptions, parse_cli_args};
use crate::metrics_worker::MetricsWorkerHandle;
use crate::ports::{
    Clock, ConfigPort, MetricsSamplerFactory, RealConfigPort, RealDesktopUiHost,
    RealMetricsSamplerFactory, SystemClock, UiHost, UiNotifier,
};
use crate::slot::OverwriteSlot;

/// Info log line emitted in `on_ready` right after the first frame is presented
/// (used by cold-start first-frame latency verification).
pub const ON_READY_LOG_MARKER: &str = "desktop UI ready (first frame presented)";

const CONFIG_LOAD_FAILED_TITLE: &str = "配置加载失败";
const CONFIG_LOAD_FAILED_BODY: &str = "无法加载配置文件，已使用默认配置继续运行。";

/// Deferred tray notice queued during startup before the UI host is ready.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupNotice {
    pub title: String,
    pub body: String,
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
    wakeup: Option<U>,
    metrics_worker: Option<MetricsWorkerHandle>,
}

impl<U> Default for RuntimeShared<U> {
    fn default() -> Self {
        Self {
            wakeup: None,
            metrics_worker: None,
        }
    }
}

fn stop_metrics_worker<U>(shared: &Mutex<RuntimeShared<U>>) {
    let worker = shared
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .metrics_worker
        .take();
    if let Some(mut worker) = worker {
        worker.stop();
    }
}

/// Runs the full application lifecycle with injected seams and returns the
/// process exit code (`0` on normal exit, `1` on fatal `UiError`).
///
/// The logging guard is dropped explicitly before returning so buffered log
/// lines are flushed and the file sink is closed before `std::process::exit`.
pub fn run_app<P, F, H, C>(
    args: impl IntoIterator<Item = impl AsRef<str>>,
    config_port: P,
    sampler_factory: F,
    ui_host: H,
    clock: C,
) -> i32
where
    P: ConfigPort,
    F: MetricsSamplerFactory,
    H: UiHost,
    C: Clock,
{
    let cli = parse_cli_args(args);
    let BootstrapState {
        config,
        autostart,
        log_guard,
        startup_notices,
    } = bootstrap(&cli, &config_port);

    let snapshot_slot = Arc::new(OverwriteSlot::new(None));
    let inventory_slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let shared: Arc<Mutex<RuntimeShared<H::Notifier>>> =
        Arc::new(Mutex::new(RuntimeShared::default()));

    let on_ready_shared = Arc::clone(&shared);
    let on_ready_slot = Arc::clone(&snapshot_slot);
    let selection = config.selection.clone();
    let refresh_interval = config.refresh_interval;

    let on_event_shared = Arc::clone(&shared);

    let ui_result = ui_host.run_message_loop(
        config,
        autostart,
        snapshot_slot,
        inventory_slot,
        move |wakeup| {
            log::info!("{ON_READY_LOG_MARKER}");

            for notice in startup_notices {
                wakeup.show_tray_notice(&notice.title, &notice.body);
            }

            let worker = MetricsWorkerHandle::spawn(
                sampler_factory,
                selection,
                refresh_interval,
                clock,
                on_ready_slot,
                wakeup.clone(),
            );

            let mut guard = on_ready_shared
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            guard.wakeup = Some(wakeup);
            guard.metrics_worker = Some(worker);
        },
        move |event| match event {
            UiEvent::ExitRequested => {
                stop_metrics_worker(&on_event_shared);
                let wakeup = on_event_shared
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .wakeup
                    .clone();
                if let Some(wakeup) = wakeup {
                    wakeup.request_exit();
                }
            }
            other => {
                log::debug!("ignoring UI event in tracer bullet: {other:?}");
            }
        },
    );

    stop_metrics_worker(&shared);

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
    exit_code
}

/// Production entrypoint wiring only real providers (`config`, `metrics`,
/// `desktop_ui`, `SystemClock`).
pub fn run_production(args: impl IntoIterator<Item = impl AsRef<str>>) -> i32 {
    run_app(
        args,
        RealConfigPort,
        RealMetricsSamplerFactory,
        RealDesktopUiHost,
        SystemClock,
    )
}
