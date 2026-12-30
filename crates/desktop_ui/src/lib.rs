use std::fmt;
use std::sync::Arc;

use contracts::{AppConfig, AutostartStatus, InventoryState, MetricSnapshot, UiEvent};

/// Read-only latest-value slot polled by the UI thread on wakeup (`C-04@v1`).
pub trait StateReadSlot<T>: Send + Sync {
    fn read_latest(&self) -> T;
}

/// Thread-safe handle used by background workers to wake the UI thread (`C-04@v1`).
#[derive(Clone)]
pub struct UiWakeupHandle {
    _private: (),
}

/// Failure modes for the Win32/Direct2D desktop UI host (`C-04@v1`).
#[derive(Debug)]
pub enum UiError {
    WindowInitFailed(String),
    RendererInitFailed(String),
    TrayInitFailed(String),
    DeviceLostExhausted,
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowInitFailed(msg) => write!(f, "window initialization failed: {msg}"),
            Self::RendererInitFailed(msg) => write!(f, "renderer initialization failed: {msg}"),
            Self::TrayInitFailed(msg) => write!(f, "system tray initialization failed: {msg}"),
            Self::DeviceLostExhausted => {
                write!(f, "Direct2D/DXGI device recovery failed 3 consecutive times")
            }
        }
    }
}

impl std::error::Error for UiError {}

/// Single-threaded Win32 + Direct2D/DirectComposition UI host (`C-04@v1`).
pub struct DesktopUiHost;

impl DesktopUiHost {
    pub fn run_message_loop(
        _initial_config: AppConfig,
        _initial_autostart: AutostartStatus,
        _snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        _inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        _on_ready: impl FnOnce(UiWakeupHandle),
        _on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        todo!("C-04@v1: DesktopUiHost::run_message_loop")
    }
}

impl UiWakeupHandle {
    pub fn notify_snapshot(&self) {
        todo!("C-04@v1: UiWakeupHandle::notify_snapshot")
    }

    pub fn notify_inventory(&self) {
        todo!("C-04@v1: UiWakeupHandle::notify_inventory")
    }

    pub fn notify_autostart(&self, _status: AutostartStatus) {
        todo!("C-04@v1: UiWakeupHandle::notify_autostart")
    }

    pub fn show_tray_notice(&self, _title: &str, _body: &str) {
        todo!("C-04@v1: UiWakeupHandle::show_tray_notice")
    }

    pub fn reveal_compact_view(&self) {
        todo!("C-04@v1: UiWakeupHandle::reveal_compact_view")
    }

    pub fn request_exit(&self) {
        todo!("C-04@v1: UiWakeupHandle::request_exit")
    }

    pub fn cleanup_tray_best_effort(&self) {
        todo!("C-04@v1: UiWakeupHandle::cleanup_tray_best_effort")
    }
}
