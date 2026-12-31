use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use app::metrics_worker::{
    DEVICE_CHANGE_DEBOUNCE, MetricsCommand, MetricsWorkerHandle, MetricsWorkerState,
    RESUME_WARMUP_DELAY, WaitStrategy, WorkerFlow, run_metrics_loop,
};
use app::ports::{
    BoundedSendError, Clock, CommandReceiver, InventoryRescanTrigger, MetricsSamplerFactory,
    MetricsSampling, NoopInventoryRescanTrigger, RecvOutcome, SystemClock, TryRecvOutcome,
    UiNotifier, bounded_command_channel,
};
use app::slot::OverwriteSlot;
use contracts::{
    AutostartStatus, CpuMetrics, DiskMetrics, MemoryMetrics, MetricSnapshot, MetricValue,
    MetricsSelection, NetworkMetrics, RefreshInterval,
};
use desktop_ui::StateReadSlot;
use metrics::MetricsInitError;

#[derive(Clone)]
struct ManualClock {
    origin: Instant,
    elapsed: Arc<Mutex<Duration>>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            elapsed: Arc::new(Mutex::new(Duration::ZERO)),
        }
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap()
    }

    fn advance(&self, delta: Duration) {
        let mut guard = self.elapsed.lock().unwrap();
        *guard += delta;
    }

    fn set_elapsed(&self, target: Duration) {
        let mut guard = self.elapsed.lock().unwrap();
        assert!(target >= *guard, "manual clock cannot move backwards");
        *guard = target;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.origin + self.elapsed()
    }
}

struct ScriptedEvent {
    at: Duration,
    action: ScriptedAction,
}

enum ScriptedAction {
    Command(MetricsCommand),
    Disconnect,
    /// Simulates the UI polling `slot.read_latest()` at a specific virtual time
    /// without waking the metrics worker.
    ReadSlot(
        Arc<OverwriteSlot<Option<MetricSnapshot>>>,
        Arc<Mutex<Vec<Option<MetricSnapshot>>>>,
    ),
}

struct ScriptedChannel {
    clock: ManualClock,
    events: Mutex<VecDeque<ScriptedEvent>>,
    waits: Mutex<Vec<(Duration, Duration)>>,
    forever_waits: Mutex<Vec<Duration>>,
    disconnected: AtomicBool,
}

impl ScriptedChannel {
    fn new(clock: ManualClock, events: Vec<ScriptedEvent>) -> Self {
        let mut queue: Vec<ScriptedEvent> = events;
        queue.sort_by_key(|e| e.at);
        Self {
            clock,
            events: Mutex::new(queue.into()),
            waits: Mutex::new(Vec::new()),
            forever_waits: Mutex::new(Vec::new()),
            disconnected: AtomicBool::new(false),
        }
    }

    fn recorded_waits(&self) -> Vec<(Duration, Duration)> {
        self.waits.lock().unwrap().clone()
    }

    fn recorded_forever_waits(&self) -> Vec<Duration> {
        self.forever_waits.lock().unwrap().clone()
    }

    fn process_due_ui_reads(&self, up_to: Duration) {
        let mut events = self.events.lock().unwrap();
        while let Some(front) = events.front() {
            if front.at > up_to {
                break;
            }
            if matches!(front.action, ScriptedAction::ReadSlot(_, _)) {
                let event = events.pop_front().unwrap();
                if let ScriptedAction::ReadSlot(slot, out) = event.action {
                    out.lock().unwrap().push(slot.read_latest());
                }
            } else {
                break;
            }
        }
    }
}

impl CommandReceiver<MetricsCommand> for ScriptedChannel {
    fn try_recv(&self) -> TryRecvOutcome<MetricsCommand> {
        let now = self.clock.elapsed();
        self.process_due_ui_reads(now);
        if self.disconnected.load(Ordering::Acquire) {
            return TryRecvOutcome::Disconnected;
        }
        let mut events = self.events.lock().unwrap();
        if let Some(front) = events.front()
            && front.at <= now
        {
            let event = events.pop_front().unwrap();
            return match event.action {
                ScriptedAction::Command(cmd) => TryRecvOutcome::Message(cmd),
                ScriptedAction::Disconnect => {
                    self.disconnected.store(true, Ordering::Release);
                    TryRecvOutcome::Disconnected
                }
                ScriptedAction::ReadSlot(_, _) => unreachable!(),
            };
        }
        TryRecvOutcome::Empty
    }

    fn recv(&self) -> Option<MetricsCommand> {
        self.forever_waits
            .lock()
            .unwrap()
            .push(self.clock.elapsed());
        loop {
            let next = self.events.lock().unwrap().pop_front()?;
            self.clock.set_elapsed(next.at);
            match next.action {
                ScriptedAction::Command(cmd) => return Some(cmd),
                ScriptedAction::Disconnect => {
                    self.disconnected.store(true, Ordering::Release);
                    return None;
                }
                ScriptedAction::ReadSlot(slot, out) => {
                    out.lock().unwrap().push(slot.read_latest());
                }
            }
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> RecvOutcome<MetricsCommand> {
        let start = self.clock.elapsed();
        self.waits.lock().unwrap().push((start, timeout));
        let deadline = start + timeout;

        loop {
            self.process_due_ui_reads(deadline);
            let mut events = self.events.lock().unwrap();
            if let Some(front) = events.front()
                && front.at <= deadline
            {
                let event = events.pop_front().unwrap();
                drop(events);
                self.clock.set_elapsed(event.at);
                match event.action {
                    ScriptedAction::Command(cmd) => return RecvOutcome::Message(cmd),
                    ScriptedAction::Disconnect => {
                        self.disconnected.store(true, Ordering::Release);
                        return RecvOutcome::Disconnected;
                    }
                    ScriptedAction::ReadSlot(slot, out) => {
                        out.lock().unwrap().push(slot.read_latest());
                        continue;
                    }
                }
            }
            drop(events);
            self.clock
                .advance(deadline.saturating_sub(self.clock.elapsed()));
            return RecvOutcome::Timeout;
        }
    }
}

#[derive(Clone, Default)]
struct FakeUiNotifier {
    snapshot_notifications: Arc<AtomicUsize>,
    notices: Arc<Mutex<Vec<(String, String)>>>,
    signal_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
}

impl FakeUiNotifier {
    fn with_signal(tx: mpsc::Sender<()>) -> Self {
        Self {
            snapshot_notifications: Arc::new(AtomicUsize::new(0)),
            notices: Arc::new(Mutex::new(Vec::new())),
            signal_tx: Arc::new(Mutex::new(Some(tx))),
        }
    }

    fn snapshot_count(&self) -> usize {
        self.snapshot_notifications.load(Ordering::SeqCst)
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }

    fn signal(&self) {
        if let Some(tx) = self.signal_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }
}

impl UiNotifier for FakeUiNotifier {
    fn notify_snapshot(&self) {
        self.snapshot_notifications.fetch_add(1, Ordering::SeqCst);
        self.signal();
    }

    fn notify_inventory(&self) {}

    fn notify_autostart(&self, _status: AutostartStatus) {}

    fn show_tray_notice(&self, title: &str, body: &str) {
        self.notices
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
        self.signal();
    }

    fn reveal_compact_view(&self) {}

    fn request_exit(&self) {}

    fn cleanup_tray_best_effort(&self) {}
}

struct RecordingSampler {
    origin: Instant,
    sample_times: Vec<Duration>,
    sampled_selections: Vec<MetricsSelection>,
    selection_updates: Vec<(Duration, MetricsSelection)>,
    active_selection: MetricsSelection,
    reset_baseline_calls: usize,
    seq: u32,
}

impl RecordingSampler {
    fn new(origin: Instant) -> Self {
        Self {
            origin,
            sample_times: Vec::new(),
            sampled_selections: Vec::new(),
            selection_updates: Vec::new(),
            active_selection: MetricsSelection::default(),
            reset_baseline_calls: 0,
            seq: 0,
        }
    }
}

impl MetricsSampling for RecordingSampler {
    fn sample(&mut self, now: Instant) -> MetricSnapshot {
        self.seq += 1;
        self.sample_times.push(now.duration_since(self.origin));
        self.sampled_selections.push(self.active_selection.clone());
        MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: (self.seq as f32) * 10.0,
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

    fn reset_baseline(&mut self) {
        self.reset_baseline_calls += 1;
    }

    fn update_selection(&mut self, selection: MetricsSelection) {
        self.active_selection = selection.clone();
        self.selection_updates.push((Duration::ZERO, selection));
    }

    fn refresh_devices(&mut self) {}
}

#[test]
fn metrics_worker_samples_at_1s_2s_5s_cadences_with_no_extra_idle_wakeups() {
    for interval in [
        RefreshInterval::OneSec,
        RefreshInterval::TwoSec,
        RefreshInterval::FiveSec,
    ] {
        let step = interval.as_duration();
        let clock = ManualClock::new();
        let stop_at = step * 3 + Duration::from_millis(250);
        let rx = ScriptedChannel::new(
            clock.clone(),
            vec![ScriptedEvent {
                at: stop_at,
                action: ScriptedAction::Command(MetricsCommand::Stop),
            }],
        );
        let stop_flag = AtomicBool::new(false);
        let mut sampler = RecordingSampler::new(clock.origin);
        let slot = OverwriteSlot::new(None);
        let ui = FakeUiNotifier::default();

        run_metrics_loop(
            &rx,
            &stop_flag,
            interval,
            &clock,
            Some(&mut sampler),
            &slot,
            &ui,
            &NoopInventoryRescanTrigger,
        );

        assert_eq!(
            sampler.sample_times,
            vec![Duration::ZERO, step, step * 2, step * 3],
            "unexpected sample timestamps for {interval:?}"
        );

        // Exactly 4 recv_timeout waits: 3 full idle intervals + 1 interrupted by Stop.
        let waits = rx.recorded_waits();
        assert_eq!(
            waits,
            vec![
                (Duration::ZERO, step),
                (step, step),
                (step * 2, step),
                (step * 3, step),
            ],
            "worker must sleep the full interval without extra wakeups for {interval:?}"
        );
    }
}

#[test]
fn metrics_worker_backpressure_keeps_latest_snapshot_and_coalesces_notifications() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let ui_reads = Arc::new(Mutex::new(Vec::new()));

    // UI does NOT read during ticks at 0s, 1s, 2s, 3s.
    // UI finally reads at 3.5s, then ignores ticks at 4s and 5s before Stop at 5.5s.
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(3500),
                action: ScriptedAction::ReadSlot(Arc::clone(&slot), Arc::clone(&ui_reads)),
            },
            ScriptedEvent {
                at: Duration::from_millis(5500),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = RecordingSampler::new(clock.origin);
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::OneSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(sampler.sample_times.len(), 6);
    assert_eq!(
        ui.snapshot_count(),
        2,
        "4 unread ticks must coalesce to 1 notification, and 2 post-read ticks to 1 more"
    );

    let reads = ui_reads.lock().unwrap();
    assert_eq!(reads.len(), 1);
    assert_eq!(
        reads[0].as_ref().unwrap().cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 40.0,
            frequency_ghz: MetricValue::Unsupported,
        })
    );

