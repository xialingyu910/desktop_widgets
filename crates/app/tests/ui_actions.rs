use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::actions::{
    CLIPBOARD_OPEN_RETRY_COUNT, CLIPBOARD_OPEN_RETRY_DELAY, copy_inventory_summary_with_sleep,
    open_logs_dir, reset_position_to_primary,
};
use app::ports::{ClipboardError, ClipboardPort, ShellPort, UiNotifier};
use contracts::{
    AutostartStatus, CpuInventory, HardwareInventory, InventoryState, LogicalVolumeInfo,
    StorageInventory,
};
use inventory::InventoryScanner;
use tempfile::TempDir;

#[derive(Clone, Default)]
struct RecordingUiNotifier {
    notices: Arc<Mutex<Vec<(String, String)>>>,
}

impl RecordingUiNotifier {
    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }
}

impl UiNotifier for RecordingUiNotifier {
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
    fn request_exit(&self) {}
    fn cleanup_tray_best_effort(&self) {}
}

struct ScriptedClipboard {
    results: Mutex<VecDeque<Result<(), ClipboardError>>>,
    written_texts: Arc<Mutex<Vec<String>>>,
}

impl ScriptedClipboard {
    fn new(results: Vec<Result<(), ClipboardError>>) -> Self {
        Self {
            results: Mutex::new(VecDeque::from(results)),
            written_texts: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ClipboardPort for ScriptedClipboard {
    fn try_write_unicode_text(&self, text: &str) -> Result<(), ClipboardError> {
        self.written_texts.lock().unwrap().push(text.to_owned());
        self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
    }
}

struct ScriptedShell {
    opened_paths: Arc<Mutex<Vec<PathBuf>>>,
    result: Result<(), String>,
}

impl ScriptedShell {
    fn succeeding() -> Self {
        Self {
            opened_paths: Arc::new(Mutex::new(Vec::new())),
            result: Ok(()),
        }
    }

    fn failing(msg: &str) -> Self {
        Self {
            opened_paths: Arc::new(Mutex::new(Vec::new())),
            result: Err(msg.to_owned()),
        }
    }
}

impl ShellPort for ScriptedShell {
    fn open_directory(&self, path: &Path) -> Result<(), String> {
        self.opened_paths.lock().unwrap().push(path.to_path_buf());
        self.result.clone()
    }
}

fn sample_inventory() -> HardwareInventory {
    const GIB: u64 = 1024 * 1024 * 1024;
    HardwareInventory {
        cpu: CpuInventory {
            name: Some("AMD Ryzen 7 7800X3D".to_owned()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            ..CpuInventory::default()
        },
        storage: StorageInventory {
            disks: Vec::new(),
            volumes: vec![LogicalVolumeInfo {
                mount_point: "C:\\".to_owned(),
                label: Some("Windows".to_owned()),
                file_system: Some("NTFS".to_owned()),
                total_bytes: 512 * GIB,
                free_bytes: 128 * GIB,
            }],
        },
        ..HardwareInventory::default()
    }
}

#[test]
fn copy_inventory_summary_succeeds_for_ready_and_failed_with_cached_inventory() {
    let inv = sample_inventory();
    let expected_summary = InventoryScanner::format_sanitized_summary(&inv);

    for state in [
        InventoryState::Ready(inv.clone()),
        InventoryState::Failed {
            cached: Some(inv.clone()),
            reason: "WMI timeout".to_owned(),
        },
    ] {
        let clipboard = ScriptedClipboard::new(vec![Ok(())]);
        let ui = RecordingUiNotifier::default();
        let mut sleeps = Vec::new();

        copy_inventory_summary_with_sleep(&state, &clipboard, &ui, |d| sleeps.push(d));

        let written = clipboard.written_texts.lock().unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0], expected_summary);
        assert!(sleeps.is_empty());
        assert_eq!(
            ui.notices().len(),
            1,
            "copy success must produce a tray notice"
        );
    }
}

#[test]
fn copy_inventory_summary_retries_five_times_20ms_when_clipboard_is_busy() {
    let inv = sample_inventory();
    let state = InventoryState::Ready(inv);

    // Case A: Busy 5 times, succeeds on the 5th retry (6th total attempt).
    let mut results = vec![Err(ClipboardError::Busy("locked".into())); CLIPBOARD_OPEN_RETRY_COUNT];
    results.push(Ok(()));
    let clipboard_ok = ScriptedClipboard::new(results);
    let ui_ok = RecordingUiNotifier::default();
    let mut sleeps_ok = Vec::new();

    copy_inventory_summary_with_sleep(&state, &clipboard_ok, &ui_ok, |d| sleeps_ok.push(d));

    assert_eq!(
        sleeps_ok,
        vec![CLIPBOARD_OPEN_RETRY_DELAY; CLIPBOARD_OPEN_RETRY_COUNT]
    );
    assert_eq!(
        clipboard_ok.written_texts.lock().unwrap().len(),
        CLIPBOARD_OPEN_RETRY_COUNT + 1
    );
    assert_eq!(ui_ok.notices().len(), 1);
    assert!(
        ui_ok.notices()[0].0.contains("复制") && !ui_ok.notices()[0].0.contains("失败"),
        "expected success notice after retry recovery, got {:?}",
        ui_ok.notices()[0]
    );

    // Case B: Busy on all attempts -> exhausts 5 retries × 20 ms and emits failure notice.
    let clipboard_fail =
        ScriptedClipboard::new(vec![
            Err(ClipboardError::Busy("still locked".into()));
            CLIPBOARD_OPEN_RETRY_COUNT + 1
        ]);
    let ui_fail = RecordingUiNotifier::default();
    let mut sleeps_fail = Vec::new();

    copy_inventory_summary_with_sleep(&state, &clipboard_fail, &ui_fail, |d| sleeps_fail.push(d));

    assert_eq!(
        sleeps_fail,
        vec![CLIPBOARD_OPEN_RETRY_DELAY; CLIPBOARD_OPEN_RETRY_COUNT]
    );
    assert_eq!(
        clipboard_fail.written_texts.lock().unwrap().len(),
        CLIPBOARD_OPEN_RETRY_COUNT + 1
    );
    assert_eq!(ui_fail.notices().len(), 1);
    assert!(
        ui_fail.notices()[0].0.contains("失败"),
        "expected failure notice after exhausting retries, got {:?}",
        ui_fail.notices()[0]
    );

    // Case C: Non-busy System error fails immediately without sleeping/retrying and notifies.
    let clipboard_sys = ScriptedClipboard::new(vec![Err(ClipboardError::System("oom".into()))]);
    let ui_sys = RecordingUiNotifier::default();
    let mut sleeps_sys = Vec::new();

    copy_inventory_summary_with_sleep(&state, &clipboard_sys, &ui_sys, |d| sleeps_sys.push(d));

    assert!(sleeps_sys.is_empty());
    assert_eq!(clipboard_sys.written_texts.lock().unwrap().len(), 1);
    assert_eq!(ui_sys.notices().len(), 1);
    assert!(ui_sys.notices()[0].0.contains("失败"));
}

#[test]
fn copy_inventory_summary_not_ready_notifies_without_touching_clipboard() {
    for state in [
        InventoryState::Loading,
        InventoryState::Failed {
            cached: None,
            reason: "initial scan timed out".to_owned(),
        },
    ] {
        let clipboard = ScriptedClipboard::new(Vec::new());
        let ui = RecordingUiNotifier::default();
        let mut sleeps = Vec::new();

        copy_inventory_summary_with_sleep(&state, &clipboard, &ui, |d| sleeps.push(d));

        assert!(clipboard.written_texts.lock().unwrap().is_empty());
        assert!(sleeps.is_empty());
        let notices = ui.notices();
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0].0.contains("清单尚未就绪") || notices[0].1.contains("清单尚未就绪"),
            "not-ready notice must mention 「清单尚未就绪」, got {:?}",
            notices[0]
        );
    }
}

