use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use app::ports::{
    ClipboardError, ClipboardPort, ConfigPort, InventoryScanning, MetricsSamplerFactory,
    MetricsSampling, SettingsPort, ShellPort, SystemClock, UiHost, UiNotifier,
};
use app::runtime::{RuntimePorts, run_app};
use config::ConfigError;
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, CpuInventory, CpuMetrics, HardwareInventory,
    InventoryState, LogLevel, LogicalVolumeInfo, MetricSnapshot, MetricValue, MetricsSelection,
    StorageInventory, StorageMode, UiEvent,
};
use desktop_ui::{StateReadSlot, UiError};
use inventory::{InventoryError, InventoryScanner};
use metrics::MetricsInitError;
use tempfile::TempDir;

struct NoopLogGuard;

struct FakeConfigPort {
    logs_dir: PathBuf,
}

impl FakeConfigPort {
    fn with_logs_dir(logs_dir: PathBuf) -> Self {
        Self { logs_dir }
    }
}

impl SettingsPort for FakeConfigPort {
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

impl ConfigPort for FakeConfigPort {
    type LogGuard = NoopLogGuard;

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
        Ok(NoopLogGuard)
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn logs_dir(&self) -> PathBuf {
        self.logs_dir.clone()
    }
}

struct StubSampler;

impl MetricsSampling for StubSampler {
    fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        MetricSnapshot {
            cpu: MetricValue::Available(CpuMetrics {
                usage_percent: 10.0,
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

#[derive(Clone, Default)]
struct SpyUiNotifier {
    inventory_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    notices: Arc<Mutex<Vec<(String, String)>>>,
    exit_requested: Arc<AtomicBool>,
}

impl SpyUiNotifier {
    fn with_inventory_channel() -> (Self, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                inventory_tx: Arc::new(Mutex::new(Some(tx))),
                notices: Arc::new(Mutex::new(Vec::new())),
                exit_requested: Arc::new(AtomicBool::new(false)),
            },
            rx,
        )
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }
}

impl UiNotifier for SpyUiNotifier {
    fn notify_snapshot(&self) {}

    fn notify_inventory(&self) {
        if let Some(tx) = self.inventory_tx.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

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

#[derive(Clone, Default)]
struct RecordingClipboard {
    writes: Arc<Mutex<Vec<(ThreadId, String)>>>,
}

impl ClipboardPort for RecordingClipboard {
    fn try_write_unicode_text(&self, text: &str) -> Result<(), ClipboardError> {
        self.writes
            .lock()
            .unwrap()
            .push((std::thread::current().id(), text.to_owned()));
        Ok(())
    }
}

#[derive(Clone, Default)]
struct RecordingShell {
    opened: Arc<Mutex<Vec<(ThreadId, PathBuf)>>>,
}

impl ShellPort for RecordingShell {
    fn open_directory(&self, path: &Path) -> Result<(), String> {
        self.opened
            .lock()
            .unwrap()
            .push((std::thread::current().id(), path.to_path_buf()));
        Ok(())
    }
}

struct UiLoopContext<'a> {
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    notifier: SpyUiNotifier,
    on_ready: Option<Box<dyn FnOnce(SpyUiNotifier) + 'a>>,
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
    notifier: SpyUiNotifier,
    driver: F,
}

impl<F> ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    fn new(notifier: SpyUiNotifier, driver: F) -> Self {
        Self { notifier, driver }
    }
}

impl<F> UiHost for ScriptedUiHost<F>
where
    F: FnOnce(&mut UiLoopContext<'_>) -> Result<(), UiError>,
{
    type Notifier = SpyUiNotifier;

    fn run_message_loop(
        self,
        _initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        _snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        let mut ctx = UiLoopContext {
            inventory_slot,
            notifier: self.notifier,
            on_ready: Some(Box::new(on_ready)),
            on_event: Box::new(on_event),
        };
        (self.driver)(&mut ctx)
    }
}

#[test]
fn detail_view_e2e_real_inventory_scanner_copy_summary_and_volume_refresh() {
    let temp_dir = TempDir::new().unwrap();
    let logs_dir = temp_dir.path().join("logs");

    let (notifier, inv_rx) = SpyUiNotifier::with_inventory_channel();
    let clipboard = RecordingClipboard::default();
    let clipboard_writes = Arc::clone(&clipboard.writes);
    let shell = RecordingShell::default();
    let shell_opened = Arc::clone(&shell.opened);
    let ui_thread_id = std::thread::current().id();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        assert_eq!(ctx.inventory_slot.read_latest(), InventoryState::Loading);

        // Eager initial scan starts right after on_ready using the real InventoryScanner.
        ctx.ready();
        inv_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("real InventoryScanner initial scan must complete within timeout");

        let initial_inv = match ctx.inventory_slot.read_latest() {
            InventoryState::Ready(inv) => inv,
            other => panic!("expected Ready from real InventoryScanner, got {other:?}"),
        };

        // 1. Copy sanitized summary from Detail View (runs synchronously on UI thread).
        ctx.emit(UiEvent::CopyInventorySummary);
        {
            let writes = clipboard_writes.lock().unwrap();
            assert_eq!(writes.len(), 1);
            assert_eq!(
                writes[0].0, ui_thread_id,
                "CopyInventorySummary must run on the UI thread"
            );
            assert_eq!(
                writes[0].1,
                InventoryScanner::format_sanitized_summary(&initial_inv)
            );
            assert!(writes[0].1.contains("[CPU]"));
            assert!(writes[0].1.contains("[存储]"));
            assert!(writes[0].1.contains("[操作系统]"));
        }
        assert_eq!(ctx.notifier.notices().len(), 1);

        // 2. Trigger Detail View lightweight volume refresh via real InventoryScanner::refresh_volumes.
        ctx.emit(UiEvent::RequestVolumeRefresh);
        inv_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("real volume refresh must notify UI");

        let refreshed_inv = match ctx.inventory_slot.read_latest() {
            InventoryState::Ready(inv) => inv,
            other => panic!("expected Ready after volume refresh, got {other:?}"),
        };
        assert_eq!(refreshed_inv.cpu, initial_inv.cpu);
        assert_eq!(refreshed_inv.os, initial_inv.os);
        #[cfg(windows)]
        assert!(
            !refreshed_inv.storage.volumes.is_empty(),
            "real Windows host must expose at least one logical volume"
        );

        // 3. Copy summary again after volume refresh.
        ctx.emit(UiEvent::CopyInventorySummary);
        {
            let writes = clipboard_writes.lock().unwrap();
            assert_eq!(writes.len(), 2);
            assert_eq!(
                writes[1].1,
                InventoryScanner::format_sanitized_summary(&refreshed_inv)
            );
        }
        assert_eq!(ctx.notifier.notices().len(), 2);

        // 4. Open logs dir creates missing folder and calls shell on UI thread.
        ctx.emit(UiEvent::OpenLogsDir);
        assert!(logs_dir.is_dir());
        {
            let opened = shell_opened.lock().unwrap();
            assert_eq!(opened.len(), 1);
            assert_eq!(opened[0].0, ui_thread_id);
            assert_eq!(opened[0].1, logs_dir);
        }

        // 5. ResetPositionToPrimary is a debug-only no-op.
        ctx.emit(UiEvent::ResetPositionToPrimary);
        assert_eq!(ctx.notifier.notices().len(), 2);

        ctx.emit(UiEvent::ExitRequested);
        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::with_logs_dir(temp_dir.path().join("logs")),
            sampler_factory: StubSamplerFactory,
            inventory_scanner: InventoryScanner::new(),
            ui_host: host,
            clock: SystemClock,
            clipboard,
            shell,
        },
    );
    assert_eq!(code, 0);
}

struct HybridStep {
    entered_tx: Option<mpsc::Sender<()>>,
    release_rx: Option<mpsc::Receiver<()>>,
    result: Result<HardwareInventory, InventoryError>,
}

/// Uses controlled `scan()` steps while delegating `refresh_volumes()` to the
/// real [`InventoryScanner`] so Detail View volume-refresh + summary-copy flow
/// can be verified deterministically across every state transition.
struct HybridRealVolumeScanner {
    real: InventoryScanner,
    steps: Mutex<VecDeque<HybridStep>>,
    volume_thread_ids: Arc<Mutex<Vec<ThreadId>>>,
}

impl InventoryScanning for HybridRealVolumeScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra scan()");
        if let Some(tx) = step.entered_tx {
            let _ = tx.send(());
        }
        if let Some(rx) = step.release_rx {
            let _ = rx.recv();
        }
        step.result
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        self.volume_thread_ids
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        self.real.refresh_volumes(current)
    }
}

