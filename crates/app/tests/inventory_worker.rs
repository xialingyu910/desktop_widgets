use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use app::inventory_worker::InventoryWorkerHandle;
use app::ports::{InventoryScanning, UiNotifier};
use app::slot::OverwriteSlot;
use contracts::{
    AutostartStatus, CpuInventory, HardwareInventory, InventoryState, LogicalVolumeInfo,
    StorageInventory,
};
use desktop_ui::StateReadSlot;
use inventory::InventoryError;

fn sample_inventory(cpu_name: &str, free_gb: u64) -> HardwareInventory {
    const GIB: u64 = 1024 * 1024 * 1024;
    HardwareInventory {
        cpu: CpuInventory {
            name: Some(cpu_name.to_owned()),
            ..CpuInventory::default()
        },
        storage: StorageInventory {
            disks: Vec::new(),
            volumes: vec![LogicalVolumeInfo {
                mount_point: "C:\\".to_owned(),
                label: Some("System".to_owned()),
                file_system: Some("NTFS".to_owned()),
                total_bytes: 500 * GIB,
                free_bytes: free_gb * GIB,
            }],
        },
        ..HardwareInventory::default()
    }
}

#[derive(Clone, Default)]
struct RecordingUiNotifier {
    inventory_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    inventory_notifications: Arc<AtomicUsize>,
}

impl RecordingUiNotifier {
    fn with_channel() -> (Self, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                inventory_tx: Arc::new(Mutex::new(Some(tx))),
                inventory_notifications: Arc::new(AtomicUsize::new(0)),
            },
            rx,
        )
    }

    fn notification_count(&self) -> usize {
        self.inventory_notifications.load(Ordering::SeqCst)
    }
}

impl UiNotifier for RecordingUiNotifier {
    fn notify_snapshot(&self) {}

    fn notify_inventory(&self) {
        self.inventory_notifications.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = self.inventory_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    fn notify_autostart(&self, _status: AutostartStatus) {}
    fn show_tray_notice(&self, _title: &str, _body: &str) {}
    fn reveal_compact_view(&self) {}
    fn request_exit(&self) {}
    fn cleanup_tray_best_effort(&self) {}
}

struct ScriptedScanStep {
    entered_tx: Option<mpsc::Sender<()>>,
    release_rx: Option<mpsc::Receiver<()>>,
    result: Result<HardwareInventory, InventoryError>,
}

impl ScriptedScanStep {
    fn immediate(result: Result<HardwareInventory, InventoryError>) -> Self {
        Self {
            entered_tx: None,
            release_rx: None,
            result,
        }
    }

    fn gated(
        result: Result<HardwareInventory, InventoryError>,
    ) -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Self {
                entered_tx: Some(entered_tx),
                release_rx: Some(release_rx),
                result,
            },
            entered_rx,
            release_tx,
        )
    }
}

struct ScriptedInventoryScanner {
    scan_steps: Mutex<VecDeque<ScriptedScanStep>>,
    scan_calls: Arc<AtomicUsize>,
    in_flight_scans: Arc<AtomicUsize>,
    max_concurrent_scans: Arc<AtomicUsize>,
    volume_refresh_calls: Arc<AtomicUsize>,
    volume_refresh_delta_gb: u64,
    volume_entered_tx: Mutex<Option<mpsc::Sender<()>>>,
    volume_release_rx: Mutex<Option<mpsc::Receiver<()>>>,
}

impl ScriptedInventoryScanner {
    fn new(steps: Vec<ScriptedScanStep>) -> Self {
        Self {
            scan_steps: Mutex::new(VecDeque::from(steps)),
            scan_calls: Arc::new(AtomicUsize::new(0)),
            in_flight_scans: Arc::new(AtomicUsize::new(0)),
            max_concurrent_scans: Arc::new(AtomicUsize::new(0)),
            volume_refresh_calls: Arc::new(AtomicUsize::new(0)),
            volume_refresh_delta_gb: 10,
            volume_entered_tx: Mutex::new(None),
            volume_release_rx: Mutex::new(None),
        }
    }
}

