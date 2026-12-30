use contracts::GpuInventory;

/// Collects physical GPU adapters, dedicated VRAM, discrete classification,
/// and Display Class driver versions via DXGI/D3DKMT.
///
/// Stubbed until ticket #30 implements the DXGI channel.
pub(crate) fn collect_dxgi() -> Result<Vec<GpuInventory>, String> {
    Err("dxgi channel is not yet implemented".into())
}
