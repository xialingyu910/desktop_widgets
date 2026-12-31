use contracts::{
    AppConfig, CpuMetrics, DiskMetrics, GpuMetrics, MemoryMetrics, MetricSnapshot, MetricValue,
    NetworkMetrics, WindowLayer,
};

use crate::format::{
    UNAVAILABLE_DASH, format_frequency_ghz, format_memory_gb, format_percent,
    format_temperature_celsius, format_throughput_bytes_per_sec, format_vram_gb,
    sanitize_percent_fraction, unavailable_reason,
};
use crate::window::{COMPACT_CARD_DEFAULT_HEIGHT_DIP, COMPACT_CARD_WIDTH_DIP};

pub const CARD_PAD_TOP_DIP: f32 = 11.0;
pub const CARD_PAD_X_DIP: f32 = 12.0;
pub const CARD_PAD_BOTTOM_DIP: f32 = 10.0;
pub const CONTENT_WIDTH_DIP: f32 = COMPACT_CARD_WIDTH_DIP - CARD_PAD_X_DIP * 2.0;

pub const SECTION_GAP_DIP: f32 = 10.0;
pub const RING_COL_GAP_DIP: f32 = 8.0;
pub const RING_TILE_CORNER_RADIUS_DIP: f32 = 10.0;
pub const RING_TILE_PAD_TOP_DIP: f32 = 8.0;
pub const RING_TILE_PAD_BOTTOM_DIP: f32 = 7.0;
pub const RING_BOX_DIP: f32 = 58.0;
pub const RING_RADIUS_DIP: f32 = 24.0;
pub const RING_STROKE_WIDTH_DIP: f32 = 4.5;
pub const RING_SUB_TOP_GAP_DIP: f32 = 4.0;
pub const RING_SUB_LINE_HEIGHT_DIP: f32 = 13.0;
pub const RING_SUB_LINE_GAP_DIP: f32 = 2.0;

pub const IO_PILL_GAP_DIP: f32 = 8.0;
pub const IO_PILL_CORNER_RADIUS_DIP: f32 = 8.0;
const IO_FULL_WIDTH_SINGLE_LINE_HEIGHT_DIP: f32 = 32.0;
const IO_FULL_WIDTH_REASON_HEIGHT_DIP: f32 = 42.0;
const IO_SIDE_BY_SIDE_TWO_LINE_HEIGHT_DIP: f32 = 62.0;
const IO_SIDE_BY_SIDE_SINGLE_LINE_HEIGHT_DIP: f32 = 46.0;

const FOOTER_TOP_PAD_DIP: f32 = 6.0;
const FOOTER_ROW_HEIGHT_DIP: f32 = 22.0;
const BADGE_HEIGHT_DIP: f32 = 18.0;
const BADGE_GAP_DIP: f32 = 5.0;
const DETAIL_BUTTON_WIDTH_DIP: f32 = 58.0;

/// Axis-aligned rectangle in logical DIPs relative to the **Compact View** client origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DipRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl DipRect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(&self) -> f32 {
        self.x + self.width
    }

    pub const fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && x >= self.x
            && x <= self.right()
            && y >= self.y
            && y <= self.bottom()
    }
}

/// Top ring gauge metric category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingKind {
    Cpu,
    Memory,
    Gpu,
}

/// Computed DIP geometry and formatted strings for a single ring gauge tile.
#[derive(Clone, Debug, PartialEq)]
pub struct RingTileLayout {
    pub kind: RingKind,
    pub label: &'static str,
    pub tile_rect: DipRect,
    pub ring_center_x: f32,
    pub ring_center_y: f32,
    pub ring_radius: f32,
    pub ring_stroke_width: f32,
    pub progress: Option<f32>,
    pub primary_text: String,
    pub sub_lines: Vec<String>,
    pub is_degraded: bool,
}

/// Throughput pill metric category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoPillKind {
    Disk,
    Network,
}

/// Formatted content displayed inside a Disk or Network throughput pill.
#[derive(Clone, Debug, PartialEq)]
pub enum IoPillContent {
    Rates {
        first_prefix: &'static str,
        first_value: String,
        second_prefix: &'static str,
        second_value: String,
    },
    Unavailable {
        primary: &'static str,
        reason: Option<&'static str>,
    },
}

impl IoPillContent {
    fn has_two_detail_lines(&self) -> bool {
        matches!(
            self,
            Self::Rates { .. }
                | Self::Unavailable {
                    reason: Some(_),
                    ..
                }
        )
    }
}