#[test]
fn detail_view_e2e_not_ready_cached_failure_volume_refresh_and_hung_shutdown() {
    const GIB: u64 = 1024 * 1024 * 1024;
    let temp_dir = TempDir::new().unwrap();

    let placeholder_inv = HardwareInventory {
        cpu: CpuInventory {
            name: Some("Test Reference CPU".to_owned()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            ..CpuInventory::default()
        },
        storage: StorageInventory {
            disks: Vec::new(),
            volumes: vec![LogicalVolumeInfo {
                mount_point: "Z:\\".to_owned(),
                label: Some("Placeholder".to_owned()),
                file_system: Some("NTFS".to_owned()),
                total_bytes: 100 * GIB,
                free_bytes: 50 * GIB,
            }],
        },
        ..HardwareInventory::default()
    };

    let (scan1_entered_tx, scan1_entered_rx) = mpsc::channel();
    let (scan1_release_tx, scan1_release_rx) = mpsc::channel();
    let (scan3_entered_tx, scan3_entered_rx) = mpsc::channel();
    let (scan3_release_tx, scan3_release_rx) = mpsc::channel();

    let volume_thread_ids = Arc::new(Mutex::new(Vec::new()));
    let scanner = HybridRealVolumeScanner {
        real: InventoryScanner::new(),
        steps: Mutex::new(VecDeque::from([
            HybridStep {
                entered_tx: Some(scan1_entered_tx),
                release_rx: Some(scan1_release_rx),
                result: Ok(placeholder_inv.clone()),
            },
            HybridStep {
                entered_tx: None,
                release_rx: None,
                result: Err(InventoryError::Timeout),
            },
            // Final hung scan active during ExitRequested.
            HybridStep {
                entered_tx: Some(scan3_entered_tx),
                release_rx: Some(scan3_release_rx),
                result: Ok(placeholder_inv.clone()),
            },
        ])),
        volume_thread_ids: Arc::clone(&volume_thread_ids),
    };

    let (notifier, inv_rx) = SpyUiNotifier::with_inventory_channel();
    let clipboard = RecordingClipboard::default();
    let clipboard_writes = Arc::clone(&clipboard.writes);
    let shell = RecordingShell::default();
    let ui_thread_id = std::thread::current().id();

    let host = ScriptedUiHost::new(notifier.clone(), move |ctx| {
        ctx.ready();
        scan1_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();

        // 1. Copy while Loading -> tray notice 「清单尚未就绪」, clipboard untouched.
        ctx.emit(UiEvent::CopyInventorySummary);
        assert!(clipboard_writes.lock().unwrap().is_empty());
        let notices_1 = ctx.notifier.notices();
        assert_eq!(notices_1.len(), 1);
        assert!(notices_1[0].0.contains("清单尚未就绪"));

        // 2. Complete initial scan -> Ready(placeholder).
        scan1_release_tx.send(()).unwrap();
        inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            ctx.inventory_slot.read_latest(),
            InventoryState::Ready(placeholder_inv.clone())
        );

        // 3. Real volume refresh runs off UI thread and updates logical volumes.
        ctx.emit(UiEvent::RequestVolumeRefresh);
        inv_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let refreshed = match ctx.inventory_slot.read_latest() {
            InventoryState::Ready(inv) => inv,
            other => panic!("expected Ready after real volume refresh, got {other:?}"),
        };
        assert_eq!(refreshed.cpu, placeholder_inv.cpu);
        #[cfg(windows)]
        assert!(
            refreshed
                .storage
                .volumes
                .iter()
                .all(|v| v.mount_point != "Z:\\"),
            "real refresh_volumes must replace placeholder volumes with real OS volumes"
        );

        // 4. Rescan fails -> Failed { cached: Some(refreshed), reason }, CopyInventorySummary still works!
        ctx.emit(UiEvent::RequestInventoryRefresh);
        inv_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        match ctx.inventory_slot.read_latest() {
            InventoryState::Failed { cached, .. } => assert_eq!(cached, Some(refreshed.clone())),
            other => panic!("expected Failed with cached refreshed inventory, got {other:?}"),
        }

        ctx.emit(UiEvent::CopyInventorySummary);
        {
            let writes = clipboard_writes.lock().unwrap();
            assert_eq!(writes.len(), 1);
            assert_eq!(
                writes[0].1,
                InventoryScanner::format_sanitized_summary(&refreshed)
            );
        }
        assert_eq!(ctx.notifier.notices().len(), 2);

        // 5. Start a hung scan and request exit -> shutdown must NEVER block waiting for scan().
        ctx.emit(UiEvent::RequestInventoryRefresh);
        scan3_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();

        let exit_started = Instant::now();
        ctx.emit(UiEvent::ExitRequested);
        let exit_elapsed = exit_started.elapsed();
        assert!(
            exit_elapsed < Duration::from_millis(500),
            "ExitRequested must not join hung inventory worker, took {exit_elapsed:?}"
        );
        assert!(ctx.notifier.exit_requested.load(Ordering::SeqCst));
        Ok(())
    });

    let code = run_app(
        std::iter::empty::<&str>(),
        RuntimePorts {
            config: FakeConfigPort::with_logs_dir(temp_dir.path().join("logs")),
            sampler_factory: StubSamplerFactory,
            inventory_scanner: scanner,
            ui_host: host,
            clock: SystemClock,
            clipboard,
            shell,
        },
    );

    // Unblock detached thread after run_app returns so the test process terminates cleanly.
    let _ = scan3_release_tx.send(());

    assert_eq!(code, 0);
    let vol_threads = volume_thread_ids.lock().unwrap();
    assert_eq!(vol_threads.len(), 1);
    assert_ne!(
        vol_threads[0], ui_thread_id,
        "RequestVolumeRefresh must execute on the inventory worker thread, not the UI thread"
    );
}
