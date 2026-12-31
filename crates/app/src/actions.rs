use std::path::Path;
use std::time::Duration;

use contracts::InventoryState;
use inventory::InventoryScanner;

use crate::ports::{ClipboardError, ClipboardPort, ShellPort, UiNotifier};

/// Maximum number of retries when `OpenClipboard` reports the clipboard is occupied.
pub const CLIPBOARD_OPEN_RETRY_COUNT: usize = 5;

/// Delay between `OpenClipboard` retry attempts.
pub const CLIPBOARD_OPEN_RETRY_DELAY: Duration = Duration::from_millis(20);

const COPY_SUCCESS_TITLE: &str = "硬件摘要已复制";
const COPY_SUCCESS_BODY: &str = "已将脱敏后的硬件信息摘要复制到剪贴板。";
const COPY_FAILED_TITLE: &str = "复制硬件摘要失败";
const COPY_FAILED_BODY: &str = "无法写入剪贴板，请稍后重试。";
const COPY_NOT_READY_TITLE: &str = "清单尚未就绪";
const COPY_NOT_READY_BODY: &str = "硬件清单正在加载或暂不可用，请稍后重试。";

const OPEN_LOGS_FAILED_TITLE: &str = "无法打开日志目录";
const OPEN_LOGS_FAILED_BODY: &str = "创建或打开日志目录失败，详情请查看日志。";

/// Handles [`contracts::UiEvent::CopyInventorySummary`] on the UI thread.
pub fn copy_inventory_summary<B, U>(state: &InventoryState, clipboard: &B, ui: &U)
where
    B: ClipboardPort,
    U: UiNotifier,
{
    copy_inventory_summary_with_sleep(state, clipboard, ui, std::thread::sleep);
}

/// Testable implementation of [`copy_inventory_summary`] with an injectable
/// sleep function for deterministic retry verification.
pub fn copy_inventory_summary_with_sleep<B, U>(
    state: &InventoryState,
    clipboard: &B,
    ui: &U,
    mut sleep: impl FnMut(Duration),
) where
    B: ClipboardPort,
    U: UiNotifier,
{
    let inventory = match state {
        InventoryState::Ready(inv)
        | InventoryState::Failed {
            cached: Some(inv), ..
        } => inv,
        InventoryState::Loading | InventoryState::Failed { cached: None, .. } => {
            ui.show_tray_notice(COPY_NOT_READY_TITLE, COPY_NOT_READY_BODY);
            return;
        }
    };

    let summary = InventoryScanner::format_sanitized_summary(inventory);

    let mut attempt = 0;
    loop {
        match clipboard.try_write_unicode_text(&summary) {
            Ok(()) => {
                ui.show_tray_notice(COPY_SUCCESS_TITLE, COPY_SUCCESS_BODY);
                return;
            }
            Err(ClipboardError::Busy(reason)) if attempt < CLIPBOARD_OPEN_RETRY_COUNT => {
                attempt += 1;
                log::debug!(
                    "clipboard occupied (attempt {attempt}/{CLIPBOARD_OPEN_RETRY_COUNT}): {reason}"
                );
                sleep(CLIPBOARD_OPEN_RETRY_DELAY);
            }
            Err(err) => {
                log::warn!("failed to copy hardware inventory summary to clipboard: {err}");
                ui.show_tray_notice(COPY_FAILED_TITLE, COPY_FAILED_BODY);
                return;
            }
        }
    }
}

/// Handles [`contracts::UiEvent::OpenLogsDir`] on the UI thread.
///
/// Ensures `logs_dir` exists via [`std::fs::create_dir_all`] before invoking
/// [`ShellPort::open_directory`]; logs and shows a tray notice on any failure.
pub fn open_logs_dir<S, U>(logs_dir: &Path, shell: &S, ui: &U)
where
    S: ShellPort,
    U: UiNotifier,
{
    if let Err(err) = std::fs::create_dir_all(logs_dir) {
        log::error!("failed to ensure logs directory exists: {err}");
        ui.show_tray_notice(OPEN_LOGS_FAILED_TITLE, OPEN_LOGS_FAILED_BODY);
        return;
    }

    if let Err(err) = shell.open_directory(logs_dir) {
        log::error!("failed to open logs directory via shell: {err}");
        ui.show_tray_notice(OPEN_LOGS_FAILED_TITLE, OPEN_LOGS_FAILED_BODY);
    }
}

/// Handles [`contracts::UiEvent::ResetPositionToPrimary`].
///
/// The UI menu emits `ConfigChanged` instead of this event; keep a debug log
/// only per composition decision #11.
pub fn reset_position_to_primary() {
    log::debug!("ignoring UiEvent::ResetPositionToPrimary (menu uses ConfigChanged)");
}