/// Computed DIP geometry and formatted content for a Disk or Network pill.
#[derive(Clone, Debug, PartialEq)]
pub struct IoPillLayout {
    pub kind: IoPillKind,
    pub label: &'static str,
    pub rect: DipRect,
    pub is_full_width: bool,
    pub content: IoPillContent,
}

/// Footer status chip (`贴桌面`/`置顶`, `锁定`, `穿透`).
#[derive(Clone, Debug, PartialEq)]
pub struct StatusBadgeLayout {
    pub label: &'static str,
    pub is_warning: bool,
    pub rect: DipRect,
}

/// Footer action button (`详细 ↗`).
#[derive(Clone, Debug, PartialEq)]
pub struct DetailButtonLayout {
    pub label: &'static str,
    pub rect: DipRect,
}

/// Footer section geometry and interactive elements.
#[derive(Clone, Debug, PartialEq)]
pub struct FooterLayout {
    pub divider_y: Option<f32>,
    pub rect: DipRect,
    pub badges: Vec<StatusBadgeLayout>,
    pub detail_button: DetailButtonLayout,
}

/// Hit-test region inside the **Compact View** card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactHitZone {
    DetailButton,
    CardBody,
    Outside,
}

/// Complete DIP display list and hit-test geometry for one **Compact View** frame.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactLayout {
    pub card_width_dip: f32,
    pub card_height_dip: f32,
    pub rings: Vec<RingTileLayout>,
    pub io_pills: Vec<IoPillLayout>,
    pub footer: FooterLayout,
}

impl CompactLayout {
    /// Returns an empty card layout containing only default card dimensions and no rings,
    /// throughput pills, or footer controls (used by compositor/backdrop probes).
    #[allow(dead_code)]
    pub fn empty_card() -> Self {
        let zero = DipRect::new(0.0, 0.0, 0.0, 0.0);
        Self {
            card_width_dip: COMPACT_CARD_WIDTH_DIP,
            card_height_dip: COMPACT_CARD_DEFAULT_HEIGHT_DIP,
            rings: Vec::new(),
            io_pills: Vec::new(),
            footer: FooterLayout {
                divider_y: None,
                rect: zero,
                badges: Vec::new(),
                detail_button: DetailButtonLayout {
                    label: "",
                    rect: zero,
                },
            },
        }
    }

    /// Classifies a client-area coordinate in DIPs into an interactive hit zone.
    pub fn hit_test(&self, x_dip: f32, y_dip: f32) -> CompactHitZone {
        if self.footer.detail_button.rect.contains(x_dip, y_dip) {
            return CompactHitZone::DetailButton;
        }
        let card_rect = DipRect::new(0.0, 0.0, self.card_width_dip, self.card_height_dip);
        if card_rect.contains(x_dip, y_dip) {
            return CompactHitZone::CardBody;
        }
        CompactHitZone::Outside
    }

    /// Collects every visible text string in this layout for invariant verification.
    #[cfg(feature = "test-support")]
    pub fn all_rendered_texts(&self) -> Vec<&str> {
        let mut texts = Vec::new();
        for ring in &self.rings {
            texts.push(ring.label);
            texts.push(ring.primary_text.as_str());
            for line in &ring.sub_lines {
                texts.push(line.as_str());
            }
        }
        for pill in &self.io_pills {
            texts.push(pill.label);
            match &pill.content {
                IoPillContent::Rates {
                    first_prefix,
                    first_value,
                    second_prefix,
                    second_value,
                } => {
                    texts.push(first_prefix);
                    texts.push(first_value.as_str());
                    texts.push(second_prefix);
                    texts.push(second_value.as_str());
                }
                IoPillContent::Unavailable { primary, reason } => {
                    texts.push(primary);
                    if let Some(reason_text) = reason {
                        texts.push(reason_text);
                    }
                }
            }
        }
        for badge in &self.footer.badges {
            texts.push(badge.label);
        }
        if !self.footer.detail_button.label.is_empty() {
            texts.push(self.footer.detail_button.label);
        }
        texts
    }
}

struct RingSpec {
    kind: RingKind,
    label: &'static str,
    progress: Option<f32>,
    primary_text: String,
    sub_lines: Vec<String>,
    is_degraded: bool,
}

struct IoPillSpec {
    kind: IoPillKind,
    label: &'static str,
    content: IoPillContent,
}

