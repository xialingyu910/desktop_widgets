use contracts::{
    CpuInventory, GpuInventory, HardwareInventory, InventoryState, LogicalVolumeInfo,
    MemoryInventory, MotherboardBiosInventory, NetworkAdapterInventory, OsInventory,
    StorageInventory,
};

use crate::format::UNAVAILABLE_DASH;

/// Placeholder displayed when a **Detail Category** has no detected fields or devices.
pub const EMPTY_CATEGORY_PLACEHOLDER: &str = "未检测到";

/// Exact status badge label when showing a loaded **Displayed Inventory** (never includes timestamps).
pub const DETAIL_STATUS_CACHED: &str = "已缓存";

/// Exact status badge label during initial loading with no **Displayed Inventory**.
pub const DETAIL_STATUS_LOADING: &str = "加载中…";

/// Exact status badge label while refreshing with a retained **Displayed Inventory**.
pub const DETAIL_STATUS_REFRESHING: &str = "刷新中…";

/// Exact status badge label when refresh failed while retaining cached **Displayed Inventory**.
pub const DETAIL_STATUS_FAILED_CACHED: &str = "刷新失败 · 显示缓存";

/// Exact status badge label when loading failed with no **Displayed Inventory**.
pub const DETAIL_STATUS_FAILED: &str = "加载失败";

/// Label of the header copy action button.
pub const DETAIL_COPY_BUTTON_LABEL: &str = "复制配置摘要";

/// Label of the header refresh action button.
pub const DETAIL_REFRESH_BUTTON_LABEL: &str = "刷新";

/// Whole-page placeholder message shown during initial `Loading` without a **Displayed Inventory**.
pub const DETAIL_LOADING_PLACEHOLDER: &str = "正在加载硬件信息…";

/// Whole-page error heading shown for `Failed { cached: None, .. }`.
pub const DETAIL_ERROR_TITLE: &str = "硬件信息加载失败";

/// Bottom privacy-footer notice stating the redaction boundary.
pub const DETAIL_PRIVACY_FOOTER_TEXT: &str = "已隐藏序列号 / 主板 UUID / MAC 地址";

const FALLBACK_FAILURE_REASON: &str = "未能读取硬件信息";

const GIB_U64: u64 = 1024 * 1024 * 1024;
const TIB_U64: u64 = 1024 * GIB_U64;
const GIB_F64: f64 = GIB_U64 as f64;
const TIB_F64: f64 = TIB_U64 as f64;

/// The 7 fixed **Detail Category** items of the **Detail View** (see `crates/desktop_ui/docs/GLOSSARY.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DetailCategory {
    #[default]
    Cpu,
    Memory,
    Gpu,
    MotherboardBios,
    Storage,
    Network,
    Os,
}

impl DetailCategory {
    /// All 7 fixed **Detail Category** values in navigation-rail display order.
    pub const ALL: [Self; 7] = [
        Self::Cpu,
        Self::Memory,
        Self::Gpu,
        Self::MotherboardBios,
        Self::Storage,
        Self::Network,
        Self::Os,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "内存",
            Self::Gpu => "GPU",
            Self::MotherboardBios => "主板与 BIOS",
            Self::Storage => "存储与卷",
            Self::Network => "网络",
            Self::Os => "系统",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Cpu => 0,
            Self::Memory => 1,
            Self::Gpu => 2,
            Self::MotherboardBios => 3,
            Self::Storage => 4,
            Self::Network => 5,
            Self::Os => 6,
        }
    }

    /// Returns the previous category in navigation order, clamping at [`Self::Cpu`].
    pub const fn prev(self) -> Self {
        let idx = self.index();
        Self::ALL[idx.saturating_sub(1)]
    }

    /// Returns the next category in navigation order, clamping at [`Self::Os`].
    pub const fn next(self) -> Self {
        let idx = self.index();
        let next_idx = if idx + 1 < Self::ALL.len() {
            idx + 1
        } else {
            Self::ALL.len() - 1
        };
        Self::ALL[next_idx]
    }
}

