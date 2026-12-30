//! Internal OS probe traits and bundle used by [`crate::MetricsSampler`].
//!
//! Exposed publicly only when the `test-support` Cargo feature is enabled so
//! black-box integration tests can inject deterministic OS doubles while
//! production builds expose only the `C-01@v1` surface.

/// Error returned by an OS probe operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeError {
    /// Explicit OS access-denied error (`ERROR_ACCESS_DENIED`,
    /// `STATUS_ACCESS_DENIED`, `PDH_ACCESS_DENIED`, etc.).
    PermissionRestricted,
    /// Temporary or unrecoverable probe failure (missing counter, invalid
    /// handle, OS API failure, etc.).
    Unavailable(String),
    /// Differential counter requires another sample to establish a valid
    /// baseline (e.g., first `PdhCollectQueryData` after opening a query).
    NeedsBaseline,
}

/// Raw physical memory reading from `GlobalMemoryStatusEx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRawSample {
    pub total_bytes: u64,
    pub avail_bytes: u64,
}

/// Raw CPU PDH counter values collected in a single query tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CpuPdhSample {
    /// `\Processor Information(_Total)\% Processor Utility` (may exceed 100% under turbo).
    pub utility_percent: f64,
    /// `\Processor Information(_Total)\% Processor Performance`.
    pub performance_percent: Option<f64>,
    /// `\Processor Information(_Total)\Processor Frequency` (in MHz).
    pub base_frequency_mhz: Option<f64>,
}

/// Raw cumulative CPU ticks from `GetSystemTimes` (100-ns intervals).
///
/// Note: on Windows, `kernel` includes `idle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemTimesSample {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// Windows adapter LUID (`HighPart`, `LowPart`) used to correlate DXGI adapters
/// with PDH `GPU Engine` and `GPU Adapter Memory` counter instances.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GpuLuid {
    pub high: i32,
    pub low: u32,
}

/// Raw GPU adapter metadata discovered via DXGI and `CfgMgr32`.
///
/// Also carries `pnp_instance_id`, `pci_bdf`, and `vendor_id` needed by
/// downstream thermal probes (e.g., `CfgMgr32` `D0`-gated NVML).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuAdapterInfo {
    pub name: String,
    pub luid: GpuLuid,
    pub vendor_id: u32,
    pub device_id: u32,
    pub subsys_id: u32,
    pub revision: u32,
    pub dedicated_vram_bytes: u64,
    pub is_software: bool,
    /// PnP Device Instance ID from `CfgMgr32`, if available.
    pub pnp_instance_id: Option<String>,
    /// PCI bus number from `DEVPKEY_Device_BusNumber`, if available.
    pub pci_bus: Option<u32>,
    /// PCI Bus:Device.Function (`0000:BB:DD.F`) from `CfgMgr32`, if available.
    pub pci_bdf: Option<String>,
}

/// Single PDH `GPU Engine` utilization counter entry.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuEngineEntry {
    pub luid: GpuLuid,
    pub engine_type: String,
    pub utilization_percent: f64,
}

/// Single PDH `GPU Adapter Memory` dedicated usage entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuMemoryEntry {
    pub luid: GpuLuid,
    pub dedicated_used_bytes: u64,
}

/// Raw GPU PDH counter entries collected in a single query tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuPdhSample {
    pub engine_entries: Vec<GpuEngineEntry>,
    pub memory_entries: Vec<GpuMemoryEntry>,
    pub engine_permission_restricted: bool,
    pub memory_permission_restricted: bool,
}

/// Raw physical disk PDH counter values collected in a single query tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiskPdhSample {
    /// `\PhysicalDisk(_Total)\Disk Read Bytes/sec`.
    pub read_bytes_per_sec: f64,
    /// `\PhysicalDisk(_Total)\Disk Write Bytes/sec`.
    pub write_bytes_per_sec: f64,
}

/// Raw network interface row read from `GetIfTable2` (`MIB_IF_ROW2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawNetworkInterface {
    /// Reboot-stable `InterfaceGuid` string.
    pub interface_guid: String,
    /// Human-readable adapter name (`Alias`, falling back to `Description`).
    pub name: String,
    /// `true` when `MIB_IF_ROW2.Type == IF_TYPE_SOFTWARE_LOOPBACK`.
    pub is_loopback: bool,
    /// `MIB_IF_ROW2.InterfaceAndOperStatusFlags.HardwareInterface`.
    pub is_hardware: bool,
    /// `MIB_IF_ROW2.InterfaceAndOperStatusFlags.FilterInterface`.
    pub is_filter: bool,
    /// `true` when `MIB_IF_ROW2.OperStatus == IfOperStatusUp`.
    pub is_oper_up: bool,
    /// Cumulative received octets (`InOctets`).
    pub in_octets: u64,
    /// Cumulative transmitted octets (`OutOctets`).
    pub out_octets: u64,
}

