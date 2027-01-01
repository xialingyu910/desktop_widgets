use crate::compact_layout::DipRect;
use crate::detail_model::{
    DETAIL_COPY_BUTTON_LABEL, DETAIL_REFRESH_BUTTON_LABEL, DETAIL_STATUS_CACHED,
    DETAIL_STATUS_FAILED_CACHED, DetailBannerTone, DetailBodyState, DetailCategory, DetailEntry,
    DetailStatusTone, DetailViewModel, VolumeBarTone,
};
use crate::window::{
    DETAIL_HEADER_HEIGHT_DIP, DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_WIDTH_DIP, WHEEL_DELTA,
    detail_close_button_rect, detail_header_rect,
};

/// Horizontal padding inside the top header bar in DIPs.
pub const DETAIL_HEADER_PAD_X_DIP: f32 = 16.0;

/// Reserved width for the top-left header title (`"硬件详细信息"`) in DIPs.
pub const DETAIL_HEADER_TITLE_WIDTH_DIP: f32 = 92.0;

/// Horizontal spacing between adjacent header controls in DIPs.
pub const DETAIL_HEADER_CONTROL_GAP_DIP: f32 = 8.0;

/// Height of the header action buttons (`"复制配置摘要"`, `"刷新"`) in DIPs.
pub const DETAIL_HEADER_BUTTON_HEIGHT_DIP: f32 = 28.0;

/// Corner radius of header action buttons in DIPs.
pub const DETAIL_HEADER_BUTTON_CORNER_RADIUS_DIP: f32 = 6.0;

/// Width of the header `"复制配置摘要"` button in DIPs.
pub const DETAIL_COPY_BUTTON_WIDTH_DIP: f32 = 96.0;

/// Width of the header `"刷新"` button in DIPs.
pub const DETAIL_REFRESH_BUTTON_WIDTH_DIP: f32 = 52.0;

/// Height of the header status badge pill in DIPs.
pub const DETAIL_STATUS_BADGE_HEIGHT_DIP: f32 = 22.0;

/// Corner radius of the header status badge pill in DIPs.
pub const DETAIL_STATUS_BADGE_CORNER_RADIUS_DIP: f32 = 11.0;

/// Height of each non-blocking banner strip below the header in DIPs.
pub const DETAIL_BANNER_HEIGHT_DIP: f32 = 30.0;

/// Horizontal padding inside a banner strip in DIPs.
pub const DETAIL_BANNER_PAD_X_DIP: f32 = 16.0;

/// Height of the pinned bottom privacy-footer strip in DIPs.
pub const DETAIL_FOOTER_HEIGHT_DIP: f32 = 28.0;

/// Horizontal padding inside the bottom privacy-footer strip in DIPs.
pub const DETAIL_FOOTER_PAD_X_DIP: f32 = 16.0;

/// Width of the left **Detail Category** navigation rail in DIPs.
pub const DETAIL_NAV_RAIL_WIDTH_DIP: f32 = 140.0;

/// Horizontal padding inside the left navigation rail in DIPs.
pub const DETAIL_NAV_PAD_X_DIP: f32 = 10.0;

/// Top padding inside the left navigation rail in DIPs.
pub const DETAIL_NAV_PAD_TOP_DIP: f32 = 12.0;

/// Height of each navigation rail item in DIPs.
pub const DETAIL_NAV_ITEM_HEIGHT_DIP: f32 = 32.0;

/// Vertical gap between navigation rail items in DIPs.
pub const DETAIL_NAV_ITEM_GAP_DIP: f32 = 4.0;

/// Horizontal padding inside the right detail viewport in DIPs.
pub const DETAIL_CONTENT_PAD_X_DIP: f32 = 16.0;

/// Top padding inside the right detail viewport in DIPs.
pub const DETAIL_CONTENT_PAD_TOP_DIP: f32 = 14.0;

/// Bottom padding inside the right detail viewport in DIPs.
pub const DETAIL_CONTENT_PAD_BOTTOM_DIP: f32 = 14.0;

/// Height of the selected category title line at the top of the right pane in DIPs.
pub const DETAIL_CATEGORY_TITLE_HEIGHT_DIP: f32 = 24.0;

/// Gap below the category title before the first section/row in DIPs.
pub const DETAIL_CATEGORY_TITLE_GAP_DIP: f32 = 8.0;

/// Fixed single-line height of every key/value row in DIPs (Grilling #17).
pub const DETAIL_KV_ROW_HEIGHT_DIP: f32 = 26.0;