/// A single key/value detail row with a localized label and formatted single-line value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailKvRow {
    pub key: String,
    pub value: String,
}

/// Semantic color tone for a logical volume capacity bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeBarTone {
    /// Usage strictly below 75% (or zero-capacity volume).
    Accent,
    /// Usage at or above 75% and below 90%.
    Warning,
    /// Usage at or above 90%.
    Danger,
}

/// Formatted logical volume entry and capacity-bar state.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeBarModel {
    pub title: String,
    pub usage_label: String,
    pub fill_ratio: f32,
    pub tone: VolumeBarTone,
}

/// One renderable item inside a [`DetailSection`].
#[derive(Clone, Debug, PartialEq)]
pub enum DetailEntry {
    KeyValue(DetailKvRow),
    VolumeBar(VolumeBarModel),
}

/// A logical group of entries within a **Detail Category** (e.g. physical disks, logical volumes,
/// or an individual adapter in multi-GPU / multi-NIC systems).
#[derive(Clone, Debug, PartialEq)]
pub struct DetailSection {
    pub title: Option<String>,
    pub entries: Vec<DetailEntry>,
}

/// Renderable content for one **Detail Category**.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailCategoryContent {
    pub category: DetailCategory,
    pub sections: Vec<DetailSection>,
    pub empty_placeholder: Option<&'static str>,
}

impl DetailCategoryContent {
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    fn from_sections(category: DetailCategory, sections: Vec<DetailSection>) -> Self {
        let empty_placeholder = if sections.is_empty() {
            Some(EMPTY_CATEGORY_PLACEHOLDER)
        } else {
            None
        };
        Self {
            category,
            sections,
            empty_placeholder,
        }
    }
}

/// Semantic visual tone for the **Detail View** header status badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailStatusTone {
    /// Cached / ready state.
    Neutral,
    /// Initial loading or background refresh in progress.
    Accent,
    /// Refresh failed while retaining cached **Displayed Inventory**.
    Warning,
    /// Load failed with no **Displayed Inventory**.
    Danger,
}

/// Header status pill displaying strictly one of the 5 state labels (never timestamps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetailStatusBadge {
    pub label: &'static str,
    pub tone: DetailStatusTone,
}

/// Semantic visual tone for non-blocking banners below the **Detail View** header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailBannerTone {
    /// Amber non-blocking degradation banner (`partial_degradation_note`).
    Warning,
    /// Error banner displaying `Failed { cached: Some(_), reason }`.
    Danger,
}

/// One non-blocking banner displayed below the **Detail View** header across all categories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailBanner {
    pub tone: DetailBannerTone,
    pub text: String,
}

/// Controls what the right content pane displays for the current inventory state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailBodyState {
    /// Normal category content backed by a **Displayed Inventory** (or empty categories).
    Categories,
    /// Whole-page loading placeholder (`Loading` with no **Displayed Inventory**).
    Loading { message: &'static str },
    /// Whole-page error placeholder (`Failed { cached: None, reason }`).
    Error { title: &'static str, reason: String },
}

/// Pure view model mapping an [`InventoryState`] + previous **Displayed Inventory** into the
/// **Detail View** header status badge, banners, action button availability, right-pane body state,
/// all 7 **Detail Category** models, and bottom privacy footer.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailViewModel {
    categories: [DetailCategoryContent; 7],
    pub status_badge: DetailStatusBadge,
    pub error_banner: Option<String>,
    pub degradation_banner: Option<String>,
    pub body_state: DetailBodyState,
    pub can_copy: bool,
    pub can_refresh: bool,
    pub privacy_footer: &'static str,
}

/// Updates the retained **Displayed Inventory** when a new [`InventoryState`] arrives.
///
/// - `Ready(inv)` -> `Some(inv)`
/// - `Loading` -> retains `previous`
/// - `Failed { cached: Some(inv), .. }` -> `Some(inv)`
/// - `Failed { cached: None, .. }` -> `None`
pub fn next_displayed_inventory(
    previous: Option<HardwareInventory>,
    state: &InventoryState,
) -> Option<HardwareInventory> {
    match state {
        InventoryState::Ready(inv) => Some(inv.clone()),
        InventoryState::Loading => previous,
        InventoryState::Failed {
            cached: Some(inv), ..
        } => Some(inv.clone()),
        InventoryState::Failed { cached: None, .. } => None,
    }
}

