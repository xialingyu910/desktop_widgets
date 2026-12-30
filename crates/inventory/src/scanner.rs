use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    CpuInventory, GpuInventory, HardwareInventory, MemoryInventory, MotherboardBiosInventory,
    OsInventory, PhysicalDiskInfo, StorageInventory,
};

use crate::InventoryError;
use crate::sanitize::{
    sanitize_cpu, sanitize_disks, sanitize_gpus, sanitize_memory_modules,
    sanitize_motherboard_bios, sanitize_networks, sanitize_os, sanitize_volumes,
};
use crate::sources::{NativeSourceAdapters, SmbiosData, SourceAdapters, Win32CoreData};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScanTimeouts {
    pub wmi_timeout: Duration,
    pub total_timeout: Duration,
}

impl Default for ScanTimeouts {
    fn default() -> Self {
        Self {
            wmi_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Debug)]
enum ChannelState<T> {
    Pending,
    Ok(T),
    Failed(String),
    TimedOut,
    SkippedBusy,
}

impl<T> ChannelState<T> {
    fn from_result(result: Result<T, String>) -> Self {
        match result {
            Ok(val) => Self::Ok(val),
            Err(err) => Self::Failed(err),
        }
    }

    const fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }
}

enum ChannelMsg {
    Win32Core(Result<Win32CoreData, String>),
    Smbios(Result<SmbiosData, String>),
    Dxgi(Result<Vec<GpuInventory>, String>),
    WmiDisks(Result<Vec<PhysicalDiskInfo>, String>),
}

struct RefFlagGuard<'a>(&'a AtomicBool);

impl Drop for RefFlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct ArcFlagGuard(Arc<AtomicBool>);

impl Drop for ArcFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) struct ScannerCore {
    adapters: Arc<dyn SourceAdapters>,
    timeouts: ScanTimeouts,
    scan_in_flight: AtomicBool,
    win32_core_in_flight: Arc<AtomicBool>,
    smbios_in_flight: Arc<AtomicBool>,
    dxgi_in_flight: Arc<AtomicBool>,
    wmi_disks_in_flight: Arc<AtomicBool>,
}

impl ScannerCore {
    pub(crate) fn new() -> Self {
        Self::with_adapters_and_timeouts(Arc::new(NativeSourceAdapters), ScanTimeouts::default())
    }

    pub(crate) fn with_adapters_and_timeouts(
        adapters: Arc<dyn SourceAdapters>,
        timeouts: ScanTimeouts,
    ) -> Self {
        Self {
            adapters,
            timeouts,
            scan_in_flight: AtomicBool::new(false),
            win32_core_in_flight: Arc::new(AtomicBool::new(false)),
            smbios_in_flight: Arc::new(AtomicBool::new(false)),
            dxgi_in_flight: Arc::new(AtomicBool::new(false)),
            wmi_disks_in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        if self
            .scan_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(InventoryError::SingleFlightBusy);
        }
        let _outer_guard = RefFlagGuard(&self.scan_in_flight);

        let (tx, rx) = mpsc::channel();

        let adapters_win32 = Arc::clone(&self.adapters);
        let mut win32 = spawn_channel(
            "inv-win32-core",
            &self.win32_core_in_flight,
            &tx,
            move || adapters_win32.collect_win32_core(),
            ChannelMsg::Win32Core,
        );

        let adapters_smbios = Arc::clone(&self.adapters);
        let mut smbios = spawn_channel(
            "inv-smbios",
            &self.smbios_in_flight,
            &tx,
            move || adapters_smbios.collect_smbios(),
            ChannelMsg::Smbios,
        );

        let adapters_dxgi = Arc::clone(&self.adapters);
        let mut dxgi = spawn_channel(
            "inv-dxgi",
            &self.dxgi_in_flight,
            &tx,
            move || adapters_dxgi.collect_dxgi(),
            ChannelMsg::Dxgi,
        );

        let adapters_wmi = Arc::clone(&self.adapters);
        let mut wmi = spawn_channel(
            "inv-wmi-disks",
            &self.wmi_disks_in_flight,
            &tx,
            move || adapters_wmi.collect_wmi_disks(),
            ChannelMsg::WmiDisks,
        );

        // Drop coordinator's sender copy so `rx` detects worker exit/panic immediately.
        drop(tx);

        let start = Instant::now();
        let total_deadline = start + self.timeouts.total_timeout;
        let wmi_deadline = (start + self.timeouts.wmi_timeout).min(total_deadline);

        while win32.is_pending() || smbios.is_pending() || dxgi.is_pending() || wmi.is_pending() {
            let now = Instant::now();

            if wmi.is_pending() && now >= wmi_deadline {
                wmi = ChannelState::TimedOut;
                continue;
            }

            if now >= total_deadline {
                if win32.is_pending() {
                    win32 = ChannelState::TimedOut;
                }
                if smbios.is_pending() {
                    smbios = ChannelState::TimedOut;
                }
                if dxgi.is_pending() {
                    dxgi = ChannelState::TimedOut;
                }
                if wmi.is_pending() {
                    wmi = ChannelState::TimedOut;
                }
                break;
            }

            let next_deadline = if wmi.is_pending() {
                wmi_deadline
            } else {
                total_deadline
            };
            let wait = next_deadline.saturating_duration_since(now);

            match rx.recv_timeout(wait) {
                Ok(ChannelMsg::Win32Core(res)) => {
                    if win32.is_pending() {
                        win32 = ChannelState::from_result(res);
                    }
                }
                Ok(ChannelMsg::Smbios(res)) => {
                    if smbios.is_pending() {
                        smbios = ChannelState::from_result(res);
                    }
                }
                Ok(ChannelMsg::Dxgi(res)) => {
                    if dxgi.is_pending() {
                        dxgi = ChannelState::from_result(res);
                    }
                }
                Ok(ChannelMsg::WmiDisks(res)) => {
                    if wmi.is_pending() {
                        wmi = ChannelState::from_result(res);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if win32.is_pending() {
                        win32 = ChannelState::Failed("worker terminated unexpectedly".into());
                    }
                    if smbios.is_pending() {
                        smbios = ChannelState::Failed("worker terminated unexpectedly".into());
                    }
                    if dxgi.is_pending() {
                        dxgi = ChannelState::Failed("worker terminated unexpectedly".into());
                    }
                    if wmi.is_pending() {
                        wmi = ChannelState::Failed("worker terminated unexpectedly".into());
                    }
                    break;
                }
            }
        }

        finalize_scan(win32, smbios, dxgi, wmi)
    }

    pub(crate) fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        match self.adapters.collect_logical_volumes() {
            Ok(raw_volumes) => {
                let mut updated = current.clone();
                updated.storage.volumes = sanitize_volumes(raw_volumes);
                updated
            }
            Err(_) => current.clone(),
        }
    }
}

