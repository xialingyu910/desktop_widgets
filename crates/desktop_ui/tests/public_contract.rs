//! Contract verification tests for `C-04@v1` under default features (no `test-support`).

use std::error::Error;
use std::sync::Arc;

use contracts::{AppConfig, AutostartStatus, InventoryState, MetricSnapshot, UiEvent};
use desktop_ui::{DesktopUiHost, StateReadSlot, UiError, UiWakeupHandle};

struct DummySlot<T>(T);

impl<T: Clone + Send + Sync> StateReadSlot<T> for DummySlot<T> {
    fn read_latest(&self) -> T {
        self.0.clone()
    }
}

#[test]
fn c04_v1_types_and_signatures_match_contract() {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<UiWakeupHandle>();

    fn assert_error_traits<T: Error + std::fmt::Debug + std::fmt::Display + Send + Sync>() {}
    assert_error_traits::<UiError>();

    // Verify all 4 declared UiError variants exist and format cleanly.
    let errors = [
        UiError::WindowInitFailed("create window".into()),
        UiError::RendererInitFailed("d3d11".into()),
        UiError::TrayInitFailed("tray".into()),
        UiError::DeviceLostExhausted,
    ];
    for err in &errors {
        assert!(!err.to_string().is_empty());
    }

    // Verify DesktopUiHost::run_message_loop signature compiles with C-04@v1 types.
    type RunLoopFn = fn(
        AppConfig,
        AutostartStatus,
        Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        Arc<dyn StateReadSlot<InventoryState>>,
        fn(UiWakeupHandle),
        fn(UiEvent),
    ) -> Result<(), UiError>;

    let _run_fn: RunLoopFn = DesktopUiHost::run_message_loop;

    // Verify all 7 UiWakeupHandle methods exist with exact C-04@v1 signatures.
    let _notify_snapshot: fn(&UiWakeupHandle) = UiWakeupHandle::notify_snapshot;
    let _notify_inventory: fn(&UiWakeupHandle) = UiWakeupHandle::notify_inventory;
    let _notify_autostart: fn(&UiWakeupHandle, AutostartStatus) = UiWakeupHandle::notify_autostart;
    let _show_tray_notice: fn(&UiWakeupHandle, &str, &str) = UiWakeupHandle::show_tray_notice;
    let _reveal_compact_view: fn(&UiWakeupHandle) = UiWakeupHandle::reveal_compact_view;
    let _request_exit: fn(&UiWakeupHandle) = UiWakeupHandle::request_exit;
    let _cleanup_tray: fn(&UiWakeupHandle) = UiWakeupHandle::cleanup_tray_best_effort;

    // Verify StateReadSlot trait object compatibility.
    let snap_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>> = Arc::new(DummySlot(None));
    assert!(snap_slot.read_latest().is_none());
    let inv_slot: Arc<dyn StateReadSlot<InventoryState>> =
        Arc::new(DummySlot(InventoryState::Loading));
    assert_eq!(inv_slot.read_latest(), InventoryState::Loading);
}