fn build_categories(inventory: Option<&HardwareInventory>) -> [DetailCategoryContent; 7] {
    match inventory {
        Some(inv) => [
            build_cpu(&inv.cpu),
            build_memory(&inv.memory),
            build_gpus(&inv.gpus),
            build_motherboard_bios(&inv.motherboard_bios),
            build_storage(&inv.storage),
            build_networks(&inv.networks),
            build_os(&inv.os),
        ],
        None => DetailCategory::ALL.map(|cat| DetailCategoryContent::from_sections(cat, vec![])),
    }
}

fn normalized_reason(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        FALLBACK_FAILURE_REASON.to_owned()
    } else {
        trimmed.to_owned()
    }
}

impl DetailViewModel {
    /// Builds a view model from the optional **Displayed Inventory** directly (used for category
    /// formatting/layout tests; `Some` maps to ready/cached state, `None` yields empty categories
    /// displaying `"未检测到"`).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn from_inventory(inventory: Option<&HardwareInventory>) -> Self {
        let categories = build_categories(inventory);
        let degradation_banner = inventory
            .and_then(|inv| opt_non_empty(inv.partial_degradation_note.as_deref()))
            .map(str::to_owned);
        let has_inventory = inventory.is_some();
        Self {
            categories,
            status_badge: if has_inventory {
                DetailStatusBadge {
                    label: DETAIL_STATUS_CACHED,
                    tone: DetailStatusTone::Neutral,
                }
            } else {
                DetailStatusBadge {
                    label: DETAIL_STATUS_LOADING,
                    tone: DetailStatusTone::Accent,
                }
            },
            error_banner: None,
            degradation_banner,
            body_state: DetailBodyState::Categories,
            can_copy: has_inventory,
            can_refresh: has_inventory,
            privacy_footer: DETAIL_PRIVACY_FOOTER_TEXT,
        }
    }

    /// Builds a view model from an [`InventoryState`] snapshot and the previously retained
    /// **Displayed Inventory** (if any).
    pub fn from_state(
        state: &InventoryState,
        previous_displayed: Option<&HardwareInventory>,
    ) -> Self {
        match state {
            InventoryState::Ready(inv) => Self {
                categories: build_categories(Some(inv)),
                status_badge: DetailStatusBadge {
                    label: DETAIL_STATUS_CACHED,
                    tone: DetailStatusTone::Neutral,
                },
                error_banner: None,
                degradation_banner: opt_non_empty(inv.partial_degradation_note.as_deref())
                    .map(str::to_owned),
                body_state: DetailBodyState::Categories,
                can_copy: true,
                can_refresh: true,
                privacy_footer: DETAIL_PRIVACY_FOOTER_TEXT,
            },
            InventoryState::Loading => match previous_displayed {
                Some(prev) => Self {
                    categories: build_categories(Some(prev)),
                    status_badge: DetailStatusBadge {
                        label: DETAIL_STATUS_REFRESHING,
                        tone: DetailStatusTone::Accent,
                    },
                    error_banner: None,
                    degradation_banner: opt_non_empty(prev.partial_degradation_note.as_deref())
                        .map(str::to_owned),
                    body_state: DetailBodyState::Categories,
                    can_copy: true,
                    can_refresh: false,
                    privacy_footer: DETAIL_PRIVACY_FOOTER_TEXT,
                },
                None => Self {
                    categories: build_categories(None),
                    status_badge: DetailStatusBadge {
                        label: DETAIL_STATUS_LOADING,
                        tone: DetailStatusTone::Accent,
                    },
                    error_banner: None,
                    degradation_banner: None,
                    body_state: DetailBodyState::Loading {
                        message: DETAIL_LOADING_PLACEHOLDER,
                    },
                    can_copy: false,
                    can_refresh: false,
                    privacy_footer: DETAIL_PRIVACY_FOOTER_TEXT,
                },
            },
            InventoryState::Failed {
                cached: Some(inv),
                reason,
            } => Self {
                categories: build_categories(Some(inv)),
                status_badge: DetailStatusBadge {
                    label: DETAIL_STATUS_FAILED_CACHED,
                    tone: DetailStatusTone::Warning,
                },
                error_banner: Some(normalized_reason(reason)),
                degradation_banner: opt_non_empty(inv.partial_degradation_note.as_deref())
                    .map(str::to_owned),
                body_state: DetailBodyState::Categories,
                can_copy: true,
                can_refresh: true,
                privacy_footer: DETAIL_PRIVACY_FOOTER_TEXT,
            },
            InventoryState::Failed {
                cached: None,
                reason,
            } => Self {
                categories: build_categories(None),
                status_badge: DetailStatusBadge {
                    label: DETAIL_STATUS_FAILED,
                    tone: DetailStatusTone::Danger,
                },
                error_banner: None,
                degradation_banner: None,
                body_state: DetailBodyState::Error {
                    title: DETAIL_ERROR_TITLE,
                    reason: normalized_reason(reason),
                },
                can_copy: false,
                can_refresh: true,
                privacy_footer: DETAIL_PRIVACY_FOOTER_TEXT,
            },
        }
    }

    /// Builds a view model from an [`InventoryState`] snapshot with no prior **Displayed Inventory**.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn from_inventory_state(state: &InventoryState) -> Self {
        Self::from_state(state, None)
    }

    /// Returns the content model for a specific **Detail Category**.
    pub fn category(&self, category: DetailCategory) -> &DetailCategoryContent {
        &self.categories[category.index()]
    }

    /// Returns all active non-blocking banners below the header in display order
    /// (error banner first, amber `partial_degradation_note` banner second).
    pub fn banners(&self) -> Vec<DetailBanner> {
        let mut out = Vec::new();
        if let Some(reason) = &self.error_banner {
            out.push(DetailBanner {
                tone: DetailBannerTone::Danger,
                text: reason.clone(),
            });
        }
        if let Some(note) = &self.degradation_banner {
            out.push(DetailBanner {
                tone: DetailBannerTone::Warning,
                text: note.clone(),
            });
        }
        out
    }
}