/// OS probe for physical memory metrics (`GlobalMemoryStatusEx`).
pub trait MemoryProbe: Send {
    /// Verifies that the memory probe can initialize on this host.
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Ok(())
    }

    /// Reads current total and available physical memory in bytes.
    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError>;
}

/// OS probe for CPU PDH counters (`% Processor Utility`, `% Processor Performance`, `Processor Frequency`).
pub trait CpuPdhProbe: Send {
    /// Opens the independent CPU PDH query and adds required counters.
    fn open(&mut self) -> Result<(), ProbeError>;

    /// Closes the CPU PDH query handle if open.
    fn close(&mut self);

    /// Collects and formats CPU PDH counter values.
    fn collect(&mut self) -> Result<CpuPdhSample, ProbeError>;
}

/// OS fallback probe for CPU utilization (`GetSystemTimes`) and clock frequency
/// (`CallNtPowerInformation`) used while CPU PDH is in backoff.
pub trait CpuFallbackProbe: Send {
    /// Verifies that the CPU fallback probe can initialize on this host.
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Ok(())
    }

    /// Reads cumulative idle, kernel (including idle), and user CPU times.
    fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError>;

    /// Reads current CPU clock frequency in MHz.
    fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError>;
}

/// OS probe for GPU adapter enumeration (DXGI + `CfgMgr32`).
pub trait GpuDiscoveryProbe: Send {
    /// Enumerates all adapters reported by the graphics subsystem.
    fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError>;
}

/// OS probe for GPU PDH counters (`GPU Engine` and `GPU Adapter Memory`).
pub trait GpuPdhProbe: Send {
    /// Opens the independent GPU PDH query and adds wildcard counters.
    fn open(&mut self) -> Result<(), ProbeError>;

    /// Closes the GPU PDH query handle if open.
    fn close(&mut self);

    /// Collects and formats GPU PDH counter arrays.
    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError>;
}

/// OS probe for physical disk PDH counters (`Disk Read Bytes/sec`, `Disk Write Bytes/sec`).
pub trait DiskPdhProbe: Send {
    /// Opens the independent Disk PDH query and adds required counters.
    fn open(&mut self) -> Result<(), ProbeError>;

    /// Closes the Disk PDH query handle if open.
    fn close(&mut self);

    /// Collects and formats Disk PDH counter values.
    fn collect(&mut self) -> Result<DiskPdhSample, ProbeError>;
}

/// OS probe for network interface table snapshots (`GetIfTable2`).
pub trait NetworkProbe: Send {
    /// Verifies that the network probe can initialize on this host.
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Ok(())
    }

    /// Reads the current snapshot of OS network interfaces.
    fn read_interfaces(&mut self) -> Result<Vec<RawNetworkInterface>, ProbeError>;
}

/// Sanitize a percentage value into `0.0..=100.0`, rejecting `NaN` and `Inf`.
pub(crate) fn sanitize_percent(value: f64) -> Option<f32> {
    if !value.is_finite() {
        return None;
    }
    Some(value.clamp(0.0, 100.0) as f32)
}

/// Sanitize a positive frequency in GHz, rejecting `NaN`, `Inf`, and `<= 0.0`.
pub(crate) fn sanitize_frequency_ghz(value: f64) -> Option<f32> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value as f32)
}

/// Sanitize a non-negative throughput in bytes/sec, rejecting `NaN`, `Inf`, and `< 0.0`.
pub(crate) fn sanitize_bytes_per_sec(value: f64) -> Option<u64> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(value.round() as u64)
}

struct UnavailableMemoryProbe;

impl MemoryProbe for UnavailableMemoryProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("memory probe unavailable".into()))
    }

    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
        Err(ProbeError::Unavailable("memory probe unavailable".into()))
    }
}

struct UnavailableCpuPdhProbe;

impl CpuPdhProbe for UnavailableCpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("cpu pdh probe unavailable".into()))
    }

    fn close(&mut self) {}

    fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
        Err(ProbeError::Unavailable("cpu pdh probe unavailable".into()))
    }
}

struct UnavailableCpuFallbackProbe;

impl CpuFallbackProbe for UnavailableCpuFallbackProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable(
            "cpu fallback probe unavailable".into(),
        ))
    }

    fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError> {
        Err(ProbeError::Unavailable(
            "cpu fallback probe unavailable".into(),
        ))
    }

    fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError> {
        Err(ProbeError::Unavailable(
            "cpu fallback probe unavailable".into(),
        ))
    }
}

struct UnavailableGpuDiscoveryProbe;

impl GpuDiscoveryProbe for UnavailableGpuDiscoveryProbe {
    fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError> {
        Err(ProbeError::Unavailable(
            "gpu discovery probe unavailable".into(),
        ))
    }
}

struct UnavailableGpuPdhProbe;

