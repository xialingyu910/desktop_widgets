use contracts::PhysicalDiskInfo;

/// Collects physical disk models, bus interfaces, media types, and capacities
/// via an isolated MTA COM WMI session.
///
/// Stubbed until ticket #31 implements the WMI physical disk channel.
pub(crate) fn collect_wmi_disks() -> Result<Vec<PhysicalDiskInfo>, String> {
    Err("wmi_disks channel is not yet implemented".into())
}
