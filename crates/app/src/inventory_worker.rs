use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use contracts::{HardwareInventory, InventoryState};
use inventory::InventoryError;

use crate::ports::{InventoryRescanTrigger, InventoryScanning, UiNotifier};
use crate::slot::OverwriteSlot;

struct InventoryMailbox {
    full_scan_pending: bool,
    volume_refresh_pending: bool,
    shutdown: bool,
}

struct SharedMailbox {
    state: Mutex<InventoryMailbox>,
    work_cvar: Condvar,
}

impl SharedMailbox {
    fn new_with_initial_scan() -> Self {
        Self {
            state: Mutex::new(InventoryMailbox {
                full_scan_pending: true,
                volume_refresh_pending: false,
                shutdown: false,
            }),
            work_cvar: Condvar::new(),
        }
    }

    fn is_shutdown(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .shutdown
    }

    fn request_full_scan(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if guard.shutdown {
            return;
        }
        guard.full_scan_pending = true;
        self.work_cvar.notify_one();
    }
}

enum InventoryWork {
    FullScan,
    VolumeRefresh,
    Exit,
}

/// Pure transition state machine for [`InventoryState`].
pub struct InventoryWorkerState {
    state: InventoryState,
}

impl Default for InventoryWorkerState {
    fn default() -> Self {
        Self::new()
    }
}

impl InventoryWorkerState {
    pub fn new() -> Self {
        Self {
            state: InventoryState::Loading,
        }
    }

    pub fn current(&self) -> &InventoryState {
        &self.state
    }

    /// Applies the outcome of a completed full hardware scan.
    ///
    /// During the scan itself, the previous state (`Ready(old)` or `Failed { cached: Some(old), .. }`)
    /// remains published without flashing back to `Loading`. Residual
    /// [`InventoryError::SingleFlightBusy`] is treated as an ordinary failure.
    pub fn apply_full_scan_result(
        &mut self,
        result: Result<HardwareInventory, InventoryError>,
    ) -> InventoryState {
        match result {
            Ok(inventory) => {
                self.state = InventoryState::Ready(inventory);
            }
            Err(err) => {
                log::warn!("hardware inventory scan failed: {err}");
                let cached = match &self.state {
                    InventoryState::Ready(old) => Some(old.clone()),
                    InventoryState::Failed { cached, .. } => cached.clone(),
                    InventoryState::Loading => None,
                };
                self.state = InventoryState::Failed {
                    cached,
                    reason: err.to_string(),
                };
            }
        }
        self.state.clone()
    }

    /// Applies a lightweight logical-volume refresh if cached inventory exists.
    ///
    /// - `Ready(inv)` -> `Ready(scanner.refresh_volumes(&inv))`
    /// - `Failed { cached: Some(c), reason }` -> `Failed { cached: Some(scanner.refresh_volumes(&c)), reason }`
    /// - `Loading` / `Failed { cached: None, .. }` -> no-op (`None`)
    pub fn apply_volume_refresh<S: InventoryScanning>(
        &mut self,
        scanner: &S,
    ) -> Option<InventoryState> {
        match &self.state {
            InventoryState::Ready(inv) => {
                let refreshed = scanner.refresh_volumes(inv);
                self.state = InventoryState::Ready(refreshed);
                Some(self.state.clone())
            }
            InventoryState::Failed {
                cached: Some(cached),
                reason,
            } => {
                let refreshed = scanner.refresh_volumes(cached);
                let reason = reason.clone();
                self.state = InventoryState::Failed {
                    cached: Some(refreshed),
                    reason,
                };
                Some(self.state.clone())
            }
            InventoryState::Loading | InventoryState::Failed { cached: None, .. } => None,
        }
    }
}

fn next_work(shared: &SharedMailbox) -> InventoryWork {
    let mut guard = shared.state.lock().unwrap_or_else(|err| err.into_inner());
    loop {
        if guard.shutdown {
            return InventoryWork::Exit;
        }
        if guard.full_scan_pending {
            guard.full_scan_pending = false;
            return InventoryWork::FullScan;
        }
        if guard.volume_refresh_pending {
            guard.volume_refresh_pending = false;
            return InventoryWork::VolumeRefresh;
        }
        guard = shared
            .work_cvar
            .wait(guard)
            .unwrap_or_else(|err| err.into_inner());
    }
}