fn opt_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn push_opt_kv(entries: &mut Vec<DetailEntry>, key: &str, value: Option<&str>) {
    if let Some(val) = opt_non_empty(value) {
        entries.push(DetailEntry::KeyValue(DetailKvRow {
            key: key.to_owned(),
            value: val.to_owned(),
        }));
    }
}

fn push_kv(entries: &mut Vec<DetailEntry>, key: impl Into<String>, value: impl Into<String>) {
    entries.push(DetailEntry::KeyValue(DetailKvRow {
        key: key.into(),
        value: value.into(),
    }));
}

fn format_tenths_trim_zero(tenths: u64, unit: &str) -> String {
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 {
        format!("{whole} {unit}")
    } else {
        format!("{whole}.{frac} {unit}")
    }
}

fn format_tenths_fixed_1(tenths: u64) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// Formats a byte capacity using binary GiB (`1024^3`), promoting to `TB` at `>= 1024 GiB`
/// and omitting `.0` on whole numbers.
pub fn format_detail_capacity_bytes(bytes: u64) -> String {
    let gb_tenths = ((bytes as f64 / GIB_F64) * 10.0).round() as u64;
    if bytes >= TIB_U64 || gb_tenths >= 10_240 {
        let tb_tenths = ((bytes as f64 / TIB_F64) * 10.0).round() as u64;
        format_tenths_trim_zero(tb_tenths, "TB")
    } else {
        format_tenths_trim_zero(gb_tenths, "GB")
    }
}

