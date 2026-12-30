use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Schema version for persisted `config.toml` files (`C-05@v1`).
pub const SCHEMA_VERSION: u32 = 1;

/// Polling cadence for live **Metric Snapshot** updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshInterval {
    #[default]
    OneSec,
    TwoSec,
    FiveSec,
}

impl RefreshInterval {
    pub const fn as_secs(self) -> u64 {
        match self {
            Self::OneSec => 1,
            Self::TwoSec => 2,
            Self::FiveSec => 5,
        }
    }

    pub const fn as_duration(self) -> Duration {
        Duration::from_secs(self.as_secs())
    }
}

/// Z-order mode for the **Compact View**.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowLayer {
    #[default]
    Desktop,
    AlwaysOnTop,
}

/// Visual theme preference for **Compact View** and **Detail View**.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}

/// Discrete translucent background opacity presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpacityPreset {
    Opaque100,
    #[default]
    Alpha85,
    Alpha70,
    Alpha50,
    Alpha30,
}

impl OpacityPreset {
    pub const fn alpha_percent(self) -> u8 {
        match self {
            Self::Opaque100 => 100,
            Self::Alpha85 => 85,
            Self::Alpha70 => 70,
            Self::Alpha50 => 50,
            Self::Alpha30 => 30,
        }
    }

    pub const fn alpha_f32(self) -> f32 {
        match self {
            Self::Opaque100 => 1.0,
            Self::Alpha85 => 0.85,
            Self::Alpha70 => 0.70,
            Self::Alpha50 => 0.50,
            Self::Alpha30 => 0.30,
        }
    }
}

/// Rolling file log verbosity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    #[default]
    Warn,
    Info,
    Debug,
    Trace,
}

/// Work-area edge attachment for **Display Anchor** snapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeAnchor {
    #[default]
    None,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Persisted multi-monitor placement of the **Compact View**.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayAnchor {
    pub monitor_device_path: String,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub offset_x_dip: f32,
    #[serde(default)]
    pub offset_y_dip: f32,
    #[serde(default)]
    pub anchor: EdgeAnchor,
}

/// Visibility toggles for the 5 live metric categories in **Compact View**.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetricVisibility {
    pub cpu: bool,
    pub memory: bool,
    pub gpu: bool,
    pub disk: bool,
    pub network: bool,
}

impl Default for MetricVisibility {
    fn default() -> Self {
        Self {
            cpu: true,
            memory: true,
            gpu: true,
            disk: true,
            network: true,
        }
    }
}

/// Target device selection for GPU and network monitoring.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetricsSelection {
    /// `None` auto-selects the primary discrete GPU (falling back to integrated GPU).
    pub gpu_id: Option<String>,
    /// `None` aggregates all active physical NICs.
    pub nic_id: Option<String>,
}

/// Persisted application configuration (`config.toml`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub refresh_interval: RefreshInterval,
    pub visible_metrics: MetricVisibility,
    pub selection: MetricsSelection,
    pub window_layer: WindowLayer,
    pub locked: bool,
    pub click_through: bool,
    pub theme: ThemeMode,
    pub opacity: OpacityPreset,
    pub display_anchor: Option<DisplayAnchor>,
    pub log_level: Option<LogLevel>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            refresh_interval: RefreshInterval::OneSec,
            visible_metrics: MetricVisibility::default(),
            selection: MetricsSelection::default(),
            window_layer: WindowLayer::Desktop,
            locked: false,
            click_through: false,
            theme: ThemeMode::System,
            opacity: OpacityPreset::Alpha85,
            display_anchor: None,
            log_level: None,
        }
    }
}

/// Availability-tagged reading for any live metric or secondary field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetricValue<T> {
    Available(T),
    Unsupported,
    PermissionRestricted,
}

impl<T> MetricValue<T> {
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }

    pub const fn as_option(&self) -> Option<&T> {
        match self {
            Self::Available(value) => Some(value),
            Self::Unsupported | Self::PermissionRestricted => None,
        }
    }
}

/// CPU utilization and optional clock frequency reading.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuMetrics {
    pub usage_percent: f32,
    pub frequency_ghz: MetricValue<f32>,
}

/// Physical memory utilization and byte usage reading.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryMetrics {
    pub usage_percent: f32,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// Active GPU utilization, dedicated VRAM, and optional temperature reading.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuMetrics {
    pub active_gpu_id: Option<String>,
    pub active_gpu_name: Option<String>,
    pub usage_percent: MetricValue<f32>,
    pub vram_used_bytes: MetricValue<u64>,
    pub vram_total_bytes: MetricValue<u64>,
    pub temperature_celsius: MetricValue<f32>,
}

/// Aggregated physical disk throughput reading in bytes per second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskMetrics {
    pub read_bytes_per_sec: u64,
    pub write_bytes_per_sec: u64,
}

/// Aggregated or single-NIC network throughput reading in bytes per second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkMetrics {
    pub download_bytes_per_sec: u64,
    pub upload_bytes_per_sec: u64,
}

