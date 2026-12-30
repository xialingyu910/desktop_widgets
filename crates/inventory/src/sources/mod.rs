pub(crate) mod dxgi;
pub(crate) mod smbios;
pub(crate) mod win32_core;
pub(crate) mod wmi_disks;

use contracts::{
    CpuInventory, GpuInventory, LogicalVolumeInfo, MemoryModuleInfo, MotherboardBiosInventory,
    NetworkAdapterInventory, OsInventory, PhysicalDiskInfo,
};

/// Raw data collected by the native Win32 core channel (`win32_core`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Win32CoreData {
    pub cpu: CpuInventory,
    pub memory_total_bytes: Option<u64>,
    pub motherboard_bios: MotherboardBiosInventory,
    pub volumes: Vec<LogicalVolumeInfo>,
    pub networks: Vec<NetworkAdapterInventory>,
    pub os: OsInventory,
}

/// Raw data collected by the SMBIOS firmware channel (`smbios`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SmbiosData {
    pub cpu: CpuInventory,
    pub memory_modules: Vec<MemoryModuleInfo>,
    pub motherboard_bios: MotherboardBiosInventory,
}

/// Crate-private abstraction over the four hardware inventory collection channels
/// plus the lightweight logical-volume refresher.
pub(crate) trait SourceAdapters: Send + Sync + 'static {
    fn collect_win32_core(&self) -> Result<Win32CoreData, String>;
    fn collect_smbios(&self) -> Result<SmbiosData, String>;
    fn collect_dxgi(&self) -> Result<Vec<GpuInventory>, String>;
    fn collect_wmi_disks(&self) -> Result<Vec<PhysicalDiskInfo>, String>;
    fn collect_logical_volumes(&self) -> Result<Vec<LogicalVolumeInfo>, String>;
}

/// Production source adapter delegating to each dedicated OS collection module.
#[derive(Default)]
pub(crate) struct NativeSourceAdapters;

impl SourceAdapters for NativeSourceAdapters {
    fn collect_win32_core(&self) -> Result<Win32CoreData, String> {
        win32_core::collect_win32_core()
    }

    fn collect_smbios(&self) -> Result<SmbiosData, String> {
        smbios::collect_smbios()
    }

    fn collect_dxgi(&self) -> Result<Vec<GpuInventory>, String> {
        dxgi::collect_dxgi()
    }

    fn collect_wmi_disks(&self) -> Result<Vec<PhysicalDiskInfo>, String> {
        wmi_disks::collect_wmi_disks()
    }

    fn collect_logical_volumes(&self) -> Result<Vec<LogicalVolumeInfo>, String> {
        win32_core::collect_logical_volumes()
    }
}
