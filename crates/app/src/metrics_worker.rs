use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use contracts::{MetricSnapshot, MetricsSelection, RefreshInterval};

use crate::ports::{
    BoundedCommandSender, BoundedSendError, Clock, CommandReceiver, InventoryRescanTrigger,
    MetricsSamplerFactory, MetricsSampling, RecvOutcome, TryRecvOutcome, UiNotifier,
    bounded_command_channel,
};
use crate::slot::OverwriteSlot;

/// Bounded control-channel capacity for the metrics worker thread.
pub const METRICS_COMMAND_CHANNEL_BOUND: usize = 32;

/// Delay between the immediate baseline sample and the first real differential
/// sample during **Resume Warmup**.
pub const RESUME_WARMUP_DELAY: Duration = Duration::from_millis(250);

/// Trailing quiet window for **Device Change Debounce**.
pub const DEVICE_CHANGE_DEBOUNCE: Duration = Duration::from_secs(2);

const METRICS_INIT_FAILED_TITLE: &str = "实时监控初始化失败";

/// Control commands dispatched to the metrics worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetricsCommand {
    SetInterval(RefreshInterval),
    UpdateSelection(MetricsSelection),
    SetPowerPaused(bool),
    DeviceTopologyChanged,
    Stop,
}

/// Waiting mode returned by [`MetricsWorkerState::next_wait`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitStrategy {
    Timeout(Duration),
    Forever,
}

/// Control flow signal returned after handling a [`MetricsCommand`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerFlow {
    Continue,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPhase {
    Running {
        next_sample_at: Instant,
        device_debounce_deadline: Option<Instant>,
    },
    Paused {
        device_change_pending: bool,
    },
    WarmingUp {
        deadline: Instant,
        device_change_pending: bool,
    },
}

/// Pure scheduling state machine for the metrics worker thread.
pub struct MetricsWorkerState {
    interval: RefreshInterval,
    last_sample_at: Option<Instant>,
    phase: WorkerPhase,
}

impl MetricsWorkerState {
    /// Creates a new state machine scheduled to collect its first sample
    /// immediately at `start_at`, then every `interval`.
    pub fn new(interval: RefreshInterval, start_at: Instant) -> Self {
        Self {
            interval,
            last_sample_at: None,
            phase: WorkerPhase::Running {
                next_sample_at: start_at,
                device_debounce_deadline: None,
            },
        }
    }

    pub fn last_sample_at(&self) -> Option<Instant> {
        self.last_sample_at
    }

    pub fn next_wait(&self, now: Instant) -> WaitStrategy {
        match self.phase {
            WorkerPhase::Running {
                next_sample_at,
                device_debounce_deadline,
            } => {
                let earliest = match device_debounce_deadline {
                    Some(debounce_at) => next_sample_at.min(debounce_at),
                    None => next_sample_at,
                };
                WaitStrategy::Timeout(earliest.saturating_duration_since(now))
            }
            WorkerPhase::Paused { .. } => WaitStrategy::Forever,
            WorkerPhase::WarmingUp { deadline, .. } => {
                WaitStrategy::Timeout(deadline.saturating_duration_since(now))
            }
        }
    }