fn spawn_channel<T, F>(
    thread_name: &str,
    in_flight: &Arc<AtomicBool>,
    tx: &mpsc::Sender<ChannelMsg>,
    work: F,
    wrap: fn(Result<T, String>) -> ChannelMsg,
) -> ChannelState<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return ChannelState::SkippedBusy;
    }

    let flag = Arc::clone(in_flight);
    let sender = tx.clone();
    match thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            let _guard = ArcFlagGuard(flag);
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                Ok(res) => res,
                Err(_) => Err("worker panicked".into()),
            };
            let _ = sender.send(wrap(result));
        }) {
        Ok(_) => ChannelState::Pending,
        Err(err) => {
            in_flight.store(false, Ordering::Release);
            ChannelState::Failed(format!("failed to spawn worker thread: {err}"))
        }
    }
}

#[derive(Default)]
struct ChannelResolution {
    succeeded_channels: usize,
    any_timeout: bool,
    degradation_reasons: Vec<String>,
    error_details: Vec<String>,
}

impl ChannelResolution {
    fn resolve<T>(&mut self, state: ChannelState<T>, key: &str, display_name: &str) -> Option<T> {
        match state {
            ChannelState::Ok(data) => {
                self.succeeded_channels += 1;
                Some(data)
            }
            ChannelState::TimedOut | ChannelState::Pending => {
                self.any_timeout = true;
                self.degradation_reasons
                    .push(format!("{display_name} 超时已降级"));
                self.error_details.push(format!("{key}: timeout"));
                None
            }
            ChannelState::SkippedBusy => {
                self.degradation_reasons
                    .push(format!("{display_name} 上次查询仍在后台挂起已跳过"));
                self.error_details
                    .push(format!("{key}: skipped while previous call in flight"));
                None
            }
            ChannelState::Failed(err) => {
                self.degradation_reasons
                    .push(format!("{display_name} 采集失败已降级"));
                self.error_details.push(format!("{key}: {err}"));
                None
            }
        }
    }
}

fn finalize_scan(
    win32: ChannelState<Win32CoreData>,
    smbios: ChannelState<SmbiosData>,
    dxgi: ChannelState<Vec<GpuInventory>>,
    wmi: ChannelState<Vec<PhysicalDiskInfo>>,
) -> Result<HardwareInventory, InventoryError> {
    let mut resolution = ChannelResolution::default();

    let win32_data = resolution.resolve(win32, "win32_core", "系统核心信息");
    let smbios_data = resolution.resolve(smbios, "smbios", "主板与内存明细 (SMBIOS)");
    let dxgi_data = resolution.resolve(dxgi, "dxgi", "显卡信息 (DXGI)");
    let wmi_data = resolution.resolve(wmi, "wmi_disks", "物理磁盘信息 (WMI)");

    let mut inventory = merge_channel_data(win32_data, smbios_data, dxgi_data, wmi_data);

    if resolution.degradation_reasons.is_empty() {
        return Ok(inventory);
    }

    if resolution.succeeded_channels > 0 && has_any_valid_data(&inventory) {
        inventory.partial_degradation_note = Some(format!(
            "部分硬件信息已降级：{}",
            resolution.degradation_reasons.join("；")
        ));
        return Ok(inventory);
    }

    if resolution.any_timeout {
        Err(InventoryError::Timeout)
    } else {
        Err(InventoryError::SourceFailed(
            resolution.error_details.join("; "),
        ))
    }
}

