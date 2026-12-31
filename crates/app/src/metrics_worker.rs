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
        next_sample_at: Option<Instant>,
        device_debounce_deadline: Option<Instant>,
    },
    Paused {
        device_change_pending: bool,
    },
    WarmingUp {
        deadline: Instant,
        deferred_from_pause: bool,
        debounce_deadline: Option<Instant>,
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
                next_sample_at: Some(start_at),
                device_debounce_deadline: None,
            },
        }
    }

    /// Creates a degraded debounce-only state machine with no periodic metric
    /// sampling timers (`WaitStrategy::Forever` whenever no debounce timer is
    /// armed).
    pub fn new_debounce_only(interval: RefreshInterval) -> Self {
        Self {
            interval,
            last_sample_at: None,
            phase: WorkerPhase::Running {
                next_sample_at: None,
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
            } => match (next_sample_at, device_debounce_deadline) {
                (Some(sample_at), Some(debounce_at)) => {
                    WaitStrategy::Timeout(sample_at.min(debounce_at).saturating_duration_since(now))
                }
                (Some(deadline), None) | (None, Some(deadline)) => {
                    WaitStrategy::Timeout(deadline.saturating_duration_since(now))
                }
                (None, None) => WaitStrategy::Forever,
            },
            WorkerPhase::Paused { .. } => WaitStrategy::Forever,
            WorkerPhase::WarmingUp { deadline, .. } => {
                WaitStrategy::Timeout(deadline.saturating_duration_since(now))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_command<S, U, D>(
        &mut self,
        cmd: MetricsCommand,
        now: Instant,
        sampler: Option<&mut S>,
        slot: &OverwriteSlot<Option<MetricSnapshot>>,
        ui: &U,
        inventory_rescan: &D,
    ) -> WorkerFlow
    where
        S: MetricsSampling,
        U: UiNotifier,
        D: InventoryRescanTrigger,
    {
        match cmd {
            MetricsCommand::SetInterval(interval) => {
                self.interval = interval;
                if let WorkerPhase::Running {
                    next_sample_at: Some(next_at),
                    ..
                } = &mut self.phase
                    && let Some(last) = self.last_sample_at
                {
                    *next_at = last + interval.as_duration();
                }
                WorkerFlow::Continue
            }
            MetricsCommand::UpdateSelection(selection) => {
                if let Some(sampler) = sampler {
                    sampler.update_selection(selection);
                }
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
                    } => device_change_pending,
                    WorkerPhase::WarmingUp {
                        deferred_from_pause,
                        debounce_deadline,
                        ..
                    } => deferred_from_pause || debounce_deadline.is_some(),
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
                    if let Some(sampler) = sampler {
                        sampler.reset_baseline();
                        let snapshot = sampler.sample(now);
                        self.last_sample_at = Some(now);
                        self.phase = WorkerPhase::WarmingUp {
                            deadline: now + RESUME_WARMUP_DELAY,
                            deferred_from_pause: device_change_pending,
                            debounce_deadline: None,
                        };
                        slot.publish(Some(snapshot), || ui.notify_snapshot());
                    } else {
                        self.phase = WorkerPhase::Running {
                            next_sample_at: None,
                            device_debounce_deadline: None,
                        };
                        if device_change_pending {
                            inventory_rescan.request_full_scan();
                        }
                    }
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
                    } => {
                        *device_change_pending = true;
                    }
                    WorkerPhase::WarmingUp {
                        deferred_from_pause,
                        debounce_deadline,
                        ..
                    } => {
                        // A fresh post-resume hotplug event starts a trailing 2 s quiet window
                        // rather than firing immediately at resume + 250 ms.
                        *deferred_from_pause = false;
                        *debounce_deadline = Some(now + DEVICE_CHANGE_DEBOUNCE);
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
        mut sampler: Option<&mut S>,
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
                    if let Some(s) = sampler.as_deref_mut() {
                        s.refresh_devices();
                    }
                    inventory_rescan.request_full_scan();
                }
                let next_sample = match (next_sample_at, sampler) {
                    (Some(sample_at), Some(s)) if now >= sample_at => {
                        let snapshot = s.sample(now);
                        self.last_sample_at = Some(now);
                        slot.publish(Some(snapshot), || ui.notify_snapshot());
                        Some(now + self.interval.as_duration())
                    }
                    (Some(sample_at), Some(_)) => Some(sample_at),
                    _ => None,
                };
                self.phase = WorkerPhase::Running {
                    next_sample_at: next_sample,
                    device_debounce_deadline: next_debounce,
                };
            }
            WorkerPhase::WarmingUp {
                deadline,
                deferred_from_pause,
                debounce_deadline,
            } => {
                if now < deadline {
                    return;
                }
                let Some(s) = sampler else {
                    self.phase = WorkerPhase::Running {
                        next_sample_at: None,
                        device_debounce_deadline: debounce_deadline,
                    };
                    if debounce_deadline.is_none() && deferred_from_pause {
                        inventory_rescan.request_full_scan();
                    }
                    return;
                };
                let snapshot = s.sample(now);
                self.last_sample_at = Some(now);
                self.phase = WorkerPhase::Running {
                    next_sample_at: Some(now + self.interval.as_duration()),
                    device_debounce_deadline: debounce_deadline,
                };
                slot.publish(Some(snapshot), || ui.notify_snapshot());
                if debounce_deadline.is_none() && deferred_from_pause {
                    s.refresh_devices();
                    inventory_rescan.request_full_scan();
                }
            }
        }
    }
}