    let final_snapshot = slot
        .read_latest()
        .expect("latest snapshot must remain stored");
    assert_eq!(
        final_snapshot.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 60.0,
            frequency_ghz: MetricValue::Unsupported,
        })
    );
}

#[test]
fn metrics_worker_exits_cleanly_when_command_channel_disconnects() {
    let clock = ManualClock::new();
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![ScriptedEvent {
            at: Duration::from_millis(500),
            action: ScriptedAction::Disconnect,
        }],
    );
    let stop_flag = AtomicBool::new(false);
    let mut sampler = RecordingSampler::new(clock.origin);
    let slot = OverwriteSlot::new(None);
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::TwoSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(sampler.sample_times, vec![Duration::ZERO]);
}

struct FailingSamplerFactory {
    attempts: Arc<AtomicUsize>,
}

impl MetricsSamplerFactory for FailingSamplerFactory {
    type Sampler = RecordingSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Err(MetricsInitError::ChannelSetupFailed(
            "simulated channel setup failure".to_owned(),
        ))
    }
}

#[test]
fn metrics_sampler_init_failure_notifies_once_keeps_slot_none_and_does_not_retry() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    let ui = FakeUiNotifier::with_signal(tx);
    let slot = Arc::new(OverwriteSlot::new(None));

    let mut handle = MetricsWorkerHandle::spawn(
        FailingSamplerFactory {
            attempts: Arc::clone(&attempts),
        },
        MetricsSelection::default(),
        RefreshInterval::OneSec,
        SystemClock,
        Arc::clone(&slot),
        ui.clone(),
        NoopInventoryRescanTrigger,
    );

    rx.recv_timeout(Duration::from_secs(2))
        .expect("worker must emit tray notice on sampler init failure");
    handle.stop();

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "must not retry sampler init"
    );
    assert_eq!(ui.notices().len(), 1, "must emit exactly one tray notice");
    assert_eq!(ui.snapshot_count(), 0);
    assert_eq!(slot.read_latest(), None);
}

struct SucceedingSamplerFactory;

impl MetricsSamplerFactory for SucceedingSamplerFactory {
    type Sampler = RecordingSampler;

    fn create(&self, _selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        Ok(RecordingSampler::new(Instant::now()))
    }
}

#[test]
fn spawned_metrics_worker_publishes_initial_sample_and_stops_immediately() {
    let (tx, rx) = mpsc::channel();
    let ui = FakeUiNotifier::with_signal(tx);
    let slot = Arc::new(OverwriteSlot::new(None));

    let mut handle = MetricsWorkerHandle::spawn(
        SucceedingSamplerFactory,
        MetricsSelection::default(),
        RefreshInterval::FiveSec,
        SystemClock,
        Arc::clone(&slot),
        ui.clone(),
        NoopInventoryRescanTrigger,
    );

    rx.recv_timeout(Duration::from_secs(2))
        .expect("worker must publish initial sample promptly");
    assert!(slot.read_latest().is_some());

    let stop_started = Instant::now();
    handle.stop();
    assert!(
        stop_started.elapsed() < Duration::from_secs(1),
        "stop() must wake recv_timeout(5s) promptly"
    );
}

#[test]
fn metrics_worker_interval_change_takes_effect_immediately_for_future_and_overdue_deadlines() {
    // Timeline:
    // t=0.0s: initial sample (interval=5s, next=5.0s)
    // t=1.5s: SetInterval(2s) -> last(0s) + 2s = 2.0s (future due -> wait 0.5s, sample at 2.0s)
    // t=2.0s: sample #2 (next=4.0s)
    // t=2.4s: SetInterval(5s) -> last(2.0s) + 5s = 7.0s (lengthened -> wait 4.6s)
    // t=4.5s: SetInterval(1s) -> last(2.0s) + 1s = 3.0s <= 4.5s (already overdue -> immediate sample at 4.5s!)
    // t=4.5s: sample #3 (next=5.5s)
    // t=5.5s: sample #4 (next=6.5s)
    // t=6.0s: Stop
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let ui_reads = Arc::new(Mutex::new(Vec::new()));

    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(1500),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::TwoSec,
                )),
            },
            // Read slot right after interval change at 1.6s to verify snapshot was NOT cleared.
            ScriptedEvent {
                at: Duration::from_millis(1600),
                action: ScriptedAction::ReadSlot(Arc::clone(&slot), Arc::clone(&ui_reads)),
            },
            ScriptedEvent {
                at: Duration::from_millis(2400),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::FiveSec,
                )),
            },
            ScriptedEvent {
                at: Duration::from_millis(4500),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::OneSec,
                )),
            },
            ScriptedEvent {
                at: Duration::from_millis(6000),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = RecordingSampler::new(clock.origin);
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.sample_times,
        vec![
            Duration::ZERO,
            Duration::from_millis(2000),
            Duration::from_millis(4500),
            Duration::from_millis(5500),
        ]
    );
    assert_eq!(
        sampler.reset_baseline_calls, 0,
        "interval change must never call reset_baseline"
    );

    let reads = ui_reads.lock().unwrap();
    assert_eq!(reads.len(), 1);
    assert!(
        reads[0].is_some(),
        "interval change must not clear the existing MetricSnapshot"
    );
}