impl InventoryScanning for ScriptedInventoryScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        let active = self.in_flight_scans.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_concurrent_scans
            .fetch_max(active, Ordering::SeqCst);
        self.scan_calls.fetch_add(1, Ordering::SeqCst);

        let step = self
            .scan_steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra scan() call");

        if let Some(entered) = step.entered_tx {
            let _ = entered.send(());
        }
        if let Some(release) = step.release_rx {
            let _ = release.recv();
        }

        self.in_flight_scans.fetch_sub(1, Ordering::SeqCst);
        step.result
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        self.volume_refresh_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = self.volume_entered_tx.lock().unwrap().take() {
            let _ = entered.send(());
        }
        if let Some(release) = self.volume_release_rx.lock().unwrap().take() {
            let _ = release.recv();
        }

        const GIB: u64 = 1024 * 1024 * 1024;
        let mut updated = current.clone();
        for vol in &mut updated.storage.volumes {
            vol.free_bytes = vol
                .free_bytes
                .saturating_sub(self.volume_refresh_delta_gb * GIB);
        }
        updated
    }
}

#[test]
fn eager_initial_scan_populates_slot_and_notifies_ui() {
    let expected = sample_inventory("AMD Ryzen 9 7950X", 250);
    let scanner =
        ScriptedInventoryScanner::new(vec![ScriptedScanStep::immediate(Ok(expected.clone()))]);
    let scan_calls = Arc::clone(&scanner.scan_calls);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, Arc::clone(&slot), ui.clone());

    inv_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("eager initial scan must notify UI");
    assert_eq!(slot.read_latest(), InventoryState::Ready(expected));
    assert_eq!(scan_calls.load(Ordering::SeqCst), 1);
    assert_eq!(ui.notification_count(), 1);

    worker.stop();
}

#[test]
fn initial_failure_keeps_cached_none_and_volume_refresh_is_noop_on_loading_and_failed_none() {
    let (step1, entered1_rx, release1_tx) = ScriptedScanStep::gated(Err(InventoryError::Timeout));
    let step2 = ScriptedScanStep::immediate(Err(InventoryError::SingleFlightBusy));
    let expected_ready = sample_inventory("Intel Core i7-14700K", 300);
    let step3 = ScriptedScanStep::immediate(Ok(expected_ready.clone()));

    let scanner = ScriptedInventoryScanner::new(vec![step1, step2, step3]);
    let volume_calls = Arc::clone(&scanner.volume_refresh_calls);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, Arc::clone(&slot), ui.clone());

    // Wait until initial scan is in flight (slot must still be Loading).
    entered1_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.peek(), InventoryState::Loading);

    // Queue a volume refresh while still Loading (initial scan fails -> Failed { cached: None }).
    worker.request_volume_refresh();
    release1_tx.send(()).unwrap();

    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        slot.read_latest(),
        InventoryState::Failed { cached: None, .. }
    ));

    // Explicit volume refresh on Failed { cached: None } must also be a no-op.
    worker.request_volume_refresh();

    // Trigger rescan returning SingleFlightBusy -> treated as ordinary failure, still cached: None.
    worker.request_full_scan();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    match slot.read_latest() {
        InventoryState::Failed { cached, reason } => {
            assert_eq!(cached, None);
            assert!(
                reason.contains("busy"),
                "expected SingleFlightBusy Display reason, got: {reason}"
            );
        }
        other => panic!("expected Failed {{ cached: None }}, got {other:?}"),
    }

    // Subsequent scan succeeds -> Ready.
    worker.request_full_scan();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.read_latest(), InventoryState::Ready(expected_ready));
    assert_eq!(
        volume_calls.load(Ordering::SeqCst),
        0,
        "refresh_volumes must never run while Loading or Failed {{ cached: None }}"
    );

    worker.stop();
}