/// Computes the deterministic DIP layout of the **Compact View** for the given configuration,
/// latest **Metric Snapshot** (or `None` for initial skeleton), and effective click-through state.
pub fn compute_compact_layout(
    config: &AppConfig,
    snapshot: Option<&MetricSnapshot>,
    effective_click_through: bool,
) -> CompactLayout {
    let mut cursor_y = CARD_PAD_TOP_DIP;

    let ring_specs = build_ring_specs(config, snapshot);
    let rings = layout_rings(ring_specs, cursor_y);
    if let Some(first) = rings.first() {
        cursor_y = first.tile_rect.bottom();
    }

    let io_specs = build_io_specs(config, snapshot);
    let io_pills = if io_specs.is_empty() {
        Vec::new()
    } else {
        if !rings.is_empty() {
            cursor_y += SECTION_GAP_DIP;
        }
        let pills = layout_io_pills(io_specs, cursor_y);
        if let Some(first) = pills.first() {
            cursor_y = first.rect.bottom();
        }
        pills
    };

    let has_content_above_footer = !rings.is_empty() || !io_pills.is_empty();
    let divider_y = if has_content_above_footer {
        cursor_y += SECTION_GAP_DIP;
        let div_y = cursor_y;
        cursor_y += 1.0 + FOOTER_TOP_PAD_DIP;
        Some(div_y)
    } else {
        None
    };

    let footer = layout_footer(config, effective_click_through, cursor_y, divider_y);
    let card_height_dip = footer.rect.bottom() + CARD_PAD_BOTTOM_DIP;

    CompactLayout {
        card_width_dip: COMPACT_CARD_WIDTH_DIP,
        card_height_dip,
        rings,
        io_pills,
        footer,
    }
}

fn build_ring_specs(config: &AppConfig, snapshot: Option<&MetricSnapshot>) -> Vec<RingSpec> {
    let mut specs = Vec::with_capacity(3);
    if config.visible_metrics.cpu {
        specs.push(build_cpu_ring(snapshot.map(|s| &s.cpu)));
    }
    if config.visible_metrics.memory {
        specs.push(build_memory_ring(snapshot.map(|s| &s.memory)));
    }
    if config.visible_metrics.gpu {
        specs.push(build_gpu_ring(snapshot.map(|s| &s.gpu)));
    }
    specs
}

fn build_cpu_ring(cpu: Option<&MetricValue<CpuMetrics>>) -> RingSpec {
    match cpu {
        None => skeleton_ring(RingKind::Cpu, "CPU"),
        Some(MetricValue::Available(metrics)) => {
            let mut sub_lines = Vec::new();
            if let Some(freq) = format_frequency_ghz(&metrics.frequency_ghz) {
                sub_lines.push(freq);
            }
            RingSpec {
                kind: RingKind::Cpu,
                label: "CPU",
                progress: Some(sanitize_percent_fraction(metrics.usage_percent)),
                primary_text: format_percent(metrics.usage_percent),
                sub_lines,
                is_degraded: false,
            }
        }
        Some(other) => degraded_ring(RingKind::Cpu, "CPU", unavailable_reason(other)),
    }
}

fn build_memory_ring(memory: Option<&MetricValue<MemoryMetrics>>) -> RingSpec {
    match memory {
        None => skeleton_ring(RingKind::Memory, "内存"),
        Some(MetricValue::Available(metrics)) => {
            let mut sub_lines = Vec::new();
            if metrics.total_bytes > 0 {
                sub_lines.push(format_memory_gb(metrics.used_bytes, metrics.total_bytes));
            }
            RingSpec {
                kind: RingKind::Memory,
                label: "内存",
                progress: Some(sanitize_percent_fraction(metrics.usage_percent)),
                primary_text: format_percent(metrics.usage_percent),
                sub_lines,
                is_degraded: false,
            }
        }
        Some(other) => degraded_ring(RingKind::Memory, "内存", unavailable_reason(other)),
    }
}

fn build_gpu_ring(gpu: Option<&MetricValue<GpuMetrics>>) -> RingSpec {
    match gpu {
        None => skeleton_ring(RingKind::Gpu, "GPU"),
        Some(MetricValue::Available(metrics)) => match &metrics.usage_percent {
            MetricValue::Available(pct) => {
                let mut sub_lines = Vec::new();
                if let Some(vram) =
                    format_vram_gb(&metrics.vram_used_bytes, &metrics.vram_total_bytes)
                {
                    sub_lines.push(vram);
                }
                if let Some(temp) = format_temperature_celsius(&metrics.temperature_celsius) {
                    sub_lines.push(temp);
                }
                RingSpec {
                    kind: RingKind::Gpu,
                    label: "GPU",
                    progress: Some(sanitize_percent_fraction(*pct)),
                    primary_text: format_percent(*pct),
                    sub_lines,
                    is_degraded: false,
                }
            }
            other => degraded_ring(RingKind::Gpu, "GPU", unavailable_reason(other)),
        },
        Some(other) => degraded_ring(RingKind::Gpu, "GPU", unavailable_reason(other)),
    }
}