#[test]
fn metrics_worker_selection_change_updates_sampler_before_next_sample_without_reset() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let new_selection = MetricsSelection {
        gpu_id: Some("gpu-1".to_owned()),
        nic_id: Some("nic-eth0".to_owned()),
    };

    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(400),
                action: ScriptedAction::Command(MetricsCommand::UpdateSelection(
                    new_selection.clone(),
                )),
            },
            ScriptedEvent {
                at: Duration::from_millis(1500),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = RecordingSampler::new(clock.origin);
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::OneSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.sample_times,
        vec![Duration::ZERO, Duration::from_secs(1)]
    );
    assert_eq!(
        sampler.sampled_selections,
        vec![MetricsSelection::default(), new_selection.clone()]
    );
    assert_eq!(sampler.selection_updates.len(), 1);
    assert_eq!(sampler.selection_updates[0].1, new_selection);
    assert_eq!(sampler.reset_baseline_calls, 0);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SamplerCall {
    ResetBaseline,
    Sample {
        at: Duration,
        differential_ready: bool,
    },
    UpdateSelection(MetricsSelection),
    RefreshDevices {
        at: Duration,
    },
}

/// Contract-faithful fake sampler modeling `C-01@v1` differential baseline
/// behavior: the first sample after startup or `reset_baseline()` returns
/// `Unsupported` for differential metrics (`cpu`, `disk`, `network`) while
/// instantaneous `memory` stays `Available`; subsequent strictly-forward
/// samples return `Available` differential metrics.
struct DifferentialSampler {
    origin: Instant,
    clock: ManualClock,
    last_sample_at: Option<Instant>,
    calls: Vec<SamplerCall>,
    seq: u32,
}

impl DifferentialSampler {
    fn new(clock: ManualClock) -> Self {
        Self {
            origin: clock.origin,
            clock,
            last_sample_at: None,
            calls: Vec::new(),
            seq: 0,
        }
    }
}

impl MetricsSampling for DifferentialSampler {
    fn sample(&mut self, now: Instant) -> MetricSnapshot {
        self.seq += 1;
        let dt_valid = match self.last_sample_at {
            None => false,
            Some(prev) => now
                .checked_duration_since(prev)
                .is_some_and(|dt| !dt.is_zero()),
        };
        if self.last_sample_at.is_none() || dt_valid {
            self.last_sample_at = Some(now);
        }
        let at = now.duration_since(self.origin);
        self.calls.push(SamplerCall::Sample {
            at,
            differential_ready: dt_valid,
        });

        let memory = MetricValue::Available(MemoryMetrics {
            used_bytes: 8 * 1024 * 1024 * 1024,
            total_bytes: 16 * 1024 * 1024 * 1024,
            usage_percent: 50.0,
        });

        if dt_valid {
            MetricSnapshot {
                cpu: MetricValue::Available(CpuMetrics {
                    usage_percent: (self.seq as f32) * 5.0,
                    frequency_ghz: MetricValue::Available(3.6),
                }),
                memory,
                gpu: MetricValue::Unsupported,
                disk: MetricValue::Available(DiskMetrics {
                    read_bytes_per_sec: 1024,
                    write_bytes_per_sec: 2048,
                }),
                network: MetricValue::Available(NetworkMetrics {
                    download_bytes_per_sec: 4096,
                    upload_bytes_per_sec: 512,
                }),
                available_gpus: Vec::new(),
                available_nics: Vec::new(),
            }
        } else {
            MetricSnapshot {
                cpu: MetricValue::Unsupported,
                memory,
                gpu: MetricValue::Unsupported,
                disk: MetricValue::Unsupported,
                network: MetricValue::Unsupported,
                available_gpus: Vec::new(),
                available_nics: Vec::new(),
            }
        }
    }

    fn reset_baseline(&mut self) {
        self.last_sample_at = None;
        self.calls.push(SamplerCall::ResetBaseline);
    }

    fn update_selection(&mut self, selection: MetricsSelection) {
        let _ = self.clock.elapsed();
        self.calls.push(SamplerCall::UpdateSelection(selection));
    }

    fn refresh_devices(&mut self) {
        self.calls.push(SamplerCall::RefreshDevices {
            at: self.clock.elapsed(),
        });
    }
}

#[derive(Clone)]
struct RecordingRescanTrigger {
    clock: ManualClock,
    calls: Arc<Mutex<Vec<Duration>>>,
}

impl RecordingRescanTrigger {
    fn new(clock: ManualClock) -> Self {
        Self {
            clock,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> Vec<Duration> {
        self.calls.lock().unwrap().clone()
    }
}

impl InventoryRescanTrigger for RecordingRescanTrigger {
    fn request_full_scan(&self) {
        self.calls.lock().unwrap().push(self.clock.elapsed());
    }
}

#[test]
fn power_pause_enters_wait_forever_and_resume_warmup_restarts_cadence() {
    assert_eq!(RESUME_WARMUP_DELAY, Duration::from_millis(250));

    for interval in [
        RefreshInterval::OneSec,
        RefreshInterval::TwoSec,
        RefreshInterval::FiveSec,
    ] {
        let step = interval.as_duration();
        let clock = ManualClock::new();
        let slot = Arc::new(OverwriteSlot::new(None));
        let ui_reads = Arc::new(Mutex::new(Vec::new()));

        let pause_at = step + Duration::from_millis(400);
        let resume_at = pause_at + Duration::from_secs(600);
        let warmup_done_at = resume_at + RESUME_WARMUP_DELAY;
        let stop_at = warmup_done_at + step * 2 + Duration::from_millis(100);

        let rx = ScriptedChannel::new(
            clock.clone(),
            vec![
                // Read before pause so notification coalescing starts fresh.
                ScriptedEvent {
                    at: step + Duration::from_millis(100),
                    action: ScriptedAction::ReadSlot(Arc::clone(&slot), Arc::clone(&ui_reads)),
                },
                // Enter power pause.
                ScriptedEvent {
                    at: pause_at,
                    action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
                },
                // Resume 10 minutes later.
                ScriptedEvent {
                    at: resume_at,
                    action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
                },
                // Read the immediate baseline snapshot 50ms after resume (before +250ms).
                ScriptedEvent {
                    at: resume_at + Duration::from_millis(50),
                    action: ScriptedAction::ReadSlot(Arc::clone(&slot), Arc::clone(&ui_reads)),
                },
                // Read the +250ms real snapshot 50ms after warmup completes.
                ScriptedEvent {
                    at: warmup_done_at + Duration::from_millis(50),
                    action: ScriptedAction::ReadSlot(Arc::clone(&slot), Arc::clone(&ui_reads)),
                },
                ScriptedEvent {
                    at: stop_at,
                    action: ScriptedAction::Command(MetricsCommand::Stop),
                },
            ],
        );

        let stop_flag = AtomicBool::new(false);
        let mut sampler = DifferentialSampler::new(clock.clone());
        let ui = FakeUiNotifier::default();

        run_metrics_loop(
            &rx,
            &stop_flag,
            interval,
            &clock,
            Some(&mut sampler),
            &slot,
            &ui,
            &NoopInventoryRescanTrigger,
        );

        // Exact call sequence:
        // t=0 (initial baseline), t=step (normal), [PAUSE 600s -> ZERO calls],
        // t=resume: ResetBaseline -> Sample(baseline),
        // t=resume+250ms: Sample(real),
        // t=resume+250ms+step, t=resume+250ms+2*step.
        assert_eq!(
            sampler.calls,
            vec![
                SamplerCall::Sample {
                    at: Duration::ZERO,
                    differential_ready: false,
                },
                SamplerCall::Sample {
                    at: step,
                    differential_ready: true,
                },
                SamplerCall::ResetBaseline,
                SamplerCall::Sample {
                    at: resume_at,
                    differential_ready: false,
                },
                SamplerCall::Sample {
                    at: warmup_done_at,
                    differential_ready: true,
                },
                SamplerCall::Sample {
                    at: warmup_done_at + step,
                    differential_ready: true,
                },
                SamplerCall::Sample {
                    at: warmup_done_at + step * 2,
                    differential_ready: true,
                },
            ],
            "unexpected sampler call sequence for {interval:?}"
        );

        // Pause must enter WaitStrategy::Forever exactly once at `pause_at`.
        assert_eq!(
            rx.recorded_forever_waits(),
            vec![pause_at],
            "pause must wait via WaitStrategy::Forever for {interval:?}"
        );

        // Timed waits must include ZERO waits during the 600s pause, followed by
        // the 250ms warmup wait and then full-interval waits starting from `warmup_done_at`.
        assert_eq!(
            rx.recorded_waits(),
            vec![
                (Duration::ZERO, step),
                (step, step),
                (resume_at, RESUME_WARMUP_DELAY),
                (warmup_done_at, step),
                (warmup_done_at + step, step),
                (warmup_done_at + step * 2, step),
            ],
            "unexpected timed waits for {interval:?}"
        );

        // Verify published snapshots observed by UI:
        // reads[1] = immediate baseline sample (differential Unsupported, memory Available)
        // reads[2] = +250ms real sample (differential Available)
        let reads = ui_reads.lock().unwrap();
        assert_eq!(reads.len(), 3);

        let baseline_snap = reads[1]
            .as_ref()
            .expect("baseline snapshot must be published immediately on resume");
        assert_eq!(baseline_snap.cpu, MetricValue::Unsupported);
        assert_eq!(baseline_snap.disk, MetricValue::Unsupported);
        assert_eq!(baseline_snap.network, MetricValue::Unsupported);
        assert!(matches!(baseline_snap.memory, MetricValue::Available(_)));

        let real_snap = reads[2]
            .as_ref()
            .expect("+250ms real snapshot must be published after warmup");
        assert!(matches!(real_snap.cpu, MetricValue::Available(_)));
        assert!(matches!(real_snap.disk, MetricValue::Available(_)));
        assert!(matches!(real_snap.network, MetricValue::Available(_)));
    }
}

#[test]
fn metrics_worker_state_paused_returns_wait_forever_and_ignores_spurious_timeout() {
    let clock = ManualClock::new();
    let mut state = MetricsWorkerState::new(RefreshInterval::OneSec, clock.now());
    let mut sampler = DifferentialSampler::new(clock.clone());
    let slot = OverwriteSlot::new(None);
    let ui = FakeUiNotifier::default();

    assert_eq!(
        state.on_command(
            MetricsCommand::SetPowerPaused(true),
            clock.now(),
            Some(&mut sampler),
            &slot,
            &ui,
            &NoopInventoryRescanTrigger,
        ),
        WorkerFlow::Continue
    );
    assert_eq!(state.next_wait(clock.now()), WaitStrategy::Forever);

    clock.advance(Duration::from_secs(300));
    assert_eq!(state.next_wait(clock.now()), WaitStrategy::Forever);

    // Defensive invariant: even a spurious on_timeout while paused never samples.
    state.on_timeout(
        clock.now(),
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );
    assert!(sampler.calls.is_empty());
    assert_eq!(ui.snapshot_count(), 0);
}

#[test]
fn repause_mid_warmup_cancels_warmup_and_next_resume_restarts_full_warmup() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));

    // Timeline:
    // t=0.0s: initial sample
    // t=0.5s: pause #1 -> WaitStrategy::Forever
    // t=10.0s: resume #1 -> reset_baseline + baseline sample, warmup deadline = 10.25s
    // t=10.1s: pause #2 mid-warmup! -> cancels 10.25s warmup, back to WaitStrategy::Forever
    // t=20.0s: resume #2 -> fresh reset_baseline + baseline sample, warmup deadline = 20.25s
    // t=20.25s: real sample, next cadence = 22.25s (2s interval)
    // t=22.25s: regular sample
    // t=23.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(500),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(10),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_100),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(20),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(23),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::TwoSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(10),
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(20),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(20_250),
                differential_ready: true,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(22_250),
                differential_ready: true,
            },
        ]
    );
    assert_eq!(
        rx.recorded_forever_waits(),
        vec![Duration::from_millis(500), Duration::from_millis(10_100)]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(2)),
            (Duration::from_secs(10), RESUME_WARMUP_DELAY),
            (Duration::from_secs(20), RESUME_WARMUP_DELAY),
            (Duration::from_millis(20_250), Duration::from_secs(2)),
            (Duration::from_millis(22_250), Duration::from_secs(2)),
        ]
    );
}