fn run_inventory_worker<S, U>(
    shared: Arc<SharedMailbox>,
    scanner: S,
    slot: Arc<OverwriteSlot<InventoryState>>,
    ui: U,
) where
    S: InventoryScanning,
    U: UiNotifier,
{
    let mut state = InventoryWorkerState::new();

    loop {
        match next_work(&shared) {
            InventoryWork::FullScan => {
                let result = scanner.scan();
                {
                    let mut guard = shared.state.lock().unwrap_or_else(|err| err.into_inner());
                    if guard.shutdown {
                        break;
                    }
                    // A completed full scan already contains fresh logical volumes, so any
                    // volume refresh queued before or during the scan is superseded.
                    if result.is_ok() {
                        guard.volume_refresh_pending = false;
                    }
                }
                let next_state = state.apply_full_scan_result(result);
                slot.publish(next_state, || ui.notify_inventory());
            }
            InventoryWork::VolumeRefresh => {
                if let Some(next_state) = state.apply_volume_refresh(&scanner) {
                    if shared.is_shutdown() {
                        break;
                    }
                    slot.publish(next_state, || ui.notify_inventory());
                }
            }
            InventoryWork::Exit => break,
        }
    }
}

/// Cloneable handle that requests a full **Hardware Inventory** rescan on the
/// inventory worker without owning its shutdown lifecycle.
#[derive(Clone)]
pub struct InventoryRescanHandle {
    shared: Arc<SharedMailbox>,
}

impl InventoryRescanHandle {
    /// Requests a full hardware inventory rescan (coalesced with any pending
    /// or in-flight scan).
    pub fn request_full_scan(&self) {
        self.shared.request_full_scan();
    }
}

impl InventoryRescanTrigger for InventoryRescanHandle {
    fn request_full_scan(&self) {
        InventoryRescanHandle::request_full_scan(self);
    }
}

/// Owns the dedicated **Hardware Inventory** worker thread.
///
/// Requests are processed serially on a single thread so `scan()` is never
/// invoked concurrently, duplicate full-scan requests coalesce to at most one
/// follow-up scan, and shutdown signals stop without ever joining the thread
/// (a hung WMI call cannot be cancelled; see ADR-0001).
pub struct InventoryWorkerHandle {
    shared: Arc<SharedMailbox>,
}

impl InventoryWorkerHandle {
    /// Spawns the inventory worker thread and immediately begins an eager
    /// initial full scan.
    pub fn spawn<S, U>(scanner: S, slot: Arc<OverwriteSlot<InventoryState>>, ui: U) -> Self
    where
        S: InventoryScanning,
        U: UiNotifier,
    {
        let shared = Arc::new(SharedMailbox::new_with_initial_scan());
        let worker_shared = Arc::clone(&shared);
        // Intentionally drop the `JoinHandle`: per ADR-0001, shutdown must never
        // join the inventory thread because a hung WMI call cannot be cancelled.
        let _ = thread::Builder::new()
            .name("inventory-worker".to_owned())
            .spawn(move || run_inventory_worker(worker_shared, scanner, slot, ui))
            .expect("failed to spawn inventory-worker thread");

        Self { shared }
    }

    /// Returns a cloneable trigger handle that can request full inventory
    /// rescans from another worker (such as **Device Change Debounce**) without
    /// owning shutdown.
    pub fn rescan_handle(&self) -> InventoryRescanHandle {
        InventoryRescanHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Requests a full hardware inventory rescan. Multiple calls while a scan
    /// is running coalesce into at most one follow-up scan.
    pub fn request_full_scan(&self) {
        self.shared.request_full_scan();
    }

    /// Requests a lightweight logical-volume capacity refresh.
    pub fn request_volume_refresh(&self) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.shutdown {
            return;
        }
        guard.volume_refresh_pending = true;
        self.shared.work_cvar.notify_one();
    }

    /// Signals the worker to stop without joining its thread. Idempotent.
    pub fn stop(&mut self) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.shutdown {
            return;
        }
        guard.shutdown = true;
        self.shared.work_cvar.notify_one();
    }
}

impl Drop for InventoryWorkerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