/// Vertical gap between consecutive key/value rows in DIPs.
pub const DETAIL_KV_ROW_GAP_DIP: f32 = 2.0;

/// Fixed width of the key column inside right-pane KV rows in DIPs (Grilling #17: ~120 DIP).
pub const DETAIL_KV_KEY_WIDTH_DIP: f32 = 120.0;

/// Horizontal gap between the key column and value column in DIPs.
pub const DETAIL_KV_COL_GAP_DIP: f32 = 12.0;

/// Height of a section header label (e.g. "物理磁盘", "逻辑卷", "GPU 1") in DIPs.
pub const DETAIL_SECTION_HEADER_HEIGHT_DIP: f32 = 22.0;

/// Vertical spacing above a subsequent section (between sections) in DIPs.
pub const DETAIL_SECTION_GAP_DIP: f32 = 12.0;

/// Vertical gap below a section header before its first entry in DIPs.
pub const DETAIL_SECTION_HEADER_GAP_DIP: f32 = 4.0;

/// Total height of one logical volume capacity bar block in DIPs.
pub const DETAIL_VOLUME_ROW_HEIGHT_DIP: f32 = 54.0;

/// Vertical gap between consecutive logical volume capacity bars in DIPs.
pub const DETAIL_VOLUME_ROW_GAP_DIP: f32 = 10.0;

/// Height of the rounded volume capacity bar track/fill in DIPs.
pub const DETAIL_VOLUME_TRACK_HEIGHT_DIP: f32 = 8.0;

/// Corner radius of navigation selection pills in DIPs.
pub const DETAIL_NAV_ITEM_CORNER_RADIUS_DIP: f32 = 6.0;

/// Corner radius of volume capacity bar tracks and fills in DIPs.
pub const DETAIL_VOLUME_BAR_CORNER_RADIUS_DIP: f32 = 4.0;

/// Width of the thin, non-draggable right-pane overlay scrollbar in DIPs.
pub const DETAIL_SCROLLBAR_WIDTH_DIP: f32 = 4.0;

/// Right-edge inset of the overlay scrollbar inside `content_viewport_rect` in DIPs.
pub const DETAIL_SCROLLBAR_MARGIN_RIGHT_DIP: f32 = 4.0;

/// Top/bottom vertical inset of the overlay scrollbar track inside `content_viewport_rect` in DIPs.
pub const DETAIL_SCROLLBAR_MARGIN_Y_DIP: f32 = 6.0;

/// Minimum height of the overlay scrollbar thumb in DIPs (clamped to track height).
pub const DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP: f32 = 24.0;

/// Corner radius of the overlay scrollbar track and thumb in DIPs.
#[allow(dead_code)]
pub const DETAIL_SCROLLBAR_CORNER_RADIUS_DIP: f32 = 2.0;

/// Vertical scroll distance in DIPs for one standard `WHEEL_DELTA` (`120`) mouse wheel notch.
pub const DETAIL_SCROLL_WHEEL_STEP_DIP: f32 = 56.0;

/// Fraction of `content_viewport_rect.height` scrolled by one `PageUp`/`PageDown` step so
/// adjacent reading context remains visible.
pub const DETAIL_SCROLL_PAGE_RATIO: f32 = 0.85;

/// Logical hit zones of the **Detail View** window (in client-area DIPs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailHitZone {
    /// Draggable top header bar excluding interactive buttons.
    HeaderDrag,
    /// Header `"复制配置摘要"` action button.
    CopySummaryButton,
    /// Header `"刷新"` action button.
    RefreshButton,
    /// Top-right close (`×`) button.
    CloseButton,
    /// One of the 7 fixed **Detail Category** navigation items in the left rail.
    NavItem(DetailCategory),
    /// Main body area below the header bar (banners, right pane, nav padding, privacy footer).
    Body,
    /// Outside the `600×430 DIP` card bounds.
    Outside,
}

impl DetailHitZone {
    /// Maps a logical **Detail View** hit zone to a Win32 `WM_NCHITTEST` classification.
    pub const fn window_hit_test(self) -> DetailWindowHitTest {
        match self {
            Self::HeaderDrag => DetailWindowHitTest::Caption,
            Self::CopySummaryButton
            | Self::RefreshButton
            | Self::CloseButton
            | Self::NavItem(_)
            | Self::Body
            | Self::Outside => DetailWindowHitTest::Client,
        }
    }
}

/// Result of `WM_NCHITTEST` classification on the **Detail View** window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailWindowHitTest {
    Client,
    Caption,
}