/// Descriptor for a discovered GPU exposed to context-menu selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuDescriptor {
    pub id: String,
    pub name: String,
    pub is_discrete: bool,
}

/// Descriptor for a discovered physical NIC exposed to context-menu selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NicDescriptor {
    pub id: String,
    pub name: String,
    pub is_active: bool,
}

/// Immutable point-in-time **Metric Snapshot** for the **Compact View**.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricSnapshot {
    pub cpu: MetricValue<CpuMetrics>,
    pub memory: MetricValue<MemoryMetrics>,
    pub gpu: MetricValue<GpuMetrics>,
    pub disk: MetricValue<DiskMetrics>,
    pub network: MetricValue<NetworkMetrics>,
    pub available_gpus: Vec<GpuDescriptor>,
    pub available_nics: Vec<NicDescriptor>,
}

/// Sanitized CPU specification for the **Detail View**.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuInventory {
    pub name: Option<String>,
    pub manufacturer: Option<String>,
    pub physical_cores: Option<u32>,
    pub logical_processors: Option<u32>,
    pub base_clock_mhz: Option<u32>,
    pub architecture: Option<String>,
}

/// Sanitized physical memory module entry (omits serial numbers).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryModuleInfo {
    pub slot: Option<String>,
    pub manufacturer: Option<String>,
    pub part_number: Option<String>,
    pub capacity_bytes: Option<u64>,
    pub speed_mhz: Option<u32>,
    pub memory_type: Option<String>,
}

/// Sanitized system memory inventory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryInventory {
    pub total_bytes: Option<u64>,
    pub modules: Vec<MemoryModuleInfo>,
}

/// Sanitized GPU adapter specification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuInventory {
    pub name: String,
    pub vendor: Option<String>,
    pub dedicated_vram_bytes: Option<u64>,
    pub driver_version: Option<String>,
    pub is_discrete: bool,
}

/// Sanitized motherboard and BIOS specification (omits board UUID and serial numbers).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MotherboardBiosInventory {
    pub board_manufacturer: Option<String>,
    pub board_product: Option<String>,
    pub board_version: Option<String>,
    pub bios_vendor: Option<String>,
    pub bios_version: Option<String>,
    pub bios_release_date: Option<String>,
}

/// Sanitized physical storage disk specification (omits disk serial numbers).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhysicalDiskInfo {
    pub model: String,
    pub interface_type: Option<String>,
    pub media_type: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Logical volume capacity snapshot for **Detail View** capacity bars.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogicalVolumeInfo {
    pub mount_point: String,
    pub label: Option<String>,
    pub file_system: Option<String>,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl LogicalVolumeInfo {
    pub const fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }
}

/// Combined physical disk and logical volume inventory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageInventory {
    pub disks: Vec<PhysicalDiskInfo>,
    pub volumes: Vec<LogicalVolumeInfo>,
}

/// Sanitized active physical network adapter entry (omits MAC addresses).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkAdapterInventory {
    pub name: String,
    pub description: Option<String>,
    pub link_speed_mbps: Option<u64>,
    pub is_connected: bool,
}

/// Operating system specification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsInventory {
    pub product_name: Option<String>,
    pub display_version: Option<String>,
    pub build_number: Option<String>,
    pub architecture: Option<String>,
}

/// Immutable sanitized 7-category **Hardware Inventory** for the **Detail View**.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HardwareInventory {
    pub cpu: CpuInventory,
    pub memory: MemoryInventory,
    pub gpus: Vec<GpuInventory>,
    pub motherboard_bios: MotherboardBiosInventory,
    pub storage: StorageInventory,
    pub networks: Vec<NetworkAdapterInventory>,
    pub os: OsInventory,
    pub partial_degradation_note: Option<String>,
}

/// Lifecycle state of the cached **Hardware Inventory** displayed in **Detail View**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InventoryState {
    Loading,
    Ready(HardwareInventory),
    Failed {
        cached: Option<HardwareInventory>,
        reason: String,
    },
}

/// Active configuration and log storage mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageMode {
    Standard,
    Portable,
    PortableReadOnly,
}

/// Effective launch-at-startup state synchronized with `HKCU\...\Run` and `StartupApproved\Run`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutostartStatus {
    Enabled,
    Disabled,
    DisabledBySystem,
}

/// Non-fatal startup warnings produced while loading `config.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigWarning {
    CorruptBackedUp { backup_path: String },
    SchemaTooNew { found_version: u32 },
    PortableReadOnly,
}

/// Result of loading or initializing application configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigLoadOutcome {
    pub config: AppConfig,
    pub storage_mode: StorageMode,
    pub warning: Option<ConfigWarning>,
}

/// User and system events emitted by `desktop_ui` to the `app` composition root.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    ConfigChanged(AppConfig),
    ToggleAutostart(bool),
    RequestInventoryRefresh,
    RequestVolumeRefresh,
    CopyInventorySummary,
    ResetPositionToPrimary,
    OpenLogsDir,
    PowerPauseChanged { paused: bool },
    DeviceTopologyChanged,
    ExitRequested,
}
