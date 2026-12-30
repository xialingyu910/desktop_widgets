mod format;
mod sanitize;
mod scanner;
mod sources;

use std::fmt;

use contracts::HardwareInventory;

/// Synchronous static **Hardware Inventory** scanner (`C-02@v1`).
pub struct InventoryScanner {
    core: scanner::ScannerCore,
}

/// Failure modes for [`InventoryScanner::scan`].
#[derive(Debug, PartialEq, Eq)]
pub enum InventoryError {
    Timeout,
    SingleFlightBusy,
    SourceFailed(String),
}

impl fmt::Display for InventoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "hardware inventory scan timed out"),
            Self::SingleFlightBusy => write!(f, "hardware inventory single-flight scan is busy"),
            Self::SourceFailed(msg) => write!(f, "hardware inventory source failed: {msg}"),
        }
    }
}

impl std::error::Error for InventoryError {}

impl Default for InventoryScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl InventoryScanner {
    pub fn new() -> Self {
        Self {
            core: scanner::ScannerCore::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_adapters_and_timeouts(
        adapters: std::sync::Arc<dyn sources::SourceAdapters>,
        timeouts: scanner::ScanTimeouts,
    ) -> Self {
        Self {
            core: scanner::ScannerCore::with_adapters_and_timeouts(adapters, timeouts),
        }
    }

    pub fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        self.core.scan()
    }

    pub fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        self.core.refresh_volumes(current)
    }

    pub fn format_sanitized_summary(inventory: &HardwareInventory) -> String {
        format::format_sanitized_summary(inventory)
    }
}