fn skeleton_ring(kind: RingKind, label: &'static str) -> RingSpec {
    RingSpec {
        kind,
        label,
        progress: None,
        primary_text: UNAVAILABLE_DASH.to_owned(),
        sub_lines: Vec::new(),
        is_degraded: false,
    }
}

fn degraded_ring(kind: RingKind, label: &'static str, reason: Option<&'static str>) -> RingSpec {
    let mut sub_lines = Vec::new();
    if let Some(text) = reason {
        sub_lines.push(text.to_owned());
    }
    RingSpec {
        kind,
        label,
        progress: None,
        primary_text: UNAVAILABLE_DASH.to_owned(),
        sub_lines,
        is_degraded: true,
    }
}

fn layout_rings(specs: Vec<RingSpec>, top_y: f32) -> Vec<RingTileLayout> {
    let count = specs.len();
    if count == 0 {
        return Vec::new();
    }

    let max_sub_lines = specs.iter().map(|s| s.sub_lines.len()).max().unwrap_or(0);
    let sub_section_height = if max_sub_lines == 0 {
        0.0
    } else {
        RING_SUB_TOP_GAP_DIP
            + max_sub_lines as f32 * RING_SUB_LINE_HEIGHT_DIP
            + (max_sub_lines - 1) as f32 * RING_SUB_LINE_GAP_DIP
    };
    let tile_height =
        RING_TILE_PAD_TOP_DIP + RING_BOX_DIP + sub_section_height + RING_TILE_PAD_BOTTOM_DIP;

    let total_gaps = RING_COL_GAP_DIP * (count - 1) as f32;
    let col_width = (CONTENT_WIDTH_DIP - total_gaps) / count as f32;

    specs
        .into_iter()
        .enumerate()
        .map(|(idx, spec)| {
            let x = CARD_PAD_X_DIP + idx as f32 * (col_width + RING_COL_GAP_DIP);
            let tile_rect = DipRect::new(x, top_y, col_width, tile_height);
            RingTileLayout {
                kind: spec.kind,
                label: spec.label,
                tile_rect,
                ring_center_x: x + col_width * 0.5,
                ring_center_y: top_y + RING_TILE_PAD_TOP_DIP + RING_BOX_DIP * 0.5,
                ring_radius: RING_RADIUS_DIP,
                ring_stroke_width: RING_STROKE_WIDTH_DIP,
                progress: spec.progress,
                primary_text: spec.primary_text,
                sub_lines: spec.sub_lines,
                is_degraded: spec.is_degraded,
            }
        })
        .collect()
}

fn build_io_specs(config: &AppConfig, snapshot: Option<&MetricSnapshot>) -> Vec<IoPillSpec> {
    let mut specs = Vec::with_capacity(2);
    if config.visible_metrics.disk {
        specs.push(build_disk_pill(snapshot.map(|s| &s.disk)));
    }
    if config.visible_metrics.network {
        specs.push(build_network_pill(snapshot.map(|s| &s.network)));
    }
    specs
}

fn build_disk_pill(disk: Option<&MetricValue<DiskMetrics>>) -> IoPillSpec {
    let content = match disk {
        None => IoPillContent::Unavailable {
            primary: UNAVAILABLE_DASH,
            reason: None,
        },
        Some(MetricValue::Available(metrics)) => IoPillContent::Rates {
            first_prefix: "R",
            first_value: format_throughput_bytes_per_sec(metrics.read_bytes_per_sec),
            second_prefix: "W",
            second_value: format_throughput_bytes_per_sec(metrics.write_bytes_per_sec),
        },
        Some(other) => IoPillContent::Unavailable {
            primary: UNAVAILABLE_DASH,
            reason: unavailable_reason(other),
        },
    };
    IoPillSpec {
        kind: IoPillKind::Disk,
        label: "磁盘",
        content,
    }
}