/// Formats a network adapter link speed (`1 Gbps` / `2.5 Gbps` / `100 Mbps`).
pub fn format_link_speed_mbps(mbps: u64) -> String {
    if mbps >= 1000 {
        if mbps.is_multiple_of(1000) {
            format!("{} Gbps", mbps / 1000)
        } else {
            let tenths = (mbps as f64 / 100.0).round() as u64;
            format_tenths_trim_zero(tenths, "Gbps")
        }
    } else {
        format!("{mbps} Mbps")
    }
}

/// Builds the formatted [`VolumeBarModel`] for one logical volume.
///
/// - `total_bytes == 0` produces `fill_ratio = 0.0`, [`VolumeBarTone::Accent`], and `"—"`.
/// - `fill_ratio` is `used / total` clamped to `0.0..=1.0`.
/// - Tone thresholds: `< 75%` [`VolumeBarTone::Accent`], `>= 75%` [`VolumeBarTone::Warning`],
///   `>= 90%` [`VolumeBarTone::Danger`].
/// - Label uses binary GiB (`1024^3`), switches to `TB` at `total_bytes >= 1024 GiB`, omits `.0`
///   on whole totals, and follows `已用 x.x / y GB · 剩余 z.z GB`.
pub fn format_volume_bar(vol: &LogicalVolumeInfo) -> VolumeBarModel {
    let title = format_volume_title(vol);

    if vol.total_bytes == 0 {
        return VolumeBarModel {
            title,
            usage_label: UNAVAILABLE_DASH.to_owned(),
            fill_ratio: 0.0,
            tone: VolumeBarTone::Accent,
        };
    }

    let total = vol.total_bytes;
    let used = vol.used_bytes();
    let free = vol.free_bytes.min(total);
    let fill_ratio = (used as f64 / total as f64).clamp(0.0, 1.0) as f32;

    let used_100 = u128::from(used) * 100;
    let total_128 = u128::from(total);
    let tone = if used_100 >= total_128 * 90 {
        VolumeBarTone::Danger
    } else if used_100 >= total_128 * 75 {
        VolumeBarTone::Warning
    } else {
        VolumeBarTone::Accent
    };

    let total_gb_tenths = ((total as f64 / GIB_F64) * 10.0).round() as u64;
    let (divisor, unit) = if total >= TIB_U64 || total_gb_tenths >= 10_240 {
        (TIB_F64, "TB")
    } else {
        (GIB_F64, "GB")
    };

    let used_tenths = ((used as f64 / divisor) * 10.0).round() as u64;
    let total_tenths = ((total as f64 / divisor) * 10.0).round() as u64;
    let free_tenths = ((free as f64 / divisor) * 10.0).round() as u64;

    let total_text = format_tenths_trim_zero(total_tenths, unit);
    let usage_label = format!(
        "已用 {} / {} · 剩余 {} {}",
        format_tenths_fixed_1(used_tenths),
        total_text,
        format_tenths_fixed_1(free_tenths),
        unit,
    );

    VolumeBarModel {
        title,
        usage_label,
        fill_ratio,
        tone,
    }
}

fn format_volume_title(vol: &LogicalVolumeInfo) -> String {
    let trimmed = vol.mount_point.trim();
    let mount = if trimmed.len() > 1 {
        trimmed.trim_end_matches('\\')
    } else {
        trimmed
    };

    let label = opt_non_empty(vol.label.as_deref());
    let fs = opt_non_empty(vol.file_system.as_deref());

    let head = match (mount.is_empty(), label) {
        (false, Some(lbl)) => format!("{mount} {lbl}"),
        (false, None) => mount.to_owned(),
        (true, Some(lbl)) => lbl.to_owned(),
        (true, None) => String::new(),
    };

    match (head.is_empty(), fs) {
        (false, Some(fs)) => format!("{head} · {fs}"),
        (false, None) => head,
        (true, Some(fs)) => fs.to_owned(),
        (true, None) => UNAVAILABLE_DASH.to_owned(),
    }
}