impl GpuPdhProbe for UnavailableGpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("gpu pdh probe unavailable".into()))
    }

    fn close(&mut self) {}

    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
        Err(ProbeError::Unavailable("gpu pdh probe unavailable".into()))
    }
}

struct UnavailableDiskPdhProbe;

impl DiskPdhProbe for UnavailableDiskPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("disk pdh probe unavailable".into()))
    }

    fn close(&mut self) {}

    fn collect(&mut self) -> Result<DiskPdhSample, ProbeError> {
        Err(ProbeError::Unavailable("disk pdh probe unavailable".into()))
    }
}

struct UnavailableNetworkProbe;

impl NetworkProbe for UnavailableNetworkProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("network probe unavailable".into()))
    }

    fn read_interfaces(&mut self) -> Result<Vec<RawNetworkInterface>, ProbeError> {
        Err(ProbeError::Unavailable("network probe unavailable".into()))
    }
}

/// Collection of OS probes injected into [`crate::MetricsSampler`].
///
/// `ProbeBundle::default()` initializes all probes as unavailable stubs so tests
/// only need to attach the channels they want to exercise.
pub struct ProbeBundle {
    pub(crate) memory: Box<dyn MemoryProbe>,
    pub(crate) cpu_pdh: Box<dyn CpuPdhProbe>,
    pub(crate) cpu_fallback: Box<dyn CpuFallbackProbe>,
    pub(crate) gpu_discovery: Box<dyn GpuDiscoveryProbe>,
    pub(crate) gpu_pdh: Box<dyn GpuPdhProbe>,
    pub(crate) disk_pdh: Box<dyn DiskPdhProbe>,
    pub(crate) network: Box<dyn NetworkProbe>,
}

impl Default for ProbeBundle {
    fn default() -> Self {
        Self {
            memory: Box::new(UnavailableMemoryProbe),
            cpu_pdh: Box::new(UnavailableCpuPdhProbe),
            cpu_fallback: Box::new(UnavailableCpuFallbackProbe),
            gpu_discovery: Box::new(UnavailableGpuDiscoveryProbe),
            gpu_pdh: Box::new(UnavailableGpuPdhProbe),
            disk_pdh: Box::new(UnavailableDiskPdhProbe),
            network: Box::new(UnavailableNetworkProbe),
        }
    }
}

impl ProbeBundle {
    /// Creates a bundle backed by real platform OS probes.
    pub(crate) fn native() -> Self {
        Self {
            memory: crate::memory::native_memory_probe(),
            cpu_pdh: crate::cpu::native_cpu_pdh_probe(),
            cpu_fallback: crate::cpu::native_cpu_fallback_probe(),
            gpu_discovery: crate::gpu::native_gpu_discovery_probe(),
            gpu_pdh: crate::gpu::native_gpu_pdh_probe(),
            disk_pdh: crate::disk::native_disk_pdh_probe(),
            network: crate::network::native_network_probe(),
        }
    }

    /// Replaces the memory probe.
    #[cfg(feature = "test-support")]
    pub fn with_memory<P: MemoryProbe + 'static>(mut self, probe: P) -> Self {
        self.memory = Box::new(probe);
        self
    }

    /// Replaces the CPU PDH probe.
    #[cfg(feature = "test-support")]
    pub fn with_cpu_pdh<P: CpuPdhProbe + 'static>(mut self, probe: P) -> Self {
        self.cpu_pdh = Box::new(probe);
        self
    }

    /// Replaces the CPU fallback probe (`GetSystemTimes` / `CallNtPowerInformation`).
    #[cfg(feature = "test-support")]
    pub fn with_cpu_fallback<P: CpuFallbackProbe + 'static>(mut self, probe: P) -> Self {
        self.cpu_fallback = Box::new(probe);
        self
    }

    /// Replaces the GPU discovery probe (DXGI + `CfgMgr32`).
    #[cfg(feature = "test-support")]
    pub fn with_gpu_discovery<P: GpuDiscoveryProbe + 'static>(mut self, probe: P) -> Self {
        self.gpu_discovery = Box::new(probe);
        self
    }

    /// Replaces the GPU PDH probe (`GPU Engine` / `GPU Adapter Memory`).
    #[cfg(feature = "test-support")]
    pub fn with_gpu_pdh<P: GpuPdhProbe + 'static>(mut self, probe: P) -> Self {
        self.gpu_pdh = Box::new(probe);
        self
    }

    /// Replaces the physical disk PDH probe.
    #[cfg(feature = "test-support")]
    pub fn with_disk_pdh<P: DiskPdhProbe + 'static>(mut self, probe: P) -> Self {
        self.disk_pdh = Box::new(probe);
        self
    }

    /// Replaces the network interface probe (`GetIfTable2`).
    #[cfg(feature = "test-support")]
    pub fn with_network<P: NetworkProbe + 'static>(mut self, probe: P) -> Self {
        self.network = Box::new(probe);
        self
    }
}