/// Computed DIP geometry for the header status badge pill.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailStatusBadgeLayout {
    pub rect: DipRect,
    pub label: &'static str,
    pub tone: DetailStatusTone,
}

/// Computed DIP geometry for one header action button (`"复制配置摘要"` or `"刷新"`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailActionButtonLayout {
    pub rect: DipRect,
    pub label: &'static str,
    pub enabled: bool,
}

/// Computed DIP geometry for one non-blocking banner below the header.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailBannerLayout {
    pub rect: DipRect,
    pub text_rect: DipRect,
    pub tone: DetailBannerTone,
    pub text: String,
}

/// Computed DIP geometry for the pinned bottom privacy-footer strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailFooterLayout {
    pub rect: DipRect,
    pub text_rect: DipRect,
    pub text: &'static str,
}

/// Kind of whole-page state placeholder rendered in the right pane when no **Displayed Inventory**
/// is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailStatePlaceholderKind {
    Loading,
    Error,
}

/// Centered whole-page placeholder layout for initial `Loading` or `Failed { cached: None }`.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailStatePlaceholderLayout {
    pub kind: DetailStatePlaceholderKind,
    pub title_rect: DipRect,
    pub title: String,
    pub detail_rect: Option<DipRect>,
    pub detail: Option<String>,
}

/// Computed DIP geometry for one left-rail navigation button.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailNavItemLayout {
    pub category: DetailCategory,
    pub label: &'static str,
    pub rect: DipRect,
    pub text_rect: DipRect,
    pub indicator_rect: DipRect,
    pub selected: bool,
}

/// Computed DIP geometry for one single-line key/value detail row.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailKvRowLayout {
    pub row_rect: DipRect,
    pub key_rect: DipRect,
    pub value_rect: DipRect,
    pub key: String,
    pub value: String,
}

/// Computed DIP geometry for one logical volume capacity bar block.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailVolumeBarLayout {
    pub row_rect: DipRect,
    pub title_rect: DipRect,
    pub track_rect: DipRect,
    pub fill_rect: DipRect,
    pub label_rect: DipRect,
    pub title: String,
    pub usage_label: String,
    pub fill_ratio: f32,
    pub tone: VolumeBarTone,
}

/// One laid-out element inside the right detail viewport (in un-scrolled client-area DIPs).
///
/// Downstream scrolling (#55) translates these coordinates by `-scroll_offset_dip` while
/// clipping to [`DetailLayout::content_viewport_rect`].
#[derive(Clone, Debug, PartialEq)]
pub enum DetailLayoutItem {
    SectionDivider { x_start: f32, x_end: f32, y: f32 },
    SectionHeader { rect: DipRect, title: String },
    KeyValue(DetailKvRowLayout),
    VolumeBar(DetailVolumeBarLayout),
}

/// Centered placeholder layout displayed when a **Detail Category** has no detected entries.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailEmptyPlaceholderLayout {
    pub rect: DipRect,
    pub text: &'static str,
}

/// Computed DIP geometry for the thin, non-draggable overlay scrollbar drawn on the right edge
/// of [`DetailLayout::content_viewport_rect`] strictly when content overflows (`max_scroll_dip > 0.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailScrollbarLayout {
    pub track_rect: DipRect,
    pub thumb_rect: DipRect,
}

/// Complete pure DIP layout for one frame of the `600×430 DIP` **Detail View**.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailLayout {
    pub header_rect: DipRect,
    pub header_title_rect: DipRect,
    pub status_badge: DetailStatusBadgeLayout,
    pub copy_button: DetailActionButtonLayout,
    pub refresh_button: DetailActionButtonLayout,
    pub close_button_rect: DipRect,
    pub banners: Vec<DetailBannerLayout>,
    pub nav_rail_rect: DipRect,
    pub nav_items: Vec<DetailNavItemLayout>,
    pub content_viewport_rect: DipRect,
    pub category_title_rect: DipRect,
    pub category_title: &'static str,
    pub items: Vec<DetailLayoutItem>,
    pub empty_placeholder: Option<DetailEmptyPlaceholderLayout>,
    pub state_placeholder: Option<DetailStatePlaceholderLayout>,
    /// Total vertical content height inside `content_viewport_rect` (including top/bottom padding).
    pub content_height_dip: f32,
    /// Maximum vertical scroll offset in DIPs (`(content_height_dip - viewport.height).max(0.0)`).
    pub max_scroll_dip: f32,
    /// Active vertical scroll offset in DIPs, strictly clamped to `0.0..=max_scroll_dip`.
    pub scroll_offset_dip: f32,
    /// Overlay scrollbar geometry, `Some` strictly when `max_scroll_dip > 0.0`.
    pub scrollbar: Option<DetailScrollbarLayout>,
    pub footer: DetailFooterLayout,
}