#[test]
fn rescan_preserves_ready_without_loading_flash_and_retains_cache_on_failure() {
    let inv_v1 = sample_inventory("CPU v1", 200);
    let inv_v2 = sample_inventory("CPU v2", 180);
    let inv_v3 = sample_inventory("CPU v3", 160);

    let step1 = ScriptedScanStep::immediate(Ok(inv_v1.clone()));
    let (step2, entered2_rx, release2_tx) = ScriptedScanStep::gated(Ok(inv_v2.clone()));
    let (step3, entered3_rx, release3_tx) =
        ScriptedScanStep::gated(Err(InventoryError::SourceFailed("WMI timeout".to_owned())));
    let step4 = ScriptedScanStep::immediate(Err(InventoryError::SingleFlightBusy));
    let step5 = ScriptedScanStep::immediate(Ok(inv_v3.clone()));

    let scanner = ScriptedInventoryScanner::new(vec![step1, step2, step3, step4, step5]);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, Arc::clone(&slot), ui.clone());

    // 1. Initial scan -> Ready(v1)
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.read_latest(), InventoryState::Ready(inv_v1.clone()));

    // 2. Rescan while Ready(v1): MUST keep Ready(v1) during scan (no flash to Loading!).
    worker.request_full_scan();
    entered2_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        slot.peek(),
        InventoryState::Ready(inv_v1),
        "slot must keep Ready(old) during rescan and never flash back to Loading"
    );
    assert!(
        inv_rx.try_recv().is_err(),
        "must not emit spurious Loading notification during rescan"
    );
    release2_tx.send(()).unwrap();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.read_latest(), InventoryState::Ready(inv_v2.clone()));

    // 3. Rescan failure while Ready(v2) -> keeps Ready(v2) while scanning, then Failed { cached: Some(v2), reason }.
    worker.request_full_scan();
    entered3_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.peek(), InventoryState::Ready(inv_v2.clone()));
    release3_tx.send(()).unwrap();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    match slot.read_latest() {
        InventoryState::Failed { cached, reason } => {
            assert_eq!(cached, Some(inv_v2.clone()));
            assert!(reason.contains("WMI timeout"));
        }
        other => panic!("expected Failed with cached v2, got {other:?}"),
    }

    // 4. Rescan failure (SingleFlightBusy) while Failed { cached: Some(v2) } -> retains cached: Some(v2) with new reason.
    worker.request_full_scan();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    match slot.read_latest() {
        InventoryState::Failed { cached, reason } => {
            assert_eq!(cached, Some(inv_v2));
            assert!(reason.contains("busy"));
        }
        other => panic!("expected Failed retaining cached v2, got {other:?}"),
    }

    // 5. Rescan success while Failed { cached: Some(v2) } -> Ready(v3).
    worker.request_full_scan();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.read_latest(), InventoryState::Ready(inv_v3));

    worker.stop();
}

#[test]
fn duplicate_full_scan_requests_coalesce_and_never_run_concurrently() {
    let inv1 = sample_inventory("Scan 1", 200);
    let inv2 = sample_inventory("Scan 2", 190);
    let (step1, entered1_rx, release1_tx) = ScriptedScanStep::gated(Ok(inv1.clone()));
    let step2 = ScriptedScanStep::immediate(Ok(inv2.clone()));

    let scanner = ScriptedInventoryScanner::new(vec![step1, step2]);
    let scan_calls = Arc::clone(&scanner.scan_calls);
    let max_concurrent = Arc::clone(&scanner.max_concurrent_scans);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, Arc::clone(&slot), ui);

    // Wait for initial scan to be in flight.
    entered1_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // Burst 5 full scan requests while scan 1 is running -> must coalesce into ONE follow-up scan.
    for _ in 0..5 {
        worker.request_full_scan();
    }

    release1_tx.send(()).unwrap();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    // Drain so we catch the second notification if separate, or inspect once settled.
    let first_seen = slot.read_latest();
    if first_seen == InventoryState::Ready(inv1) {
        inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(slot.read_latest(), InventoryState::Ready(inv2));
    } else {
        assert_eq!(first_seen, InventoryState::Ready(inv2));
    }

    // Confirm no 3rd scan runs.
    assert!(inv_rx.recv_timeout(Duration::from_millis(80)).is_err());
    assert_eq!(scan_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        max_concurrent.load(Ordering::SeqCst),
        1,
        "inventory worker must never run scan() concurrently"
    );

    worker.stop();
}

#[test]
fn volume_refresh_updates_ready_and_failed_with_cache_preserving_reason() {
    let inv_initial = sample_inventory("CPU Vol", 200);
    let step1 = ScriptedScanStep::immediate(Ok(inv_initial.clone()));
    let step2 = ScriptedScanStep::immediate(Err(InventoryError::SourceFailed(
        "partial wmi failure".to_owned(),
    )));

    let scanner = ScriptedInventoryScanner::new(vec![step1, step2]);
    let volume_calls = Arc::clone(&scanner.volume_refresh_calls);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, Arc::clone(&slot), ui);

    // 1. Initial Ready(200 GB free)
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.read_latest(), InventoryState::Ready(inv_initial));

    // 2. Volume refresh on Ready -> Ready(190 GB free)
    worker.request_volume_refresh();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let after_ready_vol = sample_inventory("CPU Vol", 190);
    assert_eq!(slot.read_latest(), InventoryState::Ready(after_ready_vol));

    // 3. Rescan fails -> Failed { cached: Some(190 GB free), reason }
    worker.request_full_scan();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let expected_reason = match slot.read_latest() {
        InventoryState::Failed { cached, reason } => {
            assert_eq!(cached, Some(sample_inventory("CPU Vol", 190)));
            reason
        }
        other => panic!("expected Failed with cache, got {other:?}"),
    };

    // 4. Volume refresh on Failed { cached: Some(c), reason } -> refreshes c AND preserves exact reason!
    worker.request_volume_refresh();
    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        slot.read_latest(),
        InventoryState::Failed {
            cached: Some(sample_inventory("CPU Vol", 180)),
            reason: expected_reason,
        }
    );
    assert_eq!(volume_calls.load(Ordering::SeqCst), 2);

    worker.stop();
}