#[test]
fn interval_and_selection_changes_while_paused_apply_without_sampling_or_timer_wakeups() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let new_selection = MetricsSelection {
        gpu_id: Some("gpu-2".to_owned()),
        nic_id: Some("nic-wifi".to_owned()),
    };

    // Timeline:
    // t=0s: initial sample (interval=5s)
    // t=1s: pause -> WaitStrategy::Forever
    // t=50s: SetInterval(1s) while paused -> stays WaitStrategy::Forever, NO sample
    // t=100s: UpdateSelection while paused -> applied to sampler, stays WaitStrategy::Forever, NO sample
    // t=200s: resume -> reset_baseline + immediate baseline sample (using new_selection), +250ms real sample,
    //         then regular 1s cadence (201.25s, 202.25s)
    // t=202.5s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_secs(1),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(50),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::OneSec,
                )),
            },
            ScriptedEvent {
                at: Duration::from_secs(100),
                action: ScriptedAction::Command(MetricsCommand::UpdateSelection(
                    new_selection.clone(),
                )),
            },
            ScriptedEvent {
                at: Duration::from_secs(200),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(202_500),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::UpdateSelection(new_selection),
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(200),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(200_250),
                differential_ready: true,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(201_250),
                differential_ready: true,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(202_250),
                differential_ready: true,
            },
        ]
    );
    // Entered WaitStrategy::Forever at 1s, and re-entered it immediately after each
    // config command at 50s and 100s with ZERO timed waits during pause.
    assert_eq!(
        rx.recorded_forever_waits(),
        vec![
            Duration::from_secs(1),
            Duration::from_secs(50),
            Duration::from_secs(100),
        ]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(5)),
            (Duration::from_secs(200), RESUME_WARMUP_DELAY),
            (Duration::from_millis(200_250), Duration::from_secs(1)),
            (Duration::from_millis(201_250), Duration::from_secs(1)),
            (Duration::from_millis(202_250), Duration::from_secs(1)),
        ]
    );
}

#[test]
fn interval_change_mid_warmup_preserves_250ms_deadline_and_applies_to_subsequent_cadence() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));

    // Timeline:
    // t=0s: initial sample (interval=1s)
    // t=0.4s: pause
    // t=10.0s: resume -> baseline sample, warmup deadline = 10.25s
    // t=10.1s: SetInterval(5s) mid-warmup -> remaining warmup wait must stay 150ms (still 10.25s!)
    // t=10.25s: real warmup sample -> subsequent cadence uses 5s (next = 15.25s)
    // t=15.25s: regular sample
    // t=16.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(400),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(10),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_100),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::FiveSec,
                )),
            },
            ScriptedEvent {
                at: Duration::from_secs(16),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::OneSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(10),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(10_250),
                differential_ready: true,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(15_250),
                differential_ready: true,
            },
        ]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(1)),
            (Duration::from_secs(10), Duration::from_millis(250)),
            (Duration::from_millis(10_100), Duration::from_millis(150)),
            (Duration::from_millis(10_250), Duration::from_secs(5)),
            (Duration::from_millis(15_250), Duration::from_secs(5)),
        ]
    );
}

#[test]
fn duplicate_pause_and_resume_commands_are_ignored_in_all_phases() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));

    // Timeline:
    // t=0.0s: initial sample (interval=2s)
    // t=0.5s: redundant resume while Running -> ignored (no reset_baseline, next stays 2.0s)
    // t=2.0s: normal sample
    // t=2.5s: pause -> Paused
    // t=5.0s: redundant pause while Paused -> ignored (stays WaitStrategy::Forever)
    // t=10.0s: resume -> reset_baseline + immediate baseline sample, deadline=10.25s
    // t=10.1s: redundant resume mid-warmup -> ignored (no second reset_baseline, deadline stays 10.25s)
    // t=10.25s: real warmup sample, next=12.25s
    // t=11.0s: redundant resume while Running again -> ignored
    // t=12.25s: regular sample
    // t=12.5s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(500),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(2_500),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(5),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(10),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_100),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(11),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(12_500),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::TwoSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_secs(2),
                differential_ready: true,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(10),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(10_250),
                differential_ready: true,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(12_250),
                differential_ready: true,
            },
        ]
    );
    assert_eq!(
        rx.recorded_forever_waits(),
        vec![Duration::from_millis(2_500), Duration::from_secs(5)]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(2)),
            (Duration::from_millis(500), Duration::from_millis(1_500)),
            (Duration::from_secs(2), Duration::from_secs(2)),
            (Duration::from_secs(10), Duration::from_millis(250)),
            (Duration::from_millis(10_100), Duration::from_millis(150)),
            (Duration::from_millis(10_250), Duration::from_secs(2)),
            (Duration::from_secs(11), Duration::from_millis(1_250)),
            (Duration::from_millis(12_250), Duration::from_secs(2)),
        ]
    );
}

