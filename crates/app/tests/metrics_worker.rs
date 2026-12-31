use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use app::metrics_worker::{MetricsCommand, MetricsWorkerHandle, run_metrics_loop};
use app::ports::{
    Clock, CommandReceiver, MetricsSamplerFactory, MetricsSampling, RecvOutcome, SystemClock,
    TryRecvOutcome, UiNotifier,
};
use app::slot::OverwriteSlot;
use contracts::{
    AutostartStatus, CpuMetrics, MetricSnapshot, MetricValue, MetricsSelection, RefreshInterval,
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
            disconnected: AtomicBool::new(false),
        }
    }

    fn recorded_waits(&self) -> Vec<(Duration, Duration)> {
        self.waits.lock().unwrap().clone()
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

        run_metrics_loop(&rx, &stop_flag, interval, &clock, &mut sampler, &slot, &ui);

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
        &mut sampler,
        &slot,
        &ui,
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
        &mut sampler,
        &slot,
        &ui,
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
        &mut sampler,
        &slot,
        &ui,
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
        &mut sampler,
        &slot,
        &ui,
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
