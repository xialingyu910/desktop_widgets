use std::fmt;

use contracts::HardwareInventory;

/// Synchronous static **Hardware Inventory** scanner (`C-02@v1`).
pub struct InventoryScanner {
    _private: (),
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
        todo!("C-02@v1: InventoryScanner::new")
    }

    pub fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        todo!("C-02@v1: InventoryScanner::scan")
    }

    pub fn refresh_volumes(&self, _current: &HardwareInventory) -> HardwareInventory {
        todo!("C-02@v1: InventoryScanner::refresh_volumes")
    }

    pub fn format_sanitized_summary(_inventory: &HardwareInventory) -> String {
        todo!("C-02@v1: InventoryScanner::format_sanitized_summary")
    }
}