#[test]
fn spawned_metrics_worker_stops_promptly_while_paused() {
    let (tx, rx) = mpsc::channel();
    let ui = FakeUiNotifier::with_signal(tx);
    let slot = Arc::new(OverwriteSlot::new(None));

    let mut handle = MetricsWorkerHandle::spawn(
        SucceedingSamplerFactory,
        MetricsSelection::default(),
        RefreshInterval::FiveSec,
        SystemClock,
        Arc::clone(&slot),
        ui,
        NoopInventoryRescanTrigger,
    );

    rx.recv_timeout(Duration::from_secs(2))
        .expect("worker must publish initial sample promptly");
    handle.set_power_paused(true);

    let stop_started = Instant::now();
    handle.stop();
    assert!(
        stop_started.elapsed() < Duration::from_secs(1),
        "stop() must wake a paused worker blocked in WaitStrategy::Forever promptly"
    );
}

#[test]
fn device_change_debounce_fires_once_at_exact_2s_and_not_at_1999ms() {
    assert_eq!(DEVICE_CHANGE_DEBOUNCE, Duration::from_secs(2));

    let clock = ManualClock::new();
    let mut state = MetricsWorkerState::new(RefreshInterval::FiveSec, clock.now());
    let mut sampler = DifferentialSampler::new(clock.clone());
    let slot = OverwriteSlot::new(None);
    let ui = FakeUiNotifier::default();
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Initial sample at t=0s -> next_sample_at = 5s.
    state.on_timeout(clock.now(), Some(&mut sampler), &slot, &ui, &rescan);

    // DeviceTopologyChanged at t=0.5s -> debounce deadline = 2.5s.
    clock.advance(Duration::from_millis(500));
    assert_eq!(
        state.on_command(
            MetricsCommand::DeviceTopologyChanged,
            clock.now(),
            Some(&mut sampler),
            &slot,
            &ui,
            &rescan,
        ),
        WorkerFlow::Continue
    );
    assert_eq!(
        state.next_wait(clock.now()),
        WaitStrategy::Timeout(Duration::from_secs(2))
    );

    // Advance 1.999s (t=2.499s): 1ms still remaining, must NOT fire yet.
    clock.advance(Duration::from_millis(1_999));
    assert_eq!(
        state.next_wait(clock.now()),
        WaitStrategy::Timeout(Duration::from_millis(1))
    );
    state.on_timeout(clock.now(), Some(&mut sampler), &slot, &ui, &rescan);
    assert!(rescan.calls().is_empty());
    assert!(
        !sampler
            .calls
            .iter()
            .any(|c| matches!(c, SamplerCall::RefreshDevices { .. })),
        "refresh_devices must not fire at 1.999s"
    );

    // Advance final 1ms (t=2.500s): exact 2s quiet window expires -> fires ONCE.
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        state.next_wait(clock.now()),
        WaitStrategy::Timeout(Duration::ZERO)
    );
    state.on_timeout(clock.now(), Some(&mut sampler), &slot, &ui, &rescan);

    assert_eq!(rescan.calls(), vec![Duration::from_millis(2_500)]);
    assert_eq!(
        sampler
            .calls
            .iter()
            .filter(|c| matches!(c, SamplerCall::RefreshDevices { .. }))
            .cloned()
            .collect::<Vec<_>>(),
        vec![SamplerCall::RefreshDevices {
            at: Duration::from_millis(2_500),
        }]
    );

    // Regular 5s sampling cadence remains untouched (next_sample_at = 5.0s -> 2.5s remaining).
    assert_eq!(
        state.next_wait(clock.now()),
        WaitStrategy::Timeout(Duration::from_millis(2_500))
    );
}

#[test]
fn device_change_debounce_burst_resets_window_without_max_wait_cap() {
    // Burst spanning > 5s total with gaps < 2s (0.5s, 2.0s, 3.5s, 5.0s, 6.2s):
    // must NOT fire during the burst (no max-wait cap), and must fire ONCE at
    // 6.2s + 2.0s = 8.2s while regular 5s sampling continues unaffected at 0s, 5s, 10s.
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(500),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(2_000),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(3_500),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(5_000),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(6_200),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_500),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &rescan,
    );

    assert_eq!(rescan.calls(), vec![Duration::from_millis(8_200)]);
    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_secs(5),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(8_200),
            },
            SamplerCall::Sample {
                at: Duration::from_secs(10),
                differential_ready: true,
            },
        ]
    );
}

#[test]
fn device_change_during_pause_causes_zero_wakeups_and_fires_after_resume_warmup() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Timeline:
    // t=0.0s: initial sample (interval=5s)
    // t=1.0s: pause -> WaitStrategy::Forever
    // t=60.0s, t=120.0s: DeviceTopologyChanged during pause -> zero timed waits, zero refreshes
    // t=300.0s: resume -> reset_baseline + baseline sample, warmup deadline=300.25s
    // t=300.25s: real warmup sample published -> THEN deferred refresh_devices + inventory scan
    // t=301.0s: new DeviceTopologyChanged while Running -> normal 2s trailing window (303.0s)
    // t=303.0s: second refresh_devices + inventory scan
    // t=304.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_secs(1),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(60),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(120),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(300),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(301),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(304),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &rescan,
    );

    assert_eq!(
        rescan.calls(),
        vec![Duration::from_millis(300_250), Duration::from_secs(303)]
    );
    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(300),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(300_250),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(300_250),
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_secs(303),
            },
        ]
    );
    // Pause entered WaitStrategy::Forever at 1s and stayed in WaitStrategy::Forever
    // immediately after each paused DeviceTopologyChanged (60s, 120s) with ZERO timed waits.
    assert_eq!(
        rx.recorded_forever_waits(),
        vec![
            Duration::from_secs(1),
            Duration::from_secs(60),
            Duration::from_secs(120),
        ]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(5)),
            (Duration::from_secs(300), RESUME_WARMUP_DELAY),
            (Duration::from_millis(300_250), Duration::from_secs(5)),
            (Duration::from_secs(301), DEVICE_CHANGE_DEBOUNCE),
            (Duration::from_secs(303), Duration::from_millis(2_250)),
        ]
    );
}

#[test]
fn armed_debounce_interrupted_by_pause_cancels_timer_and_fires_after_resume_warmup() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Timeline:
    // t=0.0s: initial sample (interval=5s)
    // t=0.5s: DeviceTopologyChanged -> arms 2s debounce (deadline=2.5s)
    // t=1.2s: SetPowerPaused(true) -> cancels 2.5s timer, preserves pending flag, WaitStrategy::Forever
    // t=301.2s: SetPowerPaused(false) -> warmup until 301.45s
    // t=301.45s: real warmup sample -> deferred refresh_devices + inventory scan
    // t=302.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(500),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(1_200),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_millis(301_200),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(302),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &rescan,
    );

    assert_eq!(rescan.calls(), vec![Duration::from_millis(301_450)]);
    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_millis(301_200),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(301_450),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(301_450),
            },
        ]
    );
    assert_eq!(
        rx.recorded_forever_waits(),
        vec![Duration::from_millis(1_200)]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(5)),
            (Duration::from_millis(500), DEVICE_CHANGE_DEBOUNCE),
            (Duration::from_millis(301_200), RESUME_WARMUP_DELAY),
            (Duration::from_millis(301_450), Duration::from_secs(5)),
        ]
    );
}