#[test]
fn open_logs_dir_creates_missing_directory_and_notifies_on_failure() {
    // Case A: Directory does not exist yet -> create_dir_all creates it, then shell opens it.
    let temp = TempDir::new().unwrap();
    let missing_logs = temp.path().join("nested").join("logs");
    assert!(!missing_logs.exists());

    let shell_ok = ScriptedShell::succeeding();
    let ui_ok = RecordingUiNotifier::default();
    open_logs_dir(&missing_logs, &shell_ok, &ui_ok);

    assert!(
        missing_logs.is_dir(),
        "OpenLogsDir must create missing logs directory before calling shell"
    );
    assert_eq!(
        *shell_ok.opened_paths.lock().unwrap(),
        vec![missing_logs.clone()]
    );
    assert!(ui_ok.notices().is_empty());

    // Case B: create_dir_all fails (parent is a regular file) -> notice emitted, shell NOT called.
    let blocking_file = temp.path().join("not_a_dir");
    fs::write(&blocking_file, b"file").unwrap();
    let impossible_dir = blocking_file.join("logs");

    let shell_never = ScriptedShell::succeeding();
    let ui_dir_err = RecordingUiNotifier::default();
    open_logs_dir(&impossible_dir, &shell_never, &ui_dir_err);

    assert!(shell_never.opened_paths.lock().unwrap().is_empty());
    assert_eq!(ui_dir_err.notices().len(), 1);

    // Case C: ShellExecuteW fails (<= 32) -> notice emitted.
    let shell_fail = ScriptedShell::failing("ShellExecuteW failed with code 5");
    let ui_shell_err = RecordingUiNotifier::default();
    open_logs_dir(&missing_logs, &shell_fail, &ui_shell_err);

    assert_eq!(*shell_fail.opened_paths.lock().unwrap(), vec![missing_logs]);
    assert_eq!(ui_shell_err.notices().len(), 1);
}

#[test]
fn reset_position_to_primary_is_a_debug_only_noop() {
    // Must not panic or perform side effects.
    reset_position_to_primary();
    assert_eq!(CLIPBOARD_OPEN_RETRY_COUNT, 5);
    assert_eq!(CLIPBOARD_OPEN_RETRY_DELAY, Duration::from_millis(20));
}