impl DetailLayout {
    /// Classifies a client-area DIP coordinate against this layout's interactive zones.
    pub fn hit_test(&self, x_dip: f32, y_dip: f32) -> DetailHitZone {
        let bounds = DipRect::new(0.0, 0.0, DETAIL_WINDOW_WIDTH_DIP, DETAIL_WINDOW_HEIGHT_DIP);
        if !bounds.contains(x_dip, y_dip) {
            return DetailHitZone::Outside;
        }
        if self.close_button_rect.contains(x_dip, y_dip) {
            return DetailHitZone::CloseButton;
        }
        if self.refresh_button.rect.contains(x_dip, y_dip) {
            return DetailHitZone::RefreshButton;
        }
        if self.copy_button.rect.contains(x_dip, y_dip) {
            return DetailHitZone::CopySummaryButton;
        }
        if self.header_rect.contains(x_dip, y_dip) {
            return DetailHitZone::HeaderDrag;
        }
        for nav in &self.nav_items {
            if nav.rect.contains(x_dip, y_dip) {
                return DetailHitZone::NavItem(nav.category);
            }
        }
        DetailHitZone::Body
    }
}

/// Returns the fixed DIP bounds of the header `"刷新"` button.
pub fn detail_refresh_button_rect() -> DipRect {
    let close = detail_close_button_rect();
    let x = close.x - DETAIL_HEADER_CONTROL_GAP_DIP - DETAIL_REFRESH_BUTTON_WIDTH_DIP;
    let y = (DETAIL_HEADER_HEIGHT_DIP - DETAIL_HEADER_BUTTON_HEIGHT_DIP) * 0.5;
    DipRect::new(
        x,
        y,
        DETAIL_REFRESH_BUTTON_WIDTH_DIP,
        DETAIL_HEADER_BUTTON_HEIGHT_DIP,
    )
}

/// Returns the fixed DIP bounds of the header `"复制配置摘要"` button.
pub fn detail_copy_button_rect() -> DipRect {
    let refresh = detail_refresh_button_rect();
    let x = refresh.x - DETAIL_HEADER_CONTROL_GAP_DIP - DETAIL_COPY_BUTTON_WIDTH_DIP;
    let y = (DETAIL_HEADER_HEIGHT_DIP - DETAIL_HEADER_BUTTON_HEIGHT_DIP) * 0.5;
    DipRect::new(
        x,
        y,
        DETAIL_COPY_BUTTON_WIDTH_DIP,
        DETAIL_HEADER_BUTTON_HEIGHT_DIP,
    )
}

fn status_badge_width_dip(label: &'static str) -> f32 {
    if label == DETAIL_STATUS_CACHED {
        56.0
    } else if label == DETAIL_STATUS_FAILED_CACHED {
        138.0
    } else {
        68.0
    }
}

/// Computes the fixed 7-item left navigation rail geometry for a given `body_top_y`.
fn build_nav_items(body_top_y: f32, selected_category: DetailCategory) -> Vec<DetailNavItemLayout> {
    let item_width = (DETAIL_NAV_RAIL_WIDTH_DIP - DETAIL_NAV_PAD_X_DIP * 2.0).max(0.0);
    let mut items = Vec::with_capacity(DetailCategory::ALL.len());
    let mut y = body_top_y + DETAIL_NAV_PAD_TOP_DIP;

    for category in DetailCategory::ALL {
        let rect = DipRect::new(
            DETAIL_NAV_PAD_X_DIP,
            y,
            item_width,
            DETAIL_NAV_ITEM_HEIGHT_DIP,
        );
        let indicator_h = 16.0;
        let indicator_rect = DipRect::new(
            rect.x + 2.0,
            rect.y + (rect.height - indicator_h) * 0.5,
            3.0,
            indicator_h,
        );
        let text_rect = DipRect::new(
            rect.x + 12.0,
            rect.y,
            (rect.width - 18.0).max(0.0),
            rect.height,
        );
        items.push(DetailNavItemLayout {
            category,
            label: category.label(),
            rect,
            text_rect,
            indicator_rect,
            selected: category == selected_category,
        });
        y += DETAIL_NAV_ITEM_HEIGHT_DIP + DETAIL_NAV_ITEM_GAP_DIP;
    }

    items
}

