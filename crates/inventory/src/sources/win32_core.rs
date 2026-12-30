use contracts::LogicalVolumeInfo;

use super::Win32CoreData;

/// Collects CPU, memory total fallback, motherboard/BIOS registry fallback,
/// logical volumes, active physical NICs, and OS info via native Win32 APIs.
///
/// Stubbed until ticket #28 implements the Win32 native core channel.
pub(crate) fn collect_win32_core() -> Result<Win32CoreData, String> {
    Err("win32_core channel is not yet implemented".into())
}

/// Lightweight logical volume enumerator used by `InventoryScanner::refresh_volumes`.
///
/// Stubbed until ticket #28 implements the Win32 native core channel.
pub(crate) fn collect_logical_volumes() -> Result<Vec<LogicalVolumeInfo>, String> {
    Err("win32_core logical volume enumeration is not yet implemented".into())
}