fn merge_channel_data(
    win32: Option<Win32CoreData>,
    smbios: Option<SmbiosData>,
    dxgi: Option<Vec<GpuInventory>>,
    wmi_disks: Option<Vec<PhysicalDiskInfo>>,
) -> HardwareInventory {
    let (win32_cpu, win32_mem_total, win32_mb, win32_volumes, win32_networks, win32_os) =
        match win32 {
            Some(data) => (
                sanitize_cpu(data.cpu),
                data.memory_total_bytes.filter(|&b| b > 0),
                sanitize_motherboard_bios(data.motherboard_bios),
                sanitize_volumes(data.volumes),
                sanitize_networks(data.networks),
                sanitize_os(data.os),
            ),
            None => (
                CpuInventory::default(),
                None,
                MotherboardBiosInventory::default(),
                Vec::new(),
                Vec::new(),
                OsInventory::default(),
            ),
        };

    let (smbios_cpu, smbios_modules, smbios_mb) = match smbios {
        Some(data) => (
            sanitize_cpu(data.cpu),
            sanitize_memory_modules(data.memory_modules),
            sanitize_motherboard_bios(data.motherboard_bios),
        ),
        None => (
            CpuInventory::default(),
            Vec::new(),
            MotherboardBiosInventory::default(),
        ),
    };

    let cpu = CpuInventory {
        name: smbios_cpu.name.or(win32_cpu.name),
        manufacturer: smbios_cpu.manufacturer.or(win32_cpu.manufacturer),
        physical_cores: smbios_cpu.physical_cores.or(win32_cpu.physical_cores),
        logical_processors: smbios_cpu
            .logical_processors
            .or(win32_cpu.logical_processors),
        base_clock_mhz: smbios_cpu.base_clock_mhz.or(win32_cpu.base_clock_mhz),
        architecture: smbios_cpu.architecture.or(win32_cpu.architecture),
    };

    let dimm_sum: u64 = smbios_modules
        .iter()
        .filter_map(|m| m.capacity_bytes)
        .fold(0u64, u64::saturating_add);
    let total_bytes = if dimm_sum > 0 {
        Some(win32_mem_total.map_or(dimm_sum, |w| dimm_sum.max(w)))
    } else {
        win32_mem_total
    };
    let memory = MemoryInventory {
        total_bytes,
        modules: smbios_modules,
    };

    let motherboard_bios = MotherboardBiosInventory {
        board_manufacturer: smbios_mb.board_manufacturer.or(win32_mb.board_manufacturer),
        board_product: smbios_mb.board_product.or(win32_mb.board_product),
        board_version: smbios_mb.board_version.or(win32_mb.board_version),
        bios_vendor: smbios_mb.bios_vendor.or(win32_mb.bios_vendor),
        bios_version: smbios_mb.bios_version.or(win32_mb.bios_version),
        bios_release_date: smbios_mb.bios_release_date.or(win32_mb.bios_release_date),
    };

    let gpus = dxgi.map(sanitize_gpus).unwrap_or_default();
    let disks = wmi_disks.map(sanitize_disks).unwrap_or_default();

    HardwareInventory {
        cpu,
        memory,
        gpus,
        motherboard_bios,
        storage: StorageInventory {
            disks,
            volumes: win32_volumes,
        },
        networks: win32_networks,
        os: win32_os,
        partial_degradation_note: None,
    }
}