/// Classifies a client-area DIP coordinate inside the **Detail View** shell & fixed nav rail.
pub fn detail_hit_test(x_dip: f32, y_dip: f32) -> DetailHitZone {
    let bounds = DipRect::new(0.0, 0.0, DETAIL_WINDOW_WIDTH_DIP, DETAIL_WINDOW_HEIGHT_DIP);
    if !bounds.contains(x_dip, y_dip) {
        return DetailHitZone::Outside;
    }
    if detail_close_button_rect().contains(x_dip, y_dip) {
        return DetailHitZone::CloseButton;
    }
    if detail_refresh_button_rect().contains(x_dip, y_dip) {
        return DetailHitZone::RefreshButton;
    }
    if detail_copy_button_rect().contains(x_dip, y_dip) {
        return DetailHitZone::CopySummaryButton;
    }
    if detail_header_rect().contains(x_dip, y_dip) {
        return DetailHitZone::HeaderDrag;
    }
    let nav_items = build_nav_items(DETAIL_HEADER_HEIGHT_DIP, DetailCategory::Cpu);
    for nav in &nav_items {
        if nav.rect.contains(x_dip, y_dip) {
            return DetailHitZone::NavItem(nav.category);
        }
    }
    DetailHitZone::Body
}

/// Classifies a client-area DIP coordinate for **Detail View** `WM_NCHITTEST`.
///
/// Unlike **Compact View**, **Detail View** ignores `config.locked` and **Click-Through**:
/// dragging on the header bar is always enabled while interactive controls return `Client`.
#[cfg_attr(not(feature = "test-support"), allow(dead_code))]
pub fn detail_window_hit_test(x_dip: f32, y_dip: f32) -> DetailWindowHitTest {
    detail_hit_test(x_dip, y_dip).window_hit_test()
}

/// Clamps a candidate right-pane scroll offset into `0.0..=max_scroll_dip`, treating non-finite
/// values (`NaN`, `±inf`) and non-positive scroll ranges as `0.0`.
pub fn clamp_scroll_offset(offset_dip: f32, max_scroll_dip: f32) -> f32 {
    if !max_scroll_dip.is_finite() || max_scroll_dip <= 0.0 {
        return 0.0;
    }
    if !offset_dip.is_finite() {
        return 0.0;
    }
    offset_dip.clamp(0.0, max_scroll_dip)
}

/// Converts a signed Win32 `WM_MOUSEWHEEL` delta (`HIWORD(wParam) as i16`, where `±120` is one
/// standard notch) into a signed vertical scroll-offset delta in DIPs.
///
/// Negative Win32 wheel deltas (scrolling toward the user / down) yield positive DIP offsets;
/// positive wheel deltas (scrolling away / up) yield negative DIP offsets.
pub fn scroll_delta_from_wheel(wheel_delta: i16) -> f32 {
    if wheel_delta == 0 {
        return 0.0;
    }
    -(f32::from(wheel_delta) / f32::from(WHEEL_DELTA)) * DETAIL_SCROLL_WHEEL_STEP_DIP
}

/// Computes the vertical scroll distance in DIPs for one `PageUp`/`PageDown` key press from the
/// active right-pane viewport height.
pub fn scroll_page_step(viewport_height_dip: f32) -> f32 {
    if !viewport_height_dip.is_finite() || viewport_height_dip <= 0.0 {
        return 0.0;
    }
    viewport_height_dip * DETAIL_SCROLL_PAGE_RATIO
}

fn compute_scrollbar_layout(
    viewport: DipRect,
    content_height_dip: f32,
    max_scroll_dip: f32,
    scroll_offset_dip: f32,
) -> Option<DetailScrollbarLayout> {
    if !max_scroll_dip.is_finite()
        || max_scroll_dip <= 0.0
        || !content_height_dip.is_finite()
        || content_height_dip <= viewport.height
        || viewport.height <= 0.0
        || viewport.width <= DETAIL_SCROLLBAR_WIDTH_DIP + DETAIL_SCROLLBAR_MARGIN_RIGHT_DIP
    {
        return None;
    }

    let margin_y = DETAIL_SCROLLBAR_MARGIN_Y_DIP.min(viewport.height * 0.25);
    let track_h = (viewport.height - margin_y * 2.0).max(0.0);
    if track_h <= 0.0 {
        return None;
    }
    let track_x = viewport.right() - DETAIL_SCROLLBAR_MARGIN_RIGHT_DIP - DETAIL_SCROLLBAR_WIDTH_DIP;
    let track_y = viewport.y + margin_y;
    let track_rect = DipRect::new(track_x, track_y, DETAIL_SCROLLBAR_WIDTH_DIP, track_h);

    let visible_ratio = (viewport.height / content_height_dip).clamp(0.0, 1.0);
    let min_thumb_h = DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP.min(track_h);
    let thumb_h = (track_h * visible_ratio).clamp(min_thumb_h, track_h);

    let scroll_ratio = (scroll_offset_dip / max_scroll_dip).clamp(0.0, 1.0);
    let travel_h = (track_h - thumb_h).max(0.0);
    let thumb_y = track_y + travel_h * scroll_ratio;
    let thumb_rect = DipRect::new(track_x, thumb_y, DETAIL_SCROLLBAR_WIDTH_DIP, thumb_h);

    Some(DetailScrollbarLayout {
        track_rect,
        thumb_rect,
    })
}