#[test]
fn device_change_mid_warmup_stays_deferred_until_warmup_completes_and_survives_repause() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Timeline:
    // t=0.0s: initial sample (interval=5s)
    // t=0.5s: pause #1
    // t=10.0s: resume #1 -> WarmingUp (deadline=10.25s, pending=false)
    // t=10.1s: DeviceTopologyChanged mid-warmup -> pending=true (wait remains 150ms until 10.25s)
    // t=10.15s: pause #2 mid-warmup -> Paused (pending stays true!)
    // t=20.0s: resume #2 -> WarmingUp (deadline=20.25s, pending=true)
    // t=20.25s: real warmup sample -> deferred refresh_devices + inventory scan fires ONCE
    // t=21.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(500),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(10),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_100),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_150),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(20),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(21),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &rescan,
    );

    assert_eq!(rescan.calls(), vec![Duration::from_millis(20_250)]);
    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(10),
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(20),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(20_250),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(20_250),
            },
        ]
    );
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::ZERO, Duration::from_secs(5)),
            (Duration::from_secs(10), RESUME_WARMUP_DELAY),
            (Duration::from_millis(10_100), Duration::from_millis(150)),
            (Duration::from_secs(20), RESUME_WARMUP_DELAY),
            (Duration::from_millis(20_250), Duration::from_secs(5)),
        ]
    );
}

#[test]
fn coincident_debounce_and_sample_refreshes_before_sampling_and_interval_change_preserves_debounce()
{
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Timeline:
    // t=0.0s: initial sample (interval=2s, next_sample=2.0s)
    // t=0.0s: DeviceTopologyChanged (debounce=2.0s, coincident with next_sample=2.0s!)
    // t=2.0s: RefreshDevices + rescan BEFORE Sample(2.0s), next_sample=4.0s
    // t=2.5s: DeviceTopologyChanged (debounce=4.5s)
    // t=3.5s: SetInterval(1s) -> last(2.0s)+1.0s=3.0s <= 3.5s (overdue -> immediate sample at 3.5s, next_sample=4.5s)
    //         debounce deadline=4.5s must remain armed!
    // t=4.5s: RefreshDevices + rescan BEFORE Sample(4.5s)
    // t=5.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::ZERO,
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(2_500),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(3_500),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::OneSec,
                )),
            },
            ScriptedEvent {
                at: Duration::from_secs(5),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::TwoSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &rescan,
    );

    // Note: at t=0.0s `try_recv()` delivers DeviceTopologyChanged before the
    // initial sample at t=0.0s, so t=0.0s still samples immediately and arms debounce=2.0s!
    assert_eq!(
        rescan.calls(),
        vec![Duration::from_secs(2), Duration::from_millis(4_500)]
    );
    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_secs(2),
            },
            SamplerCall::Sample {
                at: Duration::from_secs(2),
                differential_ready: true,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(3_500),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(4_500),
            },
            SamplerCall::Sample {
                at: Duration::from_millis(4_500),
                differential_ready: true,
            },
        ]
    );
}

#[test]
fn bounded_command_channel_reports_disconnected_when_receiver_drops() {
    let (tx, rx) = bounded_command_channel::<MetricsCommand>(2);
    drop(rx);
    assert_eq!(
        tx.try_send(MetricsCommand::DeviceTopologyChanged),
        Err(BoundedSendError::Disconnected(
            MetricsCommand::DeviceTopologyChanged
        ))
    );
    assert_eq!(
        tx.try_send_coalescing_tail(MetricsCommand::DeviceTopologyChanged),
        Err(BoundedSendError::Disconnected(
            MetricsCommand::DeviceTopologyChanged
        ))
    );

    // Also verify ClockCommandReceiver marks disconnected on drop.
    let (tx2, rx2) = bounded_command_channel::<MetricsCommand>(2);
    let clock = ManualClock::new();
    let clocked_rx = rx2.with_clock(&clock);
    drop(clocked_rx);
    assert_eq!(
        tx2.try_send_coalescing_tail(MetricsCommand::DeviceTopologyChanged),
        Err(BoundedSendError::Disconnected(
            MetricsCommand::DeviceTopologyChanged
        ))
    );
}

#[test]
fn bounded_command_channel_coalesces_consecutive_device_changes_without_losing_order() {
    let (tx, rx) = bounded_command_channel::<MetricsCommand>(4);
    let clock = ManualClock::new();
    let clocked_rx = rx.with_clock(&clock);

    // Burst of 100 consecutive DeviceTopologyChanged commands occupies only 1 slot.
    for _ in 0..100 {
        tx.try_send_coalescing_tail(MetricsCommand::DeviceTopologyChanged)
            .expect("coalesced burst must not overflow bounded channel");
    }
    // Subsequent distinct commands still fit and preserve exact FIFO ordering.
    tx.try_send(MetricsCommand::SetPowerPaused(true)).unwrap();
    tx.try_send_coalescing_tail(MetricsCommand::DeviceTopologyChanged)
        .unwrap();
    tx.try_send_coalescing_tail(MetricsCommand::DeviceTopologyChanged)
        .unwrap();
    tx.try_send(MetricsCommand::Stop).unwrap();

    assert_eq!(
        clocked_rx.try_recv(),
        TryRecvOutcome::Message(MetricsCommand::DeviceTopologyChanged)
    );
    assert_eq!(
        clocked_rx.try_recv(),
        TryRecvOutcome::Message(MetricsCommand::SetPowerPaused(true))
    );
    assert_eq!(
        clocked_rx.try_recv(),
        TryRecvOutcome::Message(MetricsCommand::DeviceTopologyChanged)
    );
    assert_eq!(
        clocked_rx.try_recv(),
        TryRecvOutcome::Message(MetricsCommand::Stop)
    );
    assert_eq!(clocked_rx.try_recv(), TryRecvOutcome::Empty);
}

#[test]
fn device_change_mid_warmup_preserves_2s_trailing_window_and_collapses_post_resume_burst() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Timeline:
    // t=0.0s: initial sample (interval=5s)
    // t=0.5s: pause -> WaitStrategy::Forever
    // t=5.0s: pause-time DeviceTopologyChanged -> deferred_from_pause=true
    // t=10.0s: resume #1 -> WarmingUp (deadline=10.25s, deferred_from_pause=true, debounce=None)
    // t=10.1s: fresh DeviceTopologyChanged mid-WarmingUp -> clears deferred_from_pause,
    //          arms trailing debounce_deadline=12.1s (must NOT fire at 10.25s!)
    // t=10.25s: real warmup sample publishes -> transitions to Running(next=15.25s, debounce=12.1s)
    // t=10.6s: follow-up DeviceTopologyChanged in Running -> restarts trailing debounce=12.6s
    // t=12.6s: trailing 2s quiet window expires -> fires ONE refresh_devices + ONE inventory scan
    // t=13.0s: pause #2
    // t=20.0s: resume #2 -> WarmingUp (deadline=20.25s, deferred_from_pause=false, debounce=None)
    // t=20.1s: fresh DeviceTopologyChanged mid-WarmingUp (no follow-up burst) -> debounce=22.1s
    // t=20.25s: real warmup sample publishes -> transitions to Running(next=25.25s, debounce=22.1s)
    // t=22.1s: trailing 2s quiet window expires -> fires ONE refresh_devices + ONE inventory scan
    // t=23.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_millis(500),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(5),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(10),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_100),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_600),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(13),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(20),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_millis(20_100),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(23),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let mut sampler = DifferentialSampler::new(clock.clone());
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::FiveSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &rescan,
    );

    assert_eq!(
        rescan.calls(),
        vec![Duration::from_millis(12_600), Duration::from_millis(22_100)]
    );
    assert_eq!(
        sampler.calls,
        vec![
            SamplerCall::Sample {
                at: Duration::ZERO,
                differential_ready: false,
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(10),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(10_250),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(12_600),
            },
            SamplerCall::ResetBaseline,
            SamplerCall::Sample {
                at: Duration::from_secs(20),
                differential_ready: false,
            },
            SamplerCall::Sample {
                at: Duration::from_millis(20_250),
                differential_ready: true,
            },
            SamplerCall::RefreshDevices {
                at: Duration::from_millis(22_100),
            },
        ]
    );
}