    pub fn on_command<S, U>(
        &mut self,
        cmd: MetricsCommand,
        now: Instant,
        sampler: &mut S,
        slot: &OverwriteSlot<Option<MetricSnapshot>>,
        ui: &U,
    ) -> WorkerFlow
    where
        S: MetricsSampling,
        U: UiNotifier,
    {
        match cmd {
            MetricsCommand::SetInterval(interval) => {
                self.interval = interval;
                if let WorkerPhase::Running { next_sample_at, .. } = &mut self.phase
                    && let Some(last) = self.last_sample_at
                {
                    *next_sample_at = last + interval.as_duration();
                }
                WorkerFlow::Continue
            }
            MetricsCommand::UpdateSelection(selection) => {
                sampler.update_selection(selection);
                WorkerFlow::Continue
            }
            MetricsCommand::SetPowerPaused(true) => {
                let device_change_pending = match self.phase {
                    WorkerPhase::Running {
                        device_debounce_deadline,
                        ..
                    } => device_debounce_deadline.is_some(),
                    WorkerPhase::Paused {
                        device_change_pending,
                    }
                    | WorkerPhase::WarmingUp {
                        device_change_pending,
                        ..
                    } => device_change_pending,
                };
                self.phase = WorkerPhase::Paused {
                    device_change_pending,
                };
                WorkerFlow::Continue
            }
            MetricsCommand::SetPowerPaused(false) => {
                if let WorkerPhase::Paused {
                    device_change_pending,
                } = self.phase
                {
                    sampler.reset_baseline();
                    let snapshot = sampler.sample(now);
                    self.last_sample_at = Some(now);
                    self.phase = WorkerPhase::WarmingUp {
                        deadline: now + RESUME_WARMUP_DELAY,
                        device_change_pending,
                    };
                    slot.publish(Some(snapshot), || ui.notify_snapshot());
                }
                WorkerFlow::Continue
            }
            MetricsCommand::DeviceTopologyChanged => {
                match &mut self.phase {
                    WorkerPhase::Running {
                        device_debounce_deadline,
                        ..
                    } => {
                        *device_debounce_deadline = Some(now + DEVICE_CHANGE_DEBOUNCE);
                    }
                    WorkerPhase::Paused {
                        device_change_pending,
                    }
                    | WorkerPhase::WarmingUp {
                        device_change_pending,
                        ..
                    } => {
                        *device_change_pending = true;
                    }
                }
                WorkerFlow::Continue
            }
            MetricsCommand::Stop => WorkerFlow::Stop,
        }
    }

    pub fn on_timeout<S, U, D>(
        &mut self,
        now: Instant,
        sampler: &mut S,
        slot: &OverwriteSlot<Option<MetricSnapshot>>,
        ui: &U,
        inventory_rescan: &D,
    ) where
        S: MetricsSampling,
        U: UiNotifier,
        D: InventoryRescanTrigger,
    {
        match self.phase {
            WorkerPhase::Paused { .. } => {}
            WorkerPhase::Running {
                next_sample_at,
                device_debounce_deadline,
            } => {
                let mut next_debounce = device_debounce_deadline;
                if let Some(debounce_at) = device_debounce_deadline
                    && now >= debounce_at
                {
                    next_debounce = None;
                    sampler.refresh_devices();
                    inventory_rescan.request_full_scan();
                }
                let next_sample = if now >= next_sample_at {
                    let snapshot = sampler.sample(now);
                    self.last_sample_at = Some(now);
                    slot.publish(Some(snapshot), || ui.notify_snapshot());
                    now + self.interval.as_duration()
                } else {
                    next_sample_at
                };
                self.phase = WorkerPhase::Running {
                    next_sample_at: next_sample,
                    device_debounce_deadline: next_debounce,
                };
            }
            WorkerPhase::WarmingUp {
                deadline,
                device_change_pending,
            } => {
                if now < deadline {
                    return;
                }
                let snapshot = sampler.sample(now);
                self.last_sample_at = Some(now);
                self.phase = WorkerPhase::Running {
                    next_sample_at: now + self.interval.as_duration(),
                    device_debounce_deadline: None,
                };
                slot.publish(Some(snapshot), || ui.notify_snapshot());
                if device_change_pending {
                    sampler.refresh_devices();
                    inventory_rescan.request_full_scan();
                }
            }
        }
    }
}

/// Runs the `recv_timeout`-driven metrics sampling loop until stopped or
/// disconnected.
#[allow(clippy::too_many_arguments)]
pub fn run_metrics_loop<R, S, U, C, D>(
    rx: &R,
    stop_flag: &AtomicBool,
    initial_interval: RefreshInterval,
    clock: &C,
    sampler: &mut S,
    slot: &OverwriteSlot<Option<MetricSnapshot>>,
    ui: &U,
    inventory_rescan: &D,
) where
    R: CommandReceiver<MetricsCommand>,
    S: MetricsSampling,
    U: UiNotifier,
    C: Clock,
    D: InventoryRescanTrigger,
{
    let mut state = MetricsWorkerState::new(initial_interval, clock.now());

    loop {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        let now = clock.now();
        match state.next_wait(now) {
            WaitStrategy::Timeout(dur) if dur.is_zero() => match rx.try_recv() {
                TryRecvOutcome::Message(cmd) => {
                    if state.on_command(cmd, clock.now(), sampler, slot, ui) == WorkerFlow::Stop {
                        break;
                    }
                }
                TryRecvOutcome::Disconnected => break,
                TryRecvOutcome::Empty => {
                    state.on_timeout(now, sampler, slot, ui, inventory_rescan);
                }
            },
            WaitStrategy::Timeout(dur) => match rx.recv_timeout(dur) {
                RecvOutcome::Message(cmd) => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if state.on_command(cmd, clock.now(), sampler, slot, ui) == WorkerFlow::Stop {
                        break;
                    }
                }
                RecvOutcome::Timeout => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    state.on_timeout(clock.now(), sampler, slot, ui, inventory_rescan);
                }
                RecvOutcome::Disconnected => break,
            },
            WaitStrategy::Forever => match rx.recv() {
                Some(cmd) => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if state.on_command(cmd, clock.now(), sampler, slot, ui) == WorkerFlow::Stop {
                        break;
                    }
                }
                None => break,
            },
        }
    }
}