/// Computes the complete `600×430 DIP` [`DetailLayout`] for `model` and `selected_category`
/// starting at scroll offset `0.0`.
#[cfg_attr(not(feature = "test-support"), allow(dead_code))]
pub fn compute_detail_layout(
    model: &DetailViewModel,
    selected_category: DetailCategory,
) -> DetailLayout {
    compute_detail_layout_with_scroll(model, selected_category, 0.0)
}

/// Computes the complete `600×430 DIP` [`DetailLayout`] for `model`, `selected_category`, and a
/// requested right-pane `scroll_offset_dip` (clamped into `0.0..=max_scroll_dip`).
pub fn compute_detail_layout_with_scroll(
    model: &DetailViewModel,
    selected_category: DetailCategory,
    scroll_offset_dip: f32,
) -> DetailLayout {
    let header_rect = detail_header_rect();
    let close_button_rect = detail_close_button_rect();
    let refresh_rect = detail_refresh_button_rect();
    let copy_rect = detail_copy_button_rect();

    let header_title_rect = DipRect::new(
        DETAIL_HEADER_PAD_X_DIP,
        0.0,
        DETAIL_HEADER_TITLE_WIDTH_DIP,
        DETAIL_HEADER_HEIGHT_DIP,
    );

    let badge_x = header_title_rect.right() + DETAIL_HEADER_CONTROL_GAP_DIP;
    let max_badge_w = (copy_rect.x - DETAIL_HEADER_CONTROL_GAP_DIP - badge_x).max(0.0);
    let badge_w = status_badge_width_dip(model.status_badge.label).min(max_badge_w);
    let badge_y = (DETAIL_HEADER_HEIGHT_DIP - DETAIL_STATUS_BADGE_HEIGHT_DIP) * 0.5;
    let status_badge = DetailStatusBadgeLayout {
        rect: DipRect::new(badge_x, badge_y, badge_w, DETAIL_STATUS_BADGE_HEIGHT_DIP),
        label: model.status_badge.label,
        tone: model.status_badge.tone,
    };

    let copy_button = DetailActionButtonLayout {
        rect: copy_rect,
        label: DETAIL_COPY_BUTTON_LABEL,
        enabled: model.can_copy,
    };
    let refresh_button = DetailActionButtonLayout {
        rect: refresh_rect,
        label: DETAIL_REFRESH_BUTTON_LABEL,
        enabled: model.can_refresh,
    };

    // Stack non-blocking banners directly below the header across the full window width.
    let mut banner_y = DETAIL_HEADER_HEIGHT_DIP;
    let mut banners = Vec::new();
    for banner in model.banners() {
        let rect = DipRect::new(
            0.0,
            banner_y,
            DETAIL_WINDOW_WIDTH_DIP,
            DETAIL_BANNER_HEIGHT_DIP,
        );
        let text_rect = DipRect::new(
            DETAIL_BANNER_PAD_X_DIP,
            banner_y,
            (DETAIL_WINDOW_WIDTH_DIP - DETAIL_BANNER_PAD_X_DIP * 2.0).max(0.0),
            DETAIL_BANNER_HEIGHT_DIP,
        );
        banners.push(DetailBannerLayout {
            rect,
            text_rect,
            tone: banner.tone,
            text: banner.text,
        });
        banner_y += DETAIL_BANNER_HEIGHT_DIP;
    }

    // Pin the bottom privacy-footer strip at the bottom of the 600x430 DIP window.
    let footer_y = (DETAIL_WINDOW_HEIGHT_DIP - DETAIL_FOOTER_HEIGHT_DIP).max(banner_y);
    let footer = DetailFooterLayout {
        rect: DipRect::new(
            0.0,
            footer_y,
            DETAIL_WINDOW_WIDTH_DIP,
            (DETAIL_WINDOW_HEIGHT_DIP - footer_y).max(0.0),
        ),
        text_rect: DipRect::new(
            DETAIL_FOOTER_PAD_X_DIP,
            footer_y,
            (DETAIL_WINDOW_WIDTH_DIP - DETAIL_FOOTER_PAD_X_DIP * 2.0).max(0.0),
            (DETAIL_WINDOW_HEIGHT_DIP - footer_y).max(0.0),
        ),
        text: model.privacy_footer,
    };

    let body_top_y = banner_y;
    let body_bottom_y = footer.rect.y;
    let body_height = (body_bottom_y - body_top_y).max(0.0);

    let nav_rail_rect = DipRect::new(0.0, body_top_y, DETAIL_NAV_RAIL_WIDTH_DIP, body_height);
    let nav_items = build_nav_items(body_top_y, selected_category);

    let content_viewport_rect = DipRect::new(
        DETAIL_NAV_RAIL_WIDTH_DIP,
        body_top_y,
        (DETAIL_WINDOW_WIDTH_DIP - DETAIL_NAV_RAIL_WIDTH_DIP).max(0.0),
        body_height,
    );

    let inner_x = content_viewport_rect.x + DETAIL_CONTENT_PAD_X_DIP;
    let inner_width = (content_viewport_rect.width - DETAIL_CONTENT_PAD_X_DIP * 2.0).max(0.0);

    let mut cursor_y = content_viewport_rect.y + DETAIL_CONTENT_PAD_TOP_DIP;
    let category_title_rect = DipRect::new(
        inner_x,
        cursor_y,
        inner_width,
        DETAIL_CATEGORY_TITLE_HEIGHT_DIP,
    );

    let mut items = Vec::new();
    let empty_placeholder;
    let state_placeholder;
    let content_height_dip;

    match &model.body_state {
        DetailBodyState::Loading { message } => {
            let title_h = 28.0;
            let title_y = content_viewport_rect.y + (content_viewport_rect.height - title_h) * 0.5;
            state_placeholder = Some(DetailStatePlaceholderLayout {
                kind: DetailStatePlaceholderKind::Loading,
                title_rect: DipRect::new(inner_x, title_y, inner_width, title_h),
                title: (*message).to_owned(),
                detail_rect: None,
                detail: None,
            });
            empty_placeholder = None;
            content_height_dip = content_viewport_rect.height;
        }
        DetailBodyState::Error { title, reason } => {
            let title_h = 24.0;
            let gap = 8.0;
            let detail_h = 64.0;
            let block_h = title_h + gap + detail_h;
            let block_y =
                content_viewport_rect.y + (content_viewport_rect.height - block_h).max(0.0) * 0.5;
            let title_rect = DipRect::new(inner_x, block_y, inner_width, title_h);
            let detail_rect = DipRect::new(
                inner_x,
                block_y + title_h + gap,
                inner_width,
                detail_h.min((content_viewport_rect.bottom() - (block_y + title_h + gap)).max(0.0)),
            );
            state_placeholder = Some(DetailStatePlaceholderLayout {
                kind: DetailStatePlaceholderKind::Error,
                title_rect,
                title: (*title).to_owned(),
                detail_rect: Some(detail_rect),
                detail: Some(reason.clone()),
            });
            empty_placeholder = None;
            content_height_dip = content_viewport_rect.height;
        }
        DetailBodyState::Categories => {
            state_placeholder = None;
            cursor_y += DETAIL_CATEGORY_TITLE_HEIGHT_DIP + DETAIL_CATEGORY_TITLE_GAP_DIP;

            let category_content = model.category(selected_category);
            if let Some(placeholder_text) = category_content.empty_placeholder {
                let ph_height = 28.0;
                let ph_y =
                    content_viewport_rect.y + (content_viewport_rect.height - ph_height) * 0.5;
                empty_placeholder = Some(DetailEmptyPlaceholderLayout {
                    rect: DipRect::new(inner_x, ph_y, inner_width, ph_height),
                    text: placeholder_text,
                });
                cursor_y = (ph_y + ph_height).max(cursor_y);
            } else {
                empty_placeholder = None;
                let key_w = DETAIL_KV_KEY_WIDTH_DIP.min(inner_width);
                let value_x = inner_x + key_w + DETAIL_KV_COL_GAP_DIP;
                let value_w = (inner_x + inner_width - value_x).max(0.0);

                for (sec_idx, section) in category_content.sections.iter().enumerate() {
                    if sec_idx > 0 {
                        let divider_y = cursor_y + DETAIL_SECTION_GAP_DIP * 0.5;
                        items.push(DetailLayoutItem::SectionDivider {
                            x_start: inner_x,
                            x_end: inner_x + inner_width,
                            y: divider_y,
                        });
                        cursor_y += DETAIL_SECTION_GAP_DIP;
                    }

                    if let Some(title) = &section.title {
                        items.push(DetailLayoutItem::SectionHeader {
                            rect: DipRect::new(
                                inner_x,
                                cursor_y,
                                inner_width,
                                DETAIL_SECTION_HEADER_HEIGHT_DIP,
                            ),
                            title: title.clone(),
                        });
                        cursor_y +=
                            DETAIL_SECTION_HEADER_HEIGHT_DIP + DETAIL_SECTION_HEADER_GAP_DIP;
                    }

                    for (entry_idx, entry) in section.entries.iter().enumerate() {
                        match entry {
                            DetailEntry::KeyValue(kv) => {
                                if entry_idx > 0 {
                                    cursor_y += DETAIL_KV_ROW_GAP_DIP;
                                }
                                let row_rect = DipRect::new(
                                    inner_x,
                                    cursor_y,
                                    inner_width,
                                    DETAIL_KV_ROW_HEIGHT_DIP,
                                );
                                let key_rect = DipRect::new(
                                    inner_x,
                                    cursor_y,
                                    key_w,
                                    DETAIL_KV_ROW_HEIGHT_DIP,
                                );
                                let value_rect = DipRect::new(
                                    value_x,
                                    cursor_y,
                                    value_w,
                                    DETAIL_KV_ROW_HEIGHT_DIP,
                                );
                                items.push(DetailLayoutItem::KeyValue(DetailKvRowLayout {
                                    row_rect,
                                    key_rect,
                                    value_rect,
                                    key: kv.key.clone(),
                                    value: kv.value.clone(),
                                }));
                                cursor_y += DETAIL_KV_ROW_HEIGHT_DIP;
                            }
                            DetailEntry::VolumeBar(bar) => {
                                if entry_idx > 0 {
                                    cursor_y += DETAIL_VOLUME_ROW_GAP_DIP;
                                }
                                let row_rect = DipRect::new(
                                    inner_x,
                                    cursor_y,
                                    inner_width,
                                    DETAIL_VOLUME_ROW_HEIGHT_DIP,
                                );
                                let title_rect = DipRect::new(inner_x, cursor_y, inner_width, 18.0);
                                let track_rect = DipRect::new(
                                    inner_x,
                                    cursor_y + 22.0,
                                    inner_width,
                                    DETAIL_VOLUME_TRACK_HEIGHT_DIP,
                                );
                                let clamped_ratio = bar.fill_ratio.clamp(0.0, 1.0);
                                let fill_rect = DipRect::new(
                                    track_rect.x,
                                    track_rect.y,
                                    track_rect.width * clamped_ratio,
                                    track_rect.height,
                                );
                                let label_rect =
                                    DipRect::new(inner_x, cursor_y + 34.0, inner_width, 16.0);
                                items.push(DetailLayoutItem::VolumeBar(DetailVolumeBarLayout {
                                    row_rect,
                                    title_rect,
                                    track_rect,
                                    fill_rect,
                                    label_rect,
                                    title: bar.title.clone(),
                                    usage_label: bar.usage_label.clone(),
                                    fill_ratio: clamped_ratio,
                                    tone: bar.tone,
                                }));
                                cursor_y += DETAIL_VOLUME_ROW_HEIGHT_DIP;
                            }
                        }
                    }
                }
            }
            content_height_dip =
                (cursor_y - content_viewport_rect.y + DETAIL_CONTENT_PAD_BOTTOM_DIP).max(0.0);
        }
    }

    let max_scroll_dip = (content_height_dip - content_viewport_rect.height).max(0.0);
    let clamped_scroll_offset = clamp_scroll_offset(scroll_offset_dip, max_scroll_dip);
    let scrollbar = compute_scrollbar_layout(
        content_viewport_rect,
        content_height_dip,
        max_scroll_dip,
        clamped_scroll_offset,
    );

    DetailLayout {
        header_rect,
        header_title_rect,
        status_badge,
        copy_button,
        refresh_button,
        close_button_rect,
        banners,
        nav_rail_rect,
        nav_items,
        content_viewport_rect,
        category_title_rect,
        category_title: selected_category.label(),
        items,
        empty_placeholder,
        state_placeholder,
        content_height_dip,
        max_scroll_dip,
        scroll_offset_dip: clamped_scroll_offset,
        scrollbar,
        footer,
    }
}