#[test]
fn device_topology_changed_after_sampler_init_failure_still_debounces_inventory_and_defers_pause() {
    use std::sync::{Condvar, MutexGuard};

    struct ClockInner {
        origin: Instant,
        elapsed: Duration,
        waiters: Vec<Arc<Condvar>>,
        recorded_waits: Vec<(Duration, Duration)>,
        last_target: Option<Instant>,
    }

    #[derive(Clone)]
    struct TestManualClock {
        state: Arc<Mutex<ClockInner>>,
        waiter_entered: Arc<Condvar>,
    }

    impl TestManualClock {
        fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(ClockInner {
                    origin: Instant::now(),
                    elapsed: Duration::ZERO,
                    waiters: Vec::new(),
                    recorded_waits: Vec::new(),
                    last_target: None,
                })),
                waiter_entered: Arc::new(Condvar::new()),
            }
        }

        fn advance(&self, delta: Duration) {
            let waiters = {
                let mut guard = self.state.lock().unwrap();
                guard.elapsed += delta;
                guard.waiters.clone()
            };
            for cvar in waiters {
                cvar.notify_all();
            }
        }

        fn wait_for_recorded_wait_count(&self, expected: usize) {
            let mut guard = self.state.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while guard.recorded_waits.len() < expected {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "timed out waiting for {expected} recorded waits (got {:?})",
                    guard.recorded_waits
                );
                let (next_guard, _) = self.waiter_entered.wait_timeout(guard, remaining).unwrap();
                guard = next_guard;
            }
        }

        fn recorded_waits(&self) -> Vec<(Duration, Duration)> {
            self.state.lock().unwrap().recorded_waits.clone()
        }

        fn with_frozen_clock(&self, f: impl FnOnce()) {
            let _guard = self.state.lock().unwrap();
            f();
        }
    }

    impl Clock for TestManualClock {
        fn now(&self) -> Instant {
            let guard = self.state.lock().unwrap();
            guard.origin + guard.elapsed
        }

        fn wait_until<'a, T>(
            &self,
            cvar: &Arc<Condvar>,
            guard: MutexGuard<'a, T>,
            deadline: Instant,
        ) -> MutexGuard<'a, T> {
            {
                let mut st = self.state.lock().unwrap();
                let now = st.origin + st.elapsed;
                if now >= deadline {
                    return guard;
                }
                let elapsed = st.elapsed;
                let timeout = deadline.saturating_duration_since(now);
                if st.last_target != Some(deadline) {
                    st.recorded_waits.push((elapsed, timeout));
                    st.last_target = Some(deadline);
                }
                if !st
                    .waiters
                    .iter()
                    .any(|existing| Arc::ptr_eq(existing, cvar))
                {
                    st.waiters.push(Arc::clone(cvar));
                }
                self.waiter_entered.notify_all();
            }
            let (next_guard, _) = cvar
                .wait_timeout(guard, Duration::from_millis(5))
                .unwrap_or_else(|err| err.into_inner());
            next_guard
        }
    }

    struct ChannelRescanTrigger {
        clock: TestManualClock,
        tx: mpsc::Sender<Duration>,
    }

    impl InventoryRescanTrigger for ChannelRescanTrigger {
        fn request_full_scan(&self) {
            let elapsed = self.clock.state.lock().unwrap().elapsed;
            let _ = self.tx.send(elapsed);
        }
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let (notice_tx, notice_rx) = mpsc::channel();
    let (rescan_tx, rescan_rx) = mpsc::channel();
    let ui = FakeUiNotifier::with_signal(notice_tx);
    let slot = Arc::new(OverwriteSlot::new(None));
    let clock = TestManualClock::new();

    let mut handle = MetricsWorkerHandle::spawn(
        FailingSamplerFactory {
            attempts: Arc::clone(&attempts),
        },
        MetricsSelection::default(),
        RefreshInterval::OneSec,
        clock.clone(),
        Arc::clone(&slot),
        ui.clone(),
        ChannelRescanTrigger {
            clock: clock.clone(),
            tx: rescan_tx,
        },
    );

    notice_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker must emit tray notice on sampler init failure");

    // Idle degraded worker must schedule zero sampling timers.
    assert!(clock.recorded_waits().is_empty());

    // SetInterval and UpdateSelection must be safe no-ops without starting timers.
    handle.set_interval(RefreshInterval::FiveSec);
    handle.update_selection(MetricsSelection {
        gpu_id: Some("gpu-0".to_owned()),
        nic_id: None,
    });

    // DeviceTopologyChanged burst arms and restarts the trailing 2s debounce window.
    clock.advance(Duration::from_millis(500));
    clock.with_frozen_clock(|| {
        for _ in 0..8 {
            handle.notify_device_topology_changed();
        }
    });
    clock.wait_for_recorded_wait_count(1);
    assert_eq!(
        clock.recorded_waits()[0],
        (Duration::from_millis(500), DEVICE_CHANGE_DEBOUNCE)
    );

    // At 1.999s after burst: must NOT have fired yet.
    clock.advance(Duration::from_millis(1_999));
    assert!(rescan_rx.try_recv().is_err());

    // At exact 2.000s (t=2.500s): fires ONE inventory rescan.
    clock.advance(Duration::from_millis(1));
    let first_rescan_at = rescan_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("degraded worker must fire debounced inventory rescan at 2s");
    assert_eq!(first_rescan_at, Duration::from_millis(2_500));
    assert!(rescan_rx.try_recv().is_err());

    // Power pause defers DeviceTopologyChanged with zero timed waits and triggers immediately on resume.
    clock.advance(Duration::from_secs(1)); // t=3.5s
    handle.set_power_paused(true);
    handle.notify_device_topology_changed();
    clock.advance(Duration::from_secs(60)); // t=63.5s
    assert!(rescan_rx.try_recv().is_err());
    assert_eq!(
        clock.recorded_waits().len(),
        1,
        "paused degraded worker must schedule zero timers"
    );

    handle.set_power_paused(false);
    let second_rescan_at = rescan_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("degraded worker must trigger deferred inventory rescan immediately on resume");
    assert_eq!(second_rescan_at, Duration::from_millis(63_500));
    assert_eq!(
        clock.recorded_waits().len(),
        1,
        "degraded resume must not arm a 250ms sampler warmup timer"
    );

    handle.stop();

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "must never retry sampler init"
    );
    assert_eq!(ui.notices().len(), 1, "must emit exactly one tray notice");
    assert_eq!(ui.snapshot_count(), 0);
    assert_eq!(slot.read_latest(), None);
}

#[test]
fn degraded_debounce_only_loop_has_zero_idle_timers_and_handles_pause_and_bursts() {
    let clock = ManualClock::new();
    let slot = Arc::new(OverwriteSlot::new(None));
    let rescan = RecordingRescanTrigger::new(clock.clone());

    // Timeline (sampler = None):
    // t=0.0s: enters WaitStrategy::Forever (zero sampling timers!)
    // t=1.0s: SetInterval(5s) -> safe no-op, stays WaitStrategy::Forever
    // t=2.0s: UpdateSelection -> safe no-op, stays WaitStrategy::Forever
    // t=3.0s: DeviceTopologyChanged -> arms 2s debounce (deadline=5.0s)
    // t=4.2s: DeviceTopologyChanged -> restarts 2s debounce (deadline=6.2s)
    // t=6.2s: debounce expires -> calls inventory_rescan.request_full_scan(), returns to WaitStrategy::Forever
    // t=10.0s: DeviceTopologyChanged -> arms 2s debounce (deadline=12.0s)
    // t=10.5s: SetPowerPaused(true) -> cancels 12.0s timer, keeps pending=true, WaitStrategy::Forever
    // t=50.0s: SetPowerPaused(false) -> exits Paused, immediately calls request_full_scan() (no 250ms warmup), WaitStrategy::Forever
    // t=60.0s: SetPowerPaused(true) -> Paused(pending=false), WaitStrategy::Forever
    // t=70.0s: SetPowerPaused(false) -> Running(no rescan), WaitStrategy::Forever
    // t=80.0s: Stop
    let rx = ScriptedChannel::new(
        clock.clone(),
        vec![
            ScriptedEvent {
                at: Duration::from_secs(1),
                action: ScriptedAction::Command(MetricsCommand::SetInterval(
                    RefreshInterval::FiveSec,
                )),
            },
            ScriptedEvent {
                at: Duration::from_secs(2),
                action: ScriptedAction::Command(MetricsCommand::UpdateSelection(
                    MetricsSelection {
                        gpu_id: Some("gpu-0".to_owned()),
                        nic_id: None,
                    },
                )),
            },
            ScriptedEvent {
                at: Duration::from_secs(3),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(4_200),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_secs(10),
                action: ScriptedAction::Command(MetricsCommand::DeviceTopologyChanged),
            },
            ScriptedEvent {
                at: Duration::from_millis(10_500),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(50),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(60),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(true)),
            },
            ScriptedEvent {
                at: Duration::from_secs(70),
                action: ScriptedAction::Command(MetricsCommand::SetPowerPaused(false)),
            },
            ScriptedEvent {
                at: Duration::from_secs(80),
                action: ScriptedAction::Command(MetricsCommand::Stop),
            },
        ],
    );

    let stop_flag = AtomicBool::new(false);
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &rx,
        &stop_flag,
        RefreshInterval::OneSec,
        &clock,
        None::<&mut DifferentialSampler>,
        &slot,
        &ui,
        &rescan,
    );

    assert_eq!(
        rescan.calls(),
        vec![Duration::from_millis(6_200), Duration::from_secs(50)]
    );
    assert_eq!(ui.snapshot_count(), 0);
    assert_eq!(slot.read_latest(), None);

    // Only the three armed debounce waits should ever use recv_timeout; zero sampling or warmup timers!
    assert_eq!(
        rx.recorded_waits(),
        vec![
            (Duration::from_secs(3), DEVICE_CHANGE_DEBOUNCE),
            (Duration::from_millis(4_200), DEVICE_CHANGE_DEBOUNCE),
            (Duration::from_secs(10), DEVICE_CHANGE_DEBOUNCE),
        ]
    );
    assert_eq!(
        rx.recorded_forever_waits(),
        vec![
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_millis(6_200),
            Duration::from_millis(10_500),
            Duration::from_secs(50),
            Duration::from_secs(60),
            Duration::from_secs(70),
        ]
    );
}