fn has_any_valid_data(inv: &HardwareInventory) -> bool {
    inv.cpu != CpuInventory::default()
        || inv.memory != MemoryInventory::default()
        || !inv.gpus.is_empty()
        || inv.motherboard_bios != MotherboardBiosInventory::default()
        || inv.storage != StorageInventory::default()
        || !inv.networks.is_empty()
        || inv.os != OsInventory::default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use contracts::{
        CpuInventory, GpuInventory, HardwareInventory, LogicalVolumeInfo, MemoryModuleInfo,
        MotherboardBiosInventory, NetworkAdapterInventory, OsInventory, PhysicalDiskInfo,
    };

    use super::ScanTimeouts;
    use crate::InventoryScanner;
    use crate::sources::{SmbiosData, SourceAdapters, Win32CoreData};

    const GIB: u64 = 1024 * 1024 * 1024;

    type FnWin32 = Box<dyn Fn() -> Result<Win32CoreData, String> + Send + Sync>;
    type FnSmbios = Box<dyn Fn() -> Result<SmbiosData, String> + Send + Sync>;
    type FnDxgi = Box<dyn Fn() -> Result<Vec<GpuInventory>, String> + Send + Sync>;
    type FnWmi = Box<dyn Fn() -> Result<Vec<PhysicalDiskInfo>, String> + Send + Sync>;
    type FnVolumes = Box<dyn Fn() -> Result<Vec<LogicalVolumeInfo>, String> + Send + Sync>;

    struct FakeAdapters {
        win32_core: FnWin32,
        smbios: FnSmbios,
        dxgi: FnDxgi,
        wmi_disks: FnWmi,
        volumes: FnVolumes,
        win32_calls: AtomicUsize,
        smbios_calls: AtomicUsize,
        dxgi_calls: AtomicUsize,
        wmi_calls: AtomicUsize,
        volumes_calls: AtomicUsize,
    }

    impl FakeAdapters {
        fn healthy() -> Self {
            Self {
                win32_core: Box::new(|| Ok(sample_win32())),
                smbios: Box::new(|| Ok(sample_smbios())),
                dxgi: Box::new(|| Ok(sample_gpus())),
                wmi_disks: Box::new(|| Ok(sample_disks())),
                volumes: Box::new(|| Ok(sample_volumes())),
                win32_calls: AtomicUsize::new(0),
                smbios_calls: AtomicUsize::new(0),
                dxgi_calls: AtomicUsize::new(0),
                wmi_calls: AtomicUsize::new(0),
                volumes_calls: AtomicUsize::new(0),
            }
        }
    }

    impl SourceAdapters for FakeAdapters {
        fn collect_win32_core(&self) -> Result<Win32CoreData, String> {
            self.win32_calls.fetch_add(1, Ordering::SeqCst);
            (self.win32_core)()
        }

        fn collect_smbios(&self) -> Result<SmbiosData, String> {
            self.smbios_calls.fetch_add(1, Ordering::SeqCst);
            (self.smbios)()
        }

        fn collect_dxgi(&self) -> Result<Vec<GpuInventory>, String> {
            self.dxgi_calls.fetch_add(1, Ordering::SeqCst);
            (self.dxgi)()
        }

        fn collect_wmi_disks(&self) -> Result<Vec<PhysicalDiskInfo>, String> {
            self.wmi_calls.fetch_add(1, Ordering::SeqCst);
            (self.wmi_disks)()
        }

        fn collect_logical_volumes(&self) -> Result<Vec<LogicalVolumeInfo>, String> {
            self.volumes_calls.fetch_add(1, Ordering::SeqCst);
            (self.volumes)()
        }
    }

    fn sample_win32() -> Win32CoreData {
        Win32CoreData {
            cpu: CpuInventory {
                name: Some("Win32 Fallback CPU".into()),
                manufacturer: Some("AuthenticAMD".into()),
                physical_cores: Some(16),
                logical_processors: Some(32),
                base_clock_mhz: Some(4200),
                architecture: Some("x64".into()),
            },
            memory_total_bytes: Some(63 * GIB), // OS-usable RAM, slightly smaller than DIMM sum
            motherboard_bios: MotherboardBiosInventory {
                board_manufacturer: Some("ASUS Win32".into()),
                board_product: Some("ROG STRIX Win32".into()),
                board_version: Some("Rev 1.0".into()),
                bios_vendor: Some("AMI Win32".into()),
                bios_version: Some("1800".into()),
                bios_release_date: Some("2024-01-01".into()),
            },
            volumes: sample_volumes(),
            networks: vec![
                NetworkAdapterInventory {
                    name: "Wi-Fi".into(),
                    description: Some("Intel AX211".into()),
                    link_speed_mbps: Some(1200),
                    is_connected: true,
                },
                NetworkAdapterInventory {
                    name: "Ethernet".into(),
                    description: Some("Intel I225-V".into()),
                    link_speed_mbps: Some(2500),
                    is_connected: true,
                },
            ],
            os: OsInventory {
                product_name: Some("Windows 11 Pro".into()),
                display_version: Some("23H2".into()),
                build_number: Some("22631.3880".into()),
                architecture: Some("x64".into()),
            },
        }
    }

    fn sample_smbios() -> SmbiosData {
        SmbiosData {
            cpu: CpuInventory {
                name: Some("AMD Ryzen 9 7950X".into()),
                manufacturer: Some("To Be Filled By O.E.M.".into()), // falls back to Win32!
                physical_cores: None,
                logical_processors: None,
                base_clock_mhz: Some(4500),
                architecture: None,
            },
            memory_modules: vec![
                MemoryModuleInfo {
                    slot: Some("DIMM_A2".into()),
                    manufacturer: Some("G.Skill".into()),
                    part_number: Some("F5-6000".into()),
                    capacity_bytes: Some(32 * GIB),
                    speed_mhz: Some(6000),
                    memory_type: Some("DDR5".into()),
                },
                MemoryModuleInfo {
                    slot: Some("DIMM_B1".into()),
                    capacity_bytes: Some(0), // empty slot must be filtered out
                    ..Default::default()
                },
                MemoryModuleInfo {
                    slot: Some("DIMM_B2".into()),
                    manufacturer: Some("G.Skill".into()),
                    part_number: Some("F5-6000".into()),
                    capacity_bytes: Some(32 * GIB),
                    speed_mhz: Some(6000),
                    memory_type: Some("DDR5".into()),
                },
            ],
            motherboard_bios: MotherboardBiosInventory {
                board_manufacturer: Some("ASUSTeK COMPUTER INC.".into()),
                board_product: Some("Default string".into()), // OEM placeholder -> Win32 fallback!
                board_version: Some("Rev 2.0".into()),
                bios_vendor: Some("American Megatrends Inc.".into()),
                bios_version: Some("2007".into()),
                bios_release_date: None, // missing -> Win32 fallback!
            },
        }
    }

    fn sample_gpus() -> Vec<GpuInventory> {
        vec![
            GpuInventory {
                name: "AMD Radeon Graphics".into(),
                vendor: Some("AMD".into()),
                dedicated_vram_bytes: Some(512 * 1024 * 1024),
                driver_version: Some("31.0".into()),
                is_discrete: false,
            },
            GpuInventory {
                name: "NVIDIA GeForce RTX 4090".into(),
                vendor: Some("NVIDIA".into()),
                dedicated_vram_bytes: Some(24 * GIB),
                driver_version: Some("560.94".into()),
                is_discrete: true,
            },
        ]
    }

    fn sample_disks() -> Vec<PhysicalDiskInfo> {
        vec![PhysicalDiskInfo {
            model: "Samsung SSD 990 PRO".into(),
            interface_type: Some("NVMe".into()),
            media_type: Some("SSD".into()),
            size_bytes: Some(2048 * GIB),
        }]
    }

    fn sample_volumes() -> Vec<LogicalVolumeInfo> {
        vec![
            LogicalVolumeInfo {
                mount_point: "D:\\".into(),
                label: Some("Data".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 1024 * GIB,
                free_bytes: 600 * GIB,
            },
            LogicalVolumeInfo {
                mount_point: "C:\\".into(),
                label: Some("System".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 512 * GIB,
                free_bytes: 200 * GIB,
            },
        ]
    }

    #[test]
    fn scan_merges_four_channels_with_smbios_precedence_and_sanitization() {
        let adapters = Arc::new(FakeAdapters::healthy());
        let scanner = InventoryScanner::with_adapters_and_timeouts(
            adapters,
            ScanTimeouts {
                wmi_timeout: Duration::from_secs(1),
                total_timeout: Duration::from_secs(2),
            },
        );

        let inv = scanner
            .scan()
            .expect("healthy 4-channel scan should succeed");
        assert_eq!(inv.partial_degradation_note, None);

        // CPU: SMBIOS overrides name/clock, placeholder manufacturer falls back to Win32,
        // Win32 supplies cores/threads/arch.
        assert_eq!(inv.cpu.name.as_deref(), Some("AMD Ryzen 9 7950X"));
        assert_eq!(inv.cpu.manufacturer.as_deref(), Some("AuthenticAMD"));
        assert_eq!(inv.cpu.physical_cores, Some(16));
        assert_eq!(inv.cpu.logical_processors, Some(32));
        assert_eq!(inv.cpu.base_clock_mhz, Some(4500));
        assert_eq!(inv.cpu.architecture.as_deref(), Some("x64"));

        // Memory: total_bytes uses sum of valid installed DIMMs (64 GiB) over Win32 63 GiB;
        // 0-byte empty slot filtered, slot order preserved.
        assert_eq!(inv.memory.total_bytes, Some(64 * GIB));
        assert_eq!(inv.memory.modules.len(), 2);
        assert_eq!(inv.memory.modules[0].slot.as_deref(), Some("DIMM_A2"));
        assert_eq!(inv.memory.modules[1].slot.as_deref(), Some("DIMM_B2"));

        // Motherboard/BIOS: SMBIOS wins where valid; OEM placeholder & missing date fall back to Win32.
        assert_eq!(
            inv.motherboard_bios.board_manufacturer.as_deref(),
            Some("ASUSTeK COMPUTER INC.")
        );
        assert_eq!(
            inv.motherboard_bios.board_product.as_deref(),
            Some("ROG STRIX Win32")
        );
        assert_eq!(
            inv.motherboard_bios.board_version.as_deref(),
            Some("Rev 2.0")
        );
        assert_eq!(
            inv.motherboard_bios.bios_vendor.as_deref(),
            Some("American Megatrends Inc.")
        );
        assert_eq!(inv.motherboard_bios.bios_version.as_deref(), Some("2007"));
        assert_eq!(
            inv.motherboard_bios.bios_release_date.as_deref(),
            Some("2024-01-01")
        );

        // GPU discrete first
        assert_eq!(inv.gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(inv.gpus[1].name, "AMD Radeon Graphics");

        // Storage disks from WMI + volumes from Win32 sorted ascending
        assert_eq!(inv.storage.disks.len(), 1);
        assert_eq!(inv.storage.volumes[0].mount_point, "C:\\");
        assert_eq!(inv.storage.volumes[1].mount_point, "D:\\");

        // Networks sorted descending by speed
        assert_eq!(inv.networks[0].name, "Ethernet");
        assert_eq!(inv.networks[1].name, "Wi-Fi");
    }

    #[test]
    fn memory_total_falls_back_to_win32_when_smbios_has_no_valid_dimms() {
        let mut adapters = FakeAdapters::healthy();
        adapters.smbios = Box::new(|| Err("smbios table unavailable".into()));
        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts::default(),
        );

        let inv = scanner.scan().expect("should degrade gracefully");
        assert_eq!(inv.memory.total_bytes, Some(63 * GIB));
        assert!(inv.memory.modules.is_empty());
        assert!(inv.partial_degradation_note.is_some());
    }

    #[test]
    fn refresh_volumes_only_calls_volume_enumerator_and_preserves_other_fields() {
        let mut adapters = FakeAdapters::healthy();
        adapters.volumes = Box::new(|| {
            Ok(vec![
                LogicalVolumeInfo {
                    mount_point: "E:\\".into(),
                    label: Some("USB".into()),
                    file_system: Some("exFAT".into()),
                    total_bytes: 128 * GIB,
                    free_bytes: 100 * GIB,
                },
                LogicalVolumeInfo {
                    mount_point: "C:\\".into(),
                    label: Some("System".into()),
                    file_system: Some("NTFS".into()),
                    total_bytes: 512 * GIB,
                    free_bytes: 150 * GIB,
                },
            ])
        });
        let adapters = Arc::new(adapters);
        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::clone(&adapters) as Arc<dyn SourceAdapters>,
            ScanTimeouts::default(),
        );

        let mut current = HardwareInventory {
            cpu: sample_win32().cpu,
            gpus: sample_gpus(),
            storage: contracts::StorageInventory {
                disks: sample_disks(),
                volumes: sample_volumes(),
            },
            partial_degradation_note: Some("已有降级说明".into()),
            ..Default::default()
        };
        current
            .storage
            .volumes
            .sort_by(|a, b| a.mount_point.cmp(&b.mount_point));

        let refreshed = scanner.refresh_volumes(&current);

        // Must NOT invoke any full-scan channel
        assert_eq!(adapters.win32_calls.load(Ordering::SeqCst), 0);
        assert_eq!(adapters.smbios_calls.load(Ordering::SeqCst), 0);
        assert_eq!(adapters.dxgi_calls.load(Ordering::SeqCst), 0);
        assert_eq!(adapters.wmi_calls.load(Ordering::SeqCst), 0);
        assert_eq!(adapters.volumes_calls.load(Ordering::SeqCst), 1);

        // Volumes updated and sorted
        assert_eq!(refreshed.storage.volumes.len(), 2);
        assert_eq!(refreshed.storage.volumes[0].mount_point, "C:\\");
        assert_eq!(refreshed.storage.volumes[0].free_bytes, 150 * GIB);
        assert_eq!(refreshed.storage.volumes[1].mount_point, "E:\\");

        // All other fields, disks, and partial_degradation_note preserved verbatim
        assert_eq!(refreshed.cpu, current.cpu);
        assert_eq!(refreshed.gpus, current.gpus);
        assert_eq!(refreshed.storage.disks, current.storage.disks);
        assert_eq!(
            refreshed.partial_degradation_note,
            current.partial_degradation_note
        );
    }

    #[test]
    fn refresh_volumes_preserves_existing_volumes_on_failure() {
        let mut adapters = FakeAdapters::healthy();
        adapters.volumes = Box::new(|| Err("GetLogicalDrives failed".into()));
        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts::default(),
        );

        let current = HardwareInventory {
            storage: contracts::StorageInventory {
                disks: sample_disks(),
                volumes: sample_volumes(),
            },
            ..Default::default()
        };

        let refreshed = scanner.refresh_volumes(&current);
        assert_eq!(refreshed, current);
    }

    #[test]
    fn concurrent_scan_returns_single_flight_busy_and_recovers_after_completion() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));

        let mut adapters = FakeAdapters::healthy();
        adapters.win32_core = Box::new(move || {
            let tx = entered_tx.lock().unwrap().take();
            if let Some(tx) = tx {
                let _ = tx.send(());
            }
            let rx = release_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.recv();
            }
            Ok(sample_win32())
        });

        let scanner = Arc::new(InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts {
                wmi_timeout: Duration::from_secs(2),
                total_timeout: Duration::from_secs(3),
            },
        ));

        let scanner_first = Arc::clone(&scanner);
        let first_handle = std::thread::spawn(move || scanner_first.scan());

        // Wait until first scan is actively inside win32_core.
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first scan should enter win32_core");

        // Overlapping scan must immediately return SingleFlightBusy.
        assert_eq!(scanner.scan(), Err(crate::InventoryError::SingleFlightBusy));

        // Release first scan and verify it completes cleanly.
        let _ = release_tx.send(());
        let first_result = first_handle.join().expect("first thread should not panic");
        assert!(first_result.is_ok(), "first scan should succeed");

        // Next scan after completion must succeed normally.
        let next_result = scanner.scan();
        assert!(next_result.is_ok(), "subsequent scan should succeed");
    }

    #[test]
    fn wmi_timeout_degrades_at_wmi_budget_and_skips_hung_thread_until_natural_exit() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        let (exited_tx, exited_rx) = std::sync::mpsc::channel::<()>();
        let exited_tx = std::sync::Mutex::new(Some(exited_tx));

        let mut adapters = FakeAdapters::healthy();
        adapters.wmi_disks = Box::new(move || {
            let rx = release_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.recv();
                let tx = exited_tx.lock().unwrap().take();
                if let Some(tx) = tx {
                    let _ = tx.send(());
                }
            }
            Ok(sample_disks())
        });
        let adapters = Arc::new(adapters);

        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::clone(&adapters) as Arc<dyn SourceAdapters>,
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(80),
                total_timeout: Duration::from_millis(2000),
            },
        );

        // Scan #1: WMI hangs past 80ms -> must degrade promptly (well before 2000ms total budget).
        let started = std::time::Instant::now();
        let first = scanner
            .scan()
            .expect("scan #1 should partially degrade rather than fail");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "scan #1 should stop at WMI timeout, took {elapsed:?}"
        );
        assert!(first.storage.disks.is_empty());
        assert_eq!(first.cpu.name.as_deref(), Some("AMD Ryzen 9 7950X"));
        assert!(!first.gpus.is_empty());
        assert!(
            first
                .partial_degradation_note
                .as_deref()
                .is_some_and(|n| n.contains("WMI") && n.contains("超时")),
            "unexpected note: {:?}",
            first.partial_degradation_note
        );
        assert_eq!(adapters.wmi_calls.load(Ordering::SeqCst), 1);

        // Scan #2: hung WMI thread still active -> must skip WMI immediately without spawning another thread.
        let started_second = std::time::Instant::now();
        let second = scanner
            .scan()
            .expect("scan #2 should succeed by skipping hung WMI");
        assert!(
            started_second.elapsed() < Duration::from_millis(500),
            "scan #2 should not wait on skipped WMI"
        );
        assert!(second.storage.disks.is_empty());
        assert_eq!(second.cpu.name.as_deref(), Some("AMD Ryzen 9 7950X"));
        assert!(
            second
                .partial_degradation_note
                .as_deref()
                .is_some_and(|n| n.contains("WMI") && n.contains("跳过")),
            "unexpected skip note: {:?}",
            second.partial_degradation_note
        );
        assert_eq!(
            adapters.wmi_calls.load(Ordering::SeqCst),
            1,
            "must not spawn duplicate WMI call while previous one is hung"
        );

        // Let the hung WMI thread exit naturally.
        let _ = release_tx.send(());
        exited_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("hung WMI thread should exit");

        // Give the worker's Drop guard a brief window to clear the in-flight flag, then verify scan #3 recovers.
        let mut recovered = None;
        for _ in 0..20 {
            let res = scanner.scan().expect("scan #3 should succeed");
            if !res.storage.disks.is_empty() {
                recovered = Some(res);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let third = recovered.expect("WMI channel should recover after hung thread exits");
        assert_eq!(third.storage.disks.len(), 1);
        assert_eq!(third.partial_degradation_note, None);
        assert_eq!(adapters.wmi_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn total_timeout_degrades_with_partial_success_and_returns_timeout_when_none_succeed() {
        // Case A: DXGI hangs past total timeout while other channels succeed -> Ok with degradation note.
        let (dxgi_release_tx, dxgi_release_rx) = std::sync::mpsc::channel::<()>();
        let dxgi_release_rx = std::sync::Mutex::new(Some(dxgi_release_rx));
        let mut partial_adapters = FakeAdapters::healthy();
        partial_adapters.dxgi = Box::new(move || {
            let rx = dxgi_release_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.recv();
            }
            Ok(sample_gpus())
        });
        let partial_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(partial_adapters),
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(60),
                total_timeout: Duration::from_millis(120),
            },
        );
        let partial = partial_scanner
            .scan()
            .expect("should return partial data at total deadline");
        assert!(partial.gpus.is_empty());
        assert_eq!(partial.cpu.name.as_deref(), Some("AMD Ryzen 9 7950X"));
        assert!(
            partial
                .partial_degradation_note
                .as_deref()
                .is_some_and(|n| n.contains("DXGI") && n.contains("超时")),
            "unexpected note: {:?}",
            partial.partial_degradation_note
        );
        let _ = dxgi_release_tx.send(());

        // Case B: All 4 channels hang past total timeout -> Err(InventoryError::Timeout).
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let wait_gate = |g: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>| {
            let (lock, cvar) = &*g;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
        };
        let g1 = Arc::clone(&gate);
        let g2 = Arc::clone(&gate);
        let g3 = Arc::clone(&gate);
        let g4 = Arc::clone(&gate);
        let mut all_hung = FakeAdapters::healthy();
        all_hung.win32_core = Box::new(move || {
            wait_gate(Arc::clone(&g1));
            Ok(sample_win32())
        });
        all_hung.smbios = Box::new(move || {
            wait_gate(Arc::clone(&g2));
            Ok(sample_smbios())
        });
        all_hung.dxgi = Box::new(move || {
            wait_gate(Arc::clone(&g3));
            Ok(sample_gpus())
        });
        all_hung.wmi_disks = Box::new(move || {
            wait_gate(Arc::clone(&g4));
            Ok(sample_disks())
        });
        let hung_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(all_hung),
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(50),
                total_timeout: Duration::from_millis(100),
            },
        );
        assert_eq!(hung_scanner.scan(), Err(crate::InventoryError::Timeout));
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        drop((gate_tx, gate_rx));

        // Case C: 3 channels fail immediately + WMI hangs past WMI timeout -> Err(InventoryError::Timeout).
        let (wmi_tx, wmi_rx) = std::sync::mpsc::channel::<()>();
        let wmi_rx = std::sync::Mutex::new(Some(wmi_rx));
        let mut mixed_fail = FakeAdapters::healthy();
        mixed_fail.win32_core = Box::new(|| Err("win32 failed".into()));
        mixed_fail.smbios = Box::new(|| Err("smbios failed".into()));
        mixed_fail.dxgi = Box::new(|| Err("dxgi failed".into()));
        mixed_fail.wmi_disks = Box::new(move || {
            let rx = wmi_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.recv();
            }
            Ok(sample_disks())
        });
        let mixed_scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(mixed_fail),
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(60),
                total_timeout: Duration::from_millis(1000),
            },
        );
        assert_eq!(mixed_scanner.scan(), Err(crate::InventoryError::Timeout));
        let _ = wmi_tx.send(());
    }

    #[test]
    fn all_channels_non_timeout_errors_return_source_failed() {
        let mut adapters = FakeAdapters::healthy();
        adapters.win32_core = Box::new(|| Err("win32 boom".into()));
        adapters.smbios = Box::new(|| Err("smbios boom".into()));
        adapters.dxgi = Box::new(|| Err("dxgi boom".into()));
        adapters.wmi_disks = Box::new(|| Err("wmi boom".into()));

        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts::default(),
        );
        match scanner.scan() {
            Err(crate::InventoryError::SourceFailed(msg)) => {
                assert!(msg.contains("win32 boom"), "msg: {msg}");
                assert!(msg.contains("wmi boom"), "msg: {msg}");
            }
            other => panic!("expected SourceFailed, got {other:?}"),
        }
    }

    #[test]
    fn default_timeouts_match_contract_3s_wmi_and_5s_total() {
        let defaults = ScanTimeouts::default();
        assert_eq!(defaults.wmi_timeout, Duration::from_secs(3));
        assert_eq!(defaults.total_timeout, Duration::from_secs(5));
    }

    #[test]
    fn empty_channel_success_plus_timeouts_returns_timeout_error() {
        let (wmi_tx, wmi_rx) = std::sync::mpsc::channel::<()>();
        let wmi_rx = std::sync::Mutex::new(Some(wmi_rx));

        let mut adapters = FakeAdapters::healthy();
        adapters.win32_core = Box::new(|| Err("win32 failed".into()));
        adapters.smbios = Box::new(|| Err("smbios failed".into()));
        // DXGI returns Ok(empty) — no valid hardware inventory data produced.
        adapters.dxgi = Box::new(|| Ok(Vec::new()));
        adapters.wmi_disks = Box::new(move || {
            let rx = wmi_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.recv();
            }
            Ok(sample_disks())
        });

        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(60),
                total_timeout: Duration::from_millis(500),
            },
        );

        assert_eq!(scanner.scan(), Err(crate::InventoryError::Timeout));
        let _ = wmi_tx.send(());
    }

    #[test]
    fn memory_total_never_undercounts_win32_when_smbios_dimm_sum_is_incomplete() {
        let mut adapters = FakeAdapters::healthy();
        adapters.win32_core = Box::new(|| {
            let mut core = sample_win32();
            core.memory_total_bytes = Some(31 * GIB);
            Ok(core)
        });
        adapters.smbios = Box::new(|| {
            Ok(SmbiosData {
                memory_modules: vec![
                    MemoryModuleInfo {
                        slot: Some("DIMM_A1".into()),
                        capacity_bytes: Some(16 * GIB),
                        speed_mhz: Some(5600),
                        memory_type: Some("DDR5".into()),
                        ..Default::default()
                    },
                    MemoryModuleInfo {
                        slot: Some("DIMM_B1".into()),
                        capacity_bytes: None, // Unknown size or soldered RAM omitted
                        speed_mhz: Some(5600),
                        memory_type: Some("DDR5".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            })
        });

        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts::default(),
        );
        let inv = scanner.scan().expect("scan should succeed");
        assert_eq!(inv.memory.total_bytes, Some(31 * GIB));
        assert_eq!(inv.memory.modules.len(), 2);
    }

    #[test]
    fn panicked_worker_reports_failed_immediately_without_waiting_for_total_deadline() {
        let (wmi_tx, wmi_rx) = std::sync::mpsc::channel::<()>();
        let wmi_rx = std::sync::Mutex::new(Some(wmi_rx));

        let mut adapters = FakeAdapters::healthy();
        adapters.smbios = Box::new(|| panic!("simulated smbios worker panic"));
        adapters.wmi_disks = Box::new(move || {
            let rx = wmi_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.recv();
            }
            Ok(sample_disks())
        });

        let scanner = InventoryScanner::with_adapters_and_timeouts(
            Arc::new(adapters),
            ScanTimeouts {
                wmi_timeout: Duration::from_millis(60),
                total_timeout: Duration::from_millis(2000),
            },
        );

        let started = std::time::Instant::now();
        let inv = scanner
            .scan()
            .expect("panicked smbios + hung wmi should still return partial inventory");
        let elapsed = started.elapsed();

        let _ = wmi_tx.send(());

        assert!(
            elapsed < Duration::from_millis(1000),
            "panicked worker should not stall scan until total_deadline, took {elapsed:?}"
        );
        let note = inv
            .partial_degradation_note
            .as_deref()
            .expect("must record degradation note for panicked SMBIOS and timed-out WMI");
        assert!(
            note.contains("SMBIOS) 采集失败已降级"),
            "panicked SMBIOS must be reported as Failed, not TimedOut: {note}"
        );
        assert!(
            note.contains("WMI) 超时已降级"),
            "hung WMI must be reported as TimedOut: {note}"
        );
    }
}