/// Runs the `recv_timeout`-driven metrics sampling and device-change debounce
/// loop until stopped or disconnected.
///
/// When `sampler` is `None`, the loop runs in degraded debounce-only mode: zero
/// periodic sampling timers (`WaitStrategy::Forever` when idle) while still
/// debouncing `DeviceTopologyChanged` for `inventory_rescan` and deferring
/// rescans across power pause.
#[allow(clippy::too_many_arguments)]
pub fn run_metrics_loop<R, S, U, C, D>(
    rx: &R,
    stop_flag: &AtomicBool,
    initial_interval: RefreshInterval,
    clock: &C,
    mut sampler: Option<&mut S>,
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
    let mut state = if sampler.is_some() {
        MetricsWorkerState::new(initial_interval, clock.now())
    } else {
        MetricsWorkerState::new_debounce_only(initial_interval)
    };

    loop {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        let now = clock.now();
        match state.next_wait(now) {
            WaitStrategy::Timeout(dur) if dur.is_zero() => match rx.try_recv() {
                TryRecvOutcome::Message(cmd) => {
                    if state.on_command(
                        cmd,
                        clock.now(),
                        sampler.as_deref_mut(),
                        slot,
                        ui,
                        inventory_rescan,
                    ) == WorkerFlow::Stop
                    {
                        break;
                    }
                }
                TryRecvOutcome::Disconnected => break,
                TryRecvOutcome::Empty => {
                    state.on_timeout(now, sampler.as_deref_mut(), slot, ui, inventory_rescan);
                }
            },
            WaitStrategy::Timeout(dur) => match rx.recv_timeout(dur) {
                RecvOutcome::Message(cmd) => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if state.on_command(
                        cmd,
                        clock.now(),
                        sampler.as_deref_mut(),
                        slot,
                        ui,
                        inventory_rescan,
                    ) == WorkerFlow::Stop
                    {
                        break;
                    }
                }
                RecvOutcome::Timeout => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    state.on_timeout(
                        clock.now(),
                        sampler.as_deref_mut(),
                        slot,
                        ui,
                        inventory_rescan,
                    );
                }
                RecvOutcome::Disconnected => break,
            },
            WaitStrategy::Forever => match rx.recv() {
                Some(cmd) => {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if state.on_command(
                        cmd,
                        clock.now(),
                        sampler.as_deref_mut(),
                        slot,
                        ui,
                        inventory_rescan,
                    ) == WorkerFlow::Stop
                    {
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
    /// single tray notice, leaves `slot` unchanged (`None`), never retries
    /// sampler initialization, and remains running in degraded debounce-only
    /// mode so `DeviceTopologyChanged` still triggers debounced inventory
    /// rescans (and defers across power pause).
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
            .spawn(move || {
                let mut sampler = match factory.create(selection) {
                    Ok(sampler) => Some(sampler),
                    Err(err) => {
                        log::error!("metrics sampler initialization failed: {err}");
                        ui.show_tray_notice(
                            METRICS_INIT_FAILED_TITLE,
                            "无法初始化系统指标采集通道，紧凑视图将暂不显示实时数据。",
                        );
                        None
                    }
                };
                let receiver = rx.with_clock(&clock);
                run_metrics_loop(
                    &receiver,
                    &worker_stop_flag,
                    interval,
                    &clock,
                    sampler.as_mut(),
                    &slot,
                    &ui,
                    &inventory_rescan,
                );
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