fn build_cpu(cpu: &CpuInventory) -> DetailCategoryContent {
    let mut entries = Vec::new();
    push_opt_kv(&mut entries, "型号", cpu.name.as_deref());
    push_opt_kv(&mut entries, "制造商", cpu.manufacturer.as_deref());

    match (cpu.physical_cores, cpu.logical_processors) {
        (Some(p), Some(l)) => push_kv(&mut entries, "核心/线程", format!("{p} 核 / {l} 线程")),
        (Some(p), None) => push_kv(&mut entries, "核心/线程", format!("{p} 核")),
        (None, Some(l)) => push_kv(&mut entries, "核心/线程", format!("{l} 线程")),
        (None, None) => {}
    }

    if let Some(mhz) = cpu.base_clock_mhz {
        push_kv(
            &mut entries,
            "基础频率",
            format!("{:.2} GHz", mhz as f64 / 1000.0),
        );
    }

    push_opt_kv(&mut entries, "架构", cpu.architecture.as_deref());

    let sections = if entries.is_empty() {
        Vec::new()
    } else {
        vec![DetailSection {
            title: None,
            entries,
        }]
    };
    DetailCategoryContent::from_sections(DetailCategory::Cpu, sections)
}

fn build_memory(memory: &MemoryInventory) -> DetailCategoryContent {
    let mut sections = Vec::new();

    if let Some(total) = memory.total_bytes {
        sections.push(DetailSection {
            title: None,
            entries: vec![DetailEntry::KeyValue(DetailKvRow {
                key: "总容量".to_owned(),
                value: format_detail_capacity_bytes(total),
            })],
        });
    }

    let mut module_entries = Vec::new();
    for module in &memory.modules {
        let mut parts: Vec<String> = Vec::with_capacity(6);
        if let Some(slot) = opt_non_empty(module.slot.as_deref()) {
            parts.push(slot.to_owned());
        }
        if let Some(cap) = module.capacity_bytes {
            parts.push(format_detail_capacity_bytes(cap));
        }
        if let Some(mem_type) = opt_non_empty(module.memory_type.as_deref()) {
            parts.push(mem_type.to_owned());
        }
        if let Some(speed) = module.speed_mhz {
            parts.push(format!("{speed} MT/s"));
        }
        if let Some(mfg) = opt_non_empty(module.manufacturer.as_deref()) {
            parts.push(mfg.to_owned());
        }
        if let Some(part) = opt_non_empty(module.part_number.as_deref()) {
            parts.push(part.to_owned());
        }
        if !parts.is_empty() {
            let idx = module_entries.len() + 1;
            push_kv(
                &mut module_entries,
                format!("模组 {idx}"),
                parts.join(" · "),
            );
        }
    }

    if !module_entries.is_empty() {
        sections.push(DetailSection {
            title: Some("内存模组".to_owned()),
            entries: module_entries,
        });
    }

    DetailCategoryContent::from_sections(DetailCategory::Memory, sections)
}

fn build_gpus(gpus: &[GpuInventory]) -> DetailCategoryContent {
    let multi = gpus.len() > 1;
    let mut sections = Vec::with_capacity(gpus.len());

    for (idx, gpu) in gpus.iter().enumerate() {
        let mut entries = Vec::with_capacity(5);
        push_opt_kv(&mut entries, "名称", Some(gpu.name.as_str()));
        push_opt_kv(&mut entries, "厂商", gpu.vendor.as_deref());
        push_kv(
            &mut entries,
            "类型",
            if gpu.is_discrete { "独立" } else { "集成" },
        );
        if let Some(vram) = gpu.dedicated_vram_bytes {
            push_kv(&mut entries, "专用显存", format_detail_capacity_bytes(vram));
        }
        push_opt_kv(&mut entries, "驱动版本", gpu.driver_version.as_deref());

        sections.push(DetailSection {
            title: multi.then(|| format!("GPU {}", idx + 1)),
            entries,
        });
    }

    DetailCategoryContent::from_sections(DetailCategory::Gpu, sections)
}