#[test]
fn clock_command_receiver_recv_deadline_does_not_overshoot_when_clock_advances_before_wait() {
    use std::sync::{Condvar, MutexGuard};

    struct RecordingDeadlineClock {
        origin: Instant,
        elapsed: Mutex<Duration>,
        recorded_deadlines: Mutex<Vec<Duration>>,
        advance_on_wait_to: Mutex<Option<Duration>>,
    }

    impl RecordingDeadlineClock {
        fn new() -> Self {
            Self {
                origin: Instant::now(),
                elapsed: Mutex::new(Duration::ZERO),
                recorded_deadlines: Mutex::new(Vec::new()),
                advance_on_wait_to: Mutex::new(None),
            }
        }

        fn set_elapsed(&self, target: Duration) {
            *self.elapsed.lock().unwrap() = target;
        }

        fn set_advance_on_wait_to(&self, target: Option<Duration>) {
            *self.advance_on_wait_to.lock().unwrap() = target;
        }

        fn recorded_deadlines(&self) -> Vec<Duration> {
            self.recorded_deadlines.lock().unwrap().clone()
        }
    }

    impl Clock for RecordingDeadlineClock {
        fn now(&self) -> Instant {
            self.origin + *self.elapsed.lock().unwrap()
        }

        fn wait_until<'a, T>(
            &self,
            _cvar: &Arc<Condvar>,
            guard: MutexGuard<'a, T>,
            deadline: Instant,
        ) -> MutexGuard<'a, T> {
            self.recorded_deadlines
                .lock()
                .unwrap()
                .push(deadline.saturating_duration_since(self.origin));
            if let Some(target) = self.advance_on_wait_to.lock().unwrap().take() {
                *self.elapsed.lock().unwrap() = target;
            }
            guard
        }
    }

    let clock = RecordingDeadlineClock::new();
    let (_tx, rx) = bounded_command_channel::<MetricsCommand>(4);
    let clocked_rx = rx.with_clock(&clock);

    // Case 1: Clock advances partially between caller reading `now` (100ms) and
    // calling `recv_deadline` (now 180ms, target deadline 250ms).
    // `wait_until` must receive the exact 250ms deadline (not 180ms + 150ms = 330ms).
    clock.set_elapsed(Duration::from_millis(100));
    let observed_now = clock.now();
    let deadline = clock.origin + Duration::from_millis(250);
    clock.set_elapsed(Duration::from_millis(180));
    clock.set_advance_on_wait_to(Some(Duration::from_millis(250)));

    assert_eq!(
        clocked_rx.recv_deadline(deadline, observed_now),
        RecvOutcome::Timeout
    );
    assert_eq!(clock.recorded_deadlines(), vec![Duration::from_millis(250)]);

    // Case 2: Clock reaches (or passes) `deadline` between caller reading `now`
    // and calling `recv_deadline`. Must time out immediately with zero waits.
    clock.set_elapsed(Duration::from_millis(300));
    let observed_now = clock.now();
    let deadline = clock.origin + Duration::from_millis(450);
    clock.set_elapsed(Duration::from_millis(450));

    assert_eq!(
        clocked_rx.recv_deadline(deadline, observed_now),
        RecvOutcome::Timeout
    );
    assert_eq!(
        clock.recorded_deadlines(),
        vec![Duration::from_millis(250)],
        "past-deadline recv_deadline must return Timeout immediately without waiting"
    );
}

#[test]
fn run_metrics_loop_does_not_overshoot_deadline_when_clock_advances_between_now_and_wait() {
    use std::sync::{Condvar, MutexGuard};

    /// Simulates the exact race where the clock advances from `0` to `1s`
    /// after `run_metrics_loop` reads `let now = clock.now()` and computes
    /// `next_deadline() == Some(origin + 1s)`, right before `recv_deadline`
    /// checks the clock.
    struct RaceClock {
        origin: Instant,
        elapsed: Mutex<Duration>,
        now_reads: AtomicUsize,
        wait_deadlines: Mutex<Vec<Duration>>,
    }

    impl RaceClock {
        fn new() -> Self {
            Self {
                origin: Instant::now(),
                elapsed: Mutex::new(Duration::ZERO),
                now_reads: AtomicUsize::new(0),
                wait_deadlines: Mutex::new(Vec::new()),
            }
        }
    }

    impl Clock for RaceClock {
        fn now(&self) -> Instant {
            let read_idx = self.now_reads.fetch_add(1, Ordering::SeqCst);
            let mut elapsed = self.elapsed.lock().unwrap();
            // Reads 0, 1: loop init + immediate t=0 sample.
            // Read 2: `let now = clock.now()` at t=0 before `recv_deadline(origin + 1s, t=0)`.
            // Read 3: `self.clock.now()` inside `ClockCommandReceiver::recv_deadline` -> jump to 1s!
            if read_idx == 3 {
                *elapsed = Duration::from_secs(1);
            }
            self.origin + *elapsed
        }

        fn wait_until<'a, T>(
            &self,
            _cvar: &Arc<Condvar>,
            _guard: MutexGuard<'a, T>,
            deadline: Instant,
        ) -> MutexGuard<'a, T> {
            self.wait_deadlines
                .lock()
                .unwrap()
                .push(deadline.saturating_duration_since(self.origin));
            panic!(
                "wait_until should not be entered with overshot deadline {:?}",
                deadline.saturating_duration_since(self.origin)
            );
        }
    }

    struct StopAfterSecondSampleSampler {
        origin: Instant,
        stop_flag: Arc<AtomicBool>,
        sampled_at: Vec<Duration>,
    }

    impl MetricsSampling for StopAfterSecondSampleSampler {
        fn sample(&mut self, now: Instant) -> MetricSnapshot {
            let at = now.saturating_duration_since(self.origin);
            self.sampled_at.push(at);
            if self.sampled_at.len() >= 2 {
                self.stop_flag.store(true, Ordering::Release);
            }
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

    let clock = RaceClock::new();
    let (_tx, rx) = bounded_command_channel::<MetricsCommand>(4);
    let clocked_rx = rx.with_clock(&clock);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let mut sampler = StopAfterSecondSampleSampler {
        origin: clock.origin,
        stop_flag: Arc::clone(&stop_flag),
        sampled_at: Vec::new(),
    };
    let slot = OverwriteSlot::new(None);
    let ui = FakeUiNotifier::default();

    run_metrics_loop(
        &clocked_rx,
        &stop_flag,
        RefreshInterval::OneSec,
        &clock,
        Some(&mut sampler),
        &slot,
        &ui,
        &NoopInventoryRescanTrigger,
    );

    assert_eq!(
        sampler.sampled_at,
        vec![Duration::ZERO, Duration::from_secs(1)]
    );
    assert!(clock.wait_deadlines.lock().unwrap().is_empty());
}
