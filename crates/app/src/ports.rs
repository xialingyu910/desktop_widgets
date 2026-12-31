use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use config::{ConfigError, LogHandle};
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, InventoryState, LogLevel, MetricSnapshot,
    MetricsSelection, UiEvent,
};
use desktop_ui::{DesktopUiHost, StateReadSlot, UiError, UiWakeupHandle};
use metrics::{MetricsInitError, MetricsSampler};

/// Monotonic clock seam for deterministic timing tests.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
}

/// Real monotonic clock backed by [`Instant::now`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Result of a non-blocking control-channel poll.
#[derive(Debug, PartialEq, Eq)]
pub enum TryRecvOutcome<T> {
    Message(T),
    Empty,
    Disconnected,
}

/// Result of a timed control-channel wait.
#[derive(Debug, PartialEq, Eq)]
pub enum RecvOutcome<T> {
    Message(T),
    Timeout,
    Disconnected,
}

/// Receiving side of a worker control channel (`mpsc::Receiver` in production,
/// manual-clock scripted receiver in deterministic tests).
pub trait CommandReceiver<T>: Send {
    fn try_recv(&self) -> TryRecvOutcome<T>;
    fn recv(&self) -> Option<T>;
    fn recv_timeout(&self, timeout: Duration) -> RecvOutcome<T>;
}

/// Production [`CommandReceiver`] wrapping [`mpsc::Receiver`].
pub struct MpscCommandReceiver<T>(pub mpsc::Receiver<T>);

impl<T: Send> CommandReceiver<T> for MpscCommandReceiver<T> {
    fn try_recv(&self) -> TryRecvOutcome<T> {
        match self.0.try_recv() {
            Ok(msg) => TryRecvOutcome::Message(msg),
            Err(TryRecvError::Empty) => TryRecvOutcome::Empty,
            Err(TryRecvError::Disconnected) => TryRecvOutcome::Disconnected,
        }
    }

    fn recv(&self) -> Option<T> {
        self.0.recv().ok()
    }

    fn recv_timeout(&self, timeout: Duration) -> RecvOutcome<T> {
        match self.0.recv_timeout(timeout) {
            Ok(msg) => RecvOutcome::Message(msg),
            Err(RecvTimeoutError::Timeout) => RecvOutcome::Timeout,
            Err(RecvTimeoutError::Disconnected) => RecvOutcome::Disconnected,
        }
    }
}

/// Live **Metric Snapshot** sampling seam (`C-01@v1`).
pub trait MetricsSampling: Send + 'static {
    fn sample(&mut self, now: Instant) -> MetricSnapshot;
    fn reset_baseline(&mut self);
    fn update_selection(&mut self, selection: MetricsSelection);
    fn refresh_devices(&mut self);
}

impl MetricsSampling for MetricsSampler {
    fn sample(&mut self, now: Instant) -> MetricSnapshot {
        MetricsSampler::sample(self, now)
    }

    fn reset_baseline(&mut self) {
        MetricsSampler::reset_baseline(self);
    }

    fn update_selection(&mut self, selection: MetricsSelection) {
        MetricsSampler::update_selection(self, selection);
    }

    fn refresh_devices(&mut self) {
        MetricsSampler::refresh_devices(self);
    }
}

/// Factory seam creating a [`MetricsSampling`] provider on the metrics worker thread.
pub trait MetricsSamplerFactory: Send + 'static {
    type Sampler: MetricsSampling;

    fn create(&self, selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError>;
}

/// Production factory wired to [`MetricsSampler::new`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RealMetricsSamplerFactory;

impl MetricsSamplerFactory for RealMetricsSamplerFactory {
    type Sampler = MetricsSampler;

    fn create(&self, selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        MetricsSampler::new(selection)
    }
}

/// Thread-safe UI wakeup notification seam (`C-04@v1`).
pub trait UiNotifier: Clone + Send + Sync + 'static {
    fn notify_snapshot(&self);
    fn notify_inventory(&self);
    fn notify_autostart(&self, status: AutostartStatus);
    fn show_tray_notice(&self, title: &str, body: &str);
    fn reveal_compact_view(&self);
    fn request_exit(&self);
    fn cleanup_tray_best_effort(&self);
}

impl UiNotifier for UiWakeupHandle {
    fn notify_snapshot(&self) {
        UiWakeupHandle::notify_snapshot(self);
    }

    fn notify_inventory(&self) {
        UiWakeupHandle::notify_inventory(self);
    }

    fn notify_autostart(&self, status: AutostartStatus) {
        UiWakeupHandle::notify_autostart(self, status);
    }

    fn show_tray_notice(&self, title: &str, body: &str) {
        UiWakeupHandle::show_tray_notice(self, title, body);
    }

    fn reveal_compact_view(&self) {
        UiWakeupHandle::reveal_compact_view(self);
    }

    fn request_exit(&self) {
        UiWakeupHandle::request_exit(self);
    }

    fn cleanup_tray_best_effort(&self) {
        UiWakeupHandle::cleanup_tray_best_effort(self);
    }
}

/// UI message-loop host seam (`C-04@v1`).
pub trait UiHost {
    type Notifier: UiNotifier;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError>;
}

/// Production UI host backed by [`DesktopUiHost::run_message_loop`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RealDesktopUiHost;

impl UiHost for RealDesktopUiHost {
    type Notifier = UiWakeupHandle;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        DesktopUiHost::run_message_loop(
            initial_config,
            initial_autostart,
            snapshot_slot,
            inventory_slot,
            on_ready,
            on_event,
        )
    }
}

/// Persistent settings and autostart synchronization seam executed on the
/// dedicated settings worker thread (`C-03@v1`).
pub trait SettingsPort: Send + 'static {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError>;
    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError>;
    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError>;
}

/// Configuration, autostart, and logging bootstrap seam (`C-03@v1`).
pub trait ConfigPort: SettingsPort {
    type LogGuard: Send + 'static;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError>;
    fn init_logging(
        &self,
        cli_override: Option<LogLevel>,
        config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError>;
    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError>;
}

/// Production config port backed by the `config` crate's public functions.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealConfigPort;

impl SettingsPort for RealConfigPort {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        config::save(config)
    }

    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError> {
        config::sync_autostart(enabled)
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        config::query_autostart()
    }
}

impl ConfigPort for RealConfigPort {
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
        config::reconcile_autostart_on_startup()
    }
}