fn build_network_pill(network: Option<&MetricValue<NetworkMetrics>>) -> IoPillSpec {
    let content = match network {
        None => IoPillContent::Unavailable {
            primary: UNAVAILABLE_DASH,
            reason: None,
        },
        Some(MetricValue::Available(metrics)) => IoPillContent::Rates {
            first_prefix: "↓",
            first_value: format_throughput_bytes_per_sec(metrics.download_bytes_per_sec),
            second_prefix: "↑",
            second_value: format_throughput_bytes_per_sec(metrics.upload_bytes_per_sec),
        },
        Some(other) => IoPillContent::Unavailable {
            primary: UNAVAILABLE_DASH,
            reason: unavailable_reason(other),
        },
    };
    IoPillSpec {
        kind: IoPillKind::Network,
        label: "网络",
        content,
    }
}

fn layout_io_pills(specs: Vec<IoPillSpec>, top_y: f32) -> Vec<IoPillLayout> {
    match specs.len() {
        0 => Vec::new(),
        1 => {
            let spec = specs.into_iter().next().expect("checked len == 1");
            let height = match &spec.content {
                IoPillContent::Unavailable {
                    reason: Some(_), ..
                } => IO_FULL_WIDTH_REASON_HEIGHT_DIP,
                _ => IO_FULL_WIDTH_SINGLE_LINE_HEIGHT_DIP,
            };
            vec![IoPillLayout {
                kind: spec.kind,
                label: spec.label,
                rect: DipRect::new(CARD_PAD_X_DIP, top_y, CONTENT_WIDTH_DIP, height),
                is_full_width: true,
                content: spec.content,
            }]
        }
        _ => {
            let col_width = (CONTENT_WIDTH_DIP - IO_PILL_GAP_DIP) * 0.5;
            let height = if specs.iter().any(|s| s.content.has_two_detail_lines()) {
                IO_SIDE_BY_SIDE_TWO_LINE_HEIGHT_DIP
            } else {
                IO_SIDE_BY_SIDE_SINGLE_LINE_HEIGHT_DIP
            };
            specs
                .into_iter()
                .enumerate()
                .map(|(idx, spec)| {
                    let x = CARD_PAD_X_DIP + idx as f32 * (col_width + IO_PILL_GAP_DIP);
                    IoPillLayout {
                        kind: spec.kind,
                        label: spec.label,
                        rect: DipRect::new(x, top_y, col_width, height),
                        is_full_width: false,
                        content: spec.content,
                    }
                })
                .collect()
        }
    }
}

fn layout_footer(
    config: &AppConfig,
    effective_click_through: bool,
    row_top_y: f32,
    divider_y: Option<f32>,
) -> FooterLayout {
    let badge_y = row_top_y + (FOOTER_ROW_HEIGHT_DIP - BADGE_HEIGHT_DIP) * 0.5;
    let mut badge_x = CARD_PAD_X_DIP;
    let mut badges = Vec::with_capacity(3);

    let (layer_label, layer_width) = match config.window_layer {
        WindowLayer::Desktop => ("贴桌面", 40.0),
        WindowLayer::AlwaysOnTop => ("置顶", 32.0),
    };
    badges.push(StatusBadgeLayout {
        label: layer_label,
        is_warning: false,
        rect: DipRect::new(badge_x, badge_y, layer_width, BADGE_HEIGHT_DIP),
    });
    badge_x += layer_width + BADGE_GAP_DIP;

    if config.locked {
        let lock_width = 32.0;
        badges.push(StatusBadgeLayout {
            label: "锁定",
            is_warning: false,
            rect: DipRect::new(badge_x, badge_y, lock_width, BADGE_HEIGHT_DIP),
        });
        badge_x += lock_width + BADGE_GAP_DIP;
    }

    if effective_click_through {
        let ct_width = 32.0;
        badges.push(StatusBadgeLayout {
            label: "穿透",
            is_warning: true,
            rect: DipRect::new(badge_x, badge_y, ct_width, BADGE_HEIGHT_DIP),
        });
    }

    let detail_x = CARD_PAD_X_DIP + CONTENT_WIDTH_DIP - DETAIL_BUTTON_WIDTH_DIP;
    let detail_button = DetailButtonLayout {
        label: "详细 ↗",
        rect: DipRect::new(
            detail_x,
            row_top_y,
            DETAIL_BUTTON_WIDTH_DIP,
            FOOTER_ROW_HEIGHT_DIP,
        ),
    };

    FooterLayout {
        divider_y,
        rect: DipRect::new(
            CARD_PAD_X_DIP,
            row_top_y,
            CONTENT_WIDTH_DIP,
            FOOTER_ROW_HEIGHT_DIP,
        ),
        badges,
        detail_button,
    }
}