#[test]
fn queued_volume_refresh_is_dropped_when_full_scan_completes() {
    // Subcase A: RequestVolumeRefresh arrives while a full scan is in flight.
    let inv_fresh = sample_inventory("Fresh Full Scan", 333);
    let (step1, entered1_rx, release1_tx) = ScriptedScanStep::gated(Ok(inv_fresh.clone()));
    let scanner = ScriptedInventoryScanner::new(vec![step1]);
    let volume_calls = Arc::clone(&scanner.volume_refresh_calls);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, Arc::clone(&slot), ui);
    entered1_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // Queue volume refresh while full scan is running -> must be dropped when full scan completes.
    worker.request_volume_refresh();
    release1_tx.send(()).unwrap();

    inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(slot.read_latest(), InventoryState::Ready(inv_fresh.clone()));

    // Verify no follow-up volume refresh runs.
    assert!(inv_rx.recv_timeout(Duration::from_millis(80)).is_err());
    assert_eq!(volume_calls.load(Ordering::SeqCst), 0);
    worker.stop();

    // Subcase B: Both RequestVolumeRefresh and RequestInventoryRefresh are queued while
    // an earlier volume refresh is running -> full scan runs next and drops the queued volume refresh.
    let inv_b1 = sample_inventory("Scan B1", 200);
    let inv_b2 = sample_inventory("Scan B2", 250);
    let scanner_b = ScriptedInventoryScanner::new(vec![
        ScriptedScanStep::immediate(Ok(inv_b1)),
        ScriptedScanStep::immediate(Ok(inv_b2.clone())),
    ]);
    let (vol_entered_tx, vol_entered_rx) = mpsc::channel();
    let (vol_release_tx, vol_release_rx) = mpsc::channel();
    *scanner_b.volume_entered_tx.lock().unwrap() = Some(vol_entered_tx);
    *scanner_b.volume_release_rx.lock().unwrap() = Some(vol_release_rx);
    let volume_calls_b = Arc::clone(&scanner_b.volume_refresh_calls);

    let slot_b = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui_b, inv_rx_b) = RecordingUiNotifier::with_channel();
    let mut worker_b = InventoryWorkerHandle::spawn(scanner_b, Arc::clone(&slot_b), ui_b);

    // Wait for initial scan.
    inv_rx_b.recv_timeout(Duration::from_secs(2)).unwrap();
    let _ = slot_b.read_latest();

    // Start volume refresh #1 and pause inside it.
    worker_b.request_volume_refresh();
    vol_entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // Queue another volume refresh AND a full scan while volume refresh #1 is in flight.
    worker_b.request_volume_refresh();
    worker_b.request_full_scan();

    vol_release_tx.send(()).unwrap();
    // Wait until slot reaches Scan B2.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        inv_rx_b
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("expected Scan B2 update");
        if slot_b.read_latest() == InventoryState::Ready(inv_b2.clone()) {
            break;
        }
    }

    // Confirm the queued volume refresh was dropped after Scan B2 completed.
    assert!(inv_rx_b.recv_timeout(Duration::from_millis(80)).is_err());
    assert_eq!(
        volume_calls_b.load(Ordering::SeqCst),
        1,
        "queued volume refresh must be dropped when full scan completes"
    );
    worker_b.stop();
}

#[test]
fn shutdown_signals_stop_and_never_joins_hung_scan() {
    let (step1, entered1_rx, release1_tx) =
        ScriptedScanStep::gated(Ok(sample_inventory("Hung", 100)));
    let scanner = ScriptedInventoryScanner::new(vec![step1]);
    let slot = Arc::new(OverwriteSlot::new(InventoryState::Loading));
    let (ui, _inv_rx) = RecordingUiNotifier::with_channel();

    let mut worker = InventoryWorkerHandle::spawn(scanner, slot, ui);
    entered1_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let started = Instant::now();
    worker.stop();
    let elapsed = started.elapsed();

    // Unblock the detached thread after assertion so the test process exits cleanly.
    let _ = release1_tx.send(());
    assert!(
        elapsed < Duration::from_millis(200),
        "inventory worker shutdown must never join a hung scan, took {elapsed:?}"
    );
}