/// Owns the spawned metrics worker thread and its bounded control channel.
pub struct MetricsWorkerHandle {
    tx: Option<BoundedCommandSender<MetricsCommand>>,
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl MetricsWorkerHandle {
    /// Spawns the metrics worker thread.
    ///
    /// If `factory.create(selection)` fails, the worker logs the error, shows a
    /// single tray notice, leaves `slot` unchanged (`None`), and exits without
    /// retrying.
    pub fn spawn<F, U, C, D>(
        factory: F,
        selection: MetricsSelection,
        interval: RefreshInterval,
        clock: C,
        slot: Arc<OverwriteSlot<Option<MetricSnapshot>>>,
        ui: U,
        inventory_rescan: D,
    ) -> Self
    where
        F: MetricsSamplerFactory,
        U: UiNotifier,
        C: Clock,
        D: InventoryRescanTrigger,
    {
        let (tx, rx) = bounded_command_channel(METRICS_COMMAND_CHANNEL_BOUND);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker_stop_flag = Arc::clone(&stop_flag);

        let join_handle = thread::Builder::new()
            .name("metrics-worker".to_owned())
            .spawn(move || match factory.create(selection) {
                Ok(mut sampler) => {
                    let receiver = rx.with_clock(&clock);
                    run_metrics_loop(
                        &receiver,
                        &worker_stop_flag,
                        interval,
                        &clock,
                        &mut sampler,
                        &slot,
                        &ui,
                        &inventory_rescan,
                    );
                }
                Err(err) => {
                    log::error!("metrics sampler initialization failed: {err}");
                    ui.show_tray_notice(
                        METRICS_INIT_FAILED_TITLE,
                        "无法初始化系统指标采集通道，紧凑视图将暂不显示实时数据。",
                    );
                }
            })
            .expect("failed to spawn metrics-worker thread");

        Self {
            tx: Some(tx),
            stop_flag,
            join_handle: Some(join_handle),
        }
    }

    fn send_command(&self, cmd: MetricsCommand) {
        if let Some(tx) = self.tx.as_ref()
            && let Err(BoundedSendError::Full(dropped)) = tx.try_send(cmd)
        {
            log::warn!("metrics worker command channel full; dropping {dropped:?}");
        }
    }

    /// Updates the sampling cadence immediately without clearing snapshots or
    /// resetting baseline counters.
    pub fn set_interval(&self, interval: RefreshInterval) {
        self.send_command(MetricsCommand::SetInterval(interval));
    }

    /// Updates the active GPU / NIC selection on the metrics worker thread.
    pub fn update_selection(&self, selection: MetricsSelection) {
        self.send_command(MetricsCommand::UpdateSelection(selection));
    }

    /// Pauses sampling (zero timer wakeups) or resumes via **Resume Warmup**.
    pub fn set_power_paused(&self, paused: bool) {
        self.send_command(MetricsCommand::SetPowerPaused(paused));
    }

    /// Notifies the worker of an undebounced device-topology change
    /// (`WM_DEVICECHANGE`), starting or restarting the 2 s **Device Change
    /// Debounce** quiet window (or marking it pending while paused/warming up).
    pub fn notify_device_topology_changed(&self) {
        if let Some(tx) = self.tx.as_ref()
            && let Err(BoundedSendError::Full(dropped)) =
                tx.try_send_coalescing_tail(MetricsCommand::DeviceTopologyChanged)
        {
            log::warn!("metrics worker command channel full; dropping {dropped:?}");
        }
    }

    /// Signals the worker to stop and joins its thread. Idempotent.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(tx) = self.tx.take() {
            let _ = tx.try_send(MetricsCommand::Stop);
            drop(tx);
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MetricsWorkerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
