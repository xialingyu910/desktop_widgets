use super::SmbiosData;

/// Collects BIOS (Type 0), motherboard (Type 2), CPU supplement (Type 4),
/// and physical memory module (Type 17) data via SMBIOS firmware tables.
///
/// Stubbed until ticket #29 implements the SMBIOS channel.
pub(crate) fn collect_smbios() -> Result<SmbiosData, String> {
    Err("smbios channel is not yet implemented".into())
}