fn build_motherboard_bios(mb: &MotherboardBiosInventory) -> DetailCategoryContent {
    let mut entries = Vec::with_capacity(6);
    push_opt_kv(&mut entries, "主板厂商", mb.board_manufacturer.as_deref());
    push_opt_kv(&mut entries, "主板型号", mb.board_product.as_deref());
    push_opt_kv(&mut entries, "主板版本", mb.board_version.as_deref());
    push_opt_kv(&mut entries, "BIOS 厂商", mb.bios_vendor.as_deref());
    push_opt_kv(&mut entries, "BIOS 版本", mb.bios_version.as_deref());
    push_opt_kv(&mut entries, "BIOS 日期", mb.bios_release_date.as_deref());

    let sections = if entries.is_empty() {
        Vec::new()
    } else {
        vec![DetailSection {
            title: None,
            entries,
        }]
    };
    DetailCategoryContent::from_sections(DetailCategory::MotherboardBios, sections)
}

fn build_storage(storage: &StorageInventory) -> DetailCategoryContent {
    let mut sections = Vec::new();

    let mut disk_entries = Vec::new();
    for disk in &storage.disks {
        let mut parts: Vec<String> = Vec::with_capacity(4);
        if let Some(model) = opt_non_empty(Some(disk.model.as_str())) {
            parts.push(model.to_owned());
        }
        if let Some(iface) = opt_non_empty(disk.interface_type.as_deref()) {
            parts.push(iface.to_owned());
        }
        if let Some(media) = opt_non_empty(disk.media_type.as_deref()) {
            parts.push(media.to_owned());
        }
        if let Some(size) = disk.size_bytes {
            parts.push(format_detail_capacity_bytes(size));
        }
        if !parts.is_empty() {
            let idx = disk_entries.len() + 1;
            push_kv(&mut disk_entries, format!("磁盘 {idx}"), parts.join(" · "));
        }
    }

    if !disk_entries.is_empty() {
        sections.push(DetailSection {
            title: Some("物理磁盘".to_owned()),
            entries: disk_entries,
        });
    }

    if !storage.volumes.is_empty() {
        let volume_entries = storage
            .volumes
            .iter()
            .map(|vol| DetailEntry::VolumeBar(format_volume_bar(vol)))
            .collect();
        sections.push(DetailSection {
            title: Some("逻辑卷".to_owned()),
            entries: volume_entries,
        });
    }

    DetailCategoryContent::from_sections(DetailCategory::Storage, sections)
}

fn build_networks(networks: &[NetworkAdapterInventory]) -> DetailCategoryContent {
    let multi = networks.len() > 1;
    let mut sections = Vec::with_capacity(networks.len());

    for (idx, nic) in networks.iter().enumerate() {
        let mut entries = Vec::with_capacity(4);
        push_opt_kv(&mut entries, "名称", Some(nic.name.as_str()));
        push_opt_kv(&mut entries, "描述", nic.description.as_deref());
        if let Some(speed) = nic.link_speed_mbps {
            push_kv(&mut entries, "链路速度", format_link_speed_mbps(speed));
        }
        push_kv(
            &mut entries,
            "状态",
            if nic.is_connected {
                "已连接"
            } else {
                "未连接"
            },
        );

        sections.push(DetailSection {
            title: multi.then(|| format!("适配器 {}", idx + 1)),
            entries,
        });
    }

    DetailCategoryContent::from_sections(DetailCategory::Network, sections)
}

fn build_os(os: &OsInventory) -> DetailCategoryContent {
    let mut entries = Vec::with_capacity(4);
    push_opt_kv(&mut entries, "产品名称", os.product_name.as_deref());
    push_opt_kv(&mut entries, "版本", os.display_version.as_deref());
    push_opt_kv(&mut entries, "内部版本", os.build_number.as_deref());
    push_opt_kv(&mut entries, "架构", os.architecture.as_deref());

    let sections = if entries.is_empty() {
        Vec::new()
    } else {
        vec![DetailSection {
            title: None,
            entries,
        }]
    };
    DetailCategoryContent::from_sections(DetailCategory::Os, sections)
}
