pub(crate) mod click_through;
mod compact_layout;
mod desktop_layer;
mod detail_layout;
mod detail_model;
mod detail_renderer;
mod format;
mod host;
mod host_state;
mod icon;
mod menu_model;
mod placement;
mod renderer;
mod theme;
mod tray;
mod window;

use std::fmt;
use std::sync::Arc;

use contracts::{AppConfig, AutostartStatus, InventoryState, MetricSnapshot, UiEvent};

use crate::host::WakeupShared;

/// Opt-in test seam exposing internal pure-logic helpers and fault-injection hooks.
#[cfg(feature = "test-support")]
pub mod test_support {
    #[cfg(windows)]
    pub use crate::click_through::win32::{
        DCompClickThroughProbe, Win32ClickThroughBackend, Win32ClickThroughController,
        apply_click_through, read_click_through_active,
    };
    pub use crate::click_through::{
        CLICK_THROUGH_EX_STYLE_MASK, ClickThroughBackend, ClickThroughController,
        ClickThroughStrategy, EX_STYLE_LAYERED, EX_STYLE_TRANSPARENT,
        compute_click_through_ex_style, effective_click_through, is_click_through_ex_style,
    };
    pub use crate::compact_layout::{
        CompactHitZone, CompactLayout, DetailButtonLayout, DipRect, FooterLayout, IoPillContent,
        IoPillKind, IoPillLayout, RingKind, RingTileLayout, StatusBadgeLayout,
        compute_compact_layout,
    };
    #[cfg(windows)]
    pub use crate::desktop_layer::win32::{
        DesktopLayerController, discover_desktop_shell_topology,
    };
    pub use crate::desktop_layer::{
        DesktopLayerState, DesktopShellTopology, DesktopZOrderCommand, ForegroundWindowKind,
        REVEAL_HIGHLIGHT_TICK_MS, RawHwnd, RevealHighlight, RevealHighlightTransition,
        ShellWindowSnapshot, WindowPosChangingAction, decide_window_pos_changing,
        resolve_desktop_shell_topology,
    };
    pub use crate::detail_layout::{
        DETAIL_BANNER_HEIGHT_DIP, DETAIL_BANNER_PAD_X_DIP, DETAIL_CATEGORY_TITLE_GAP_DIP,
        DETAIL_CATEGORY_TITLE_HEIGHT_DIP, DETAIL_CONTENT_PAD_BOTTOM_DIP,
        DETAIL_CONTENT_PAD_TOP_DIP, DETAIL_CONTENT_PAD_X_DIP, DETAIL_COPY_BUTTON_WIDTH_DIP,
        DETAIL_FOOTER_HEIGHT_DIP, DETAIL_FOOTER_PAD_X_DIP, DETAIL_HEADER_BUTTON_CORNER_RADIUS_DIP,
        DETAIL_HEADER_BUTTON_HEIGHT_DIP, DETAIL_HEADER_CONTROL_GAP_DIP, DETAIL_HEADER_PAD_X_DIP,
        DETAIL_HEADER_TITLE_WIDTH_DIP, DETAIL_KV_COL_GAP_DIP, DETAIL_KV_KEY_WIDTH_DIP,
        DETAIL_KV_ROW_GAP_DIP, DETAIL_KV_ROW_HEIGHT_DIP, DETAIL_NAV_ITEM_CORNER_RADIUS_DIP,
        DETAIL_NAV_ITEM_GAP_DIP, DETAIL_NAV_ITEM_HEIGHT_DIP, DETAIL_NAV_PAD_TOP_DIP,
        DETAIL_NAV_PAD_X_DIP, DETAIL_NAV_RAIL_WIDTH_DIP, DETAIL_REFRESH_BUTTON_WIDTH_DIP,
        DETAIL_SCROLL_PAGE_RATIO, DETAIL_SCROLL_WHEEL_STEP_DIP, DETAIL_SCROLLBAR_CORNER_RADIUS_DIP,
        DETAIL_SCROLLBAR_MARGIN_RIGHT_DIP, DETAIL_SCROLLBAR_MARGIN_Y_DIP,
        DETAIL_SCROLLBAR_MIN_THUMB_HEIGHT_DIP, DETAIL_SCROLLBAR_WIDTH_DIP, DETAIL_SECTION_GAP_DIP,
        DETAIL_SECTION_HEADER_GAP_DIP, DETAIL_SECTION_HEADER_HEIGHT_DIP,
        DETAIL_STATUS_BADGE_CORNER_RADIUS_DIP, DETAIL_STATUS_BADGE_HEIGHT_DIP,
        DETAIL_VOLUME_BAR_CORNER_RADIUS_DIP, DETAIL_VOLUME_ROW_GAP_DIP,
        DETAIL_VOLUME_ROW_HEIGHT_DIP, DETAIL_VOLUME_TRACK_HEIGHT_DIP, DetailActionButtonLayout,
        DetailBannerLayout, DetailEmptyPlaceholderLayout, DetailFooterLayout, DetailHitZone,
        DetailKvRowLayout, DetailLayout, DetailLayoutItem, DetailNavItemLayout,
        DetailScrollbarLayout, DetailStatePlaceholderKind, DetailStatePlaceholderLayout,
        DetailStatusBadgeLayout, DetailVolumeBarLayout, DetailWindowHitTest, clamp_scroll_offset,
        compute_detail_layout, compute_detail_layout_with_scroll, detail_copy_button_rect,
        detail_hit_test, detail_refresh_button_rect, detail_window_hit_test,
        scroll_delta_from_wheel, scroll_page_step,
    };
    pub use crate::detail_model::{
        DETAIL_COPY_BUTTON_LABEL, DETAIL_ERROR_TITLE, DETAIL_LOADING_PLACEHOLDER,
        DETAIL_PRIVACY_FOOTER_TEXT, DETAIL_REFRESH_BUTTON_LABEL, DETAIL_STATUS_CACHED,
        DETAIL_STATUS_FAILED, DETAIL_STATUS_FAILED_CACHED, DETAIL_STATUS_LOADING,
        DETAIL_STATUS_REFRESHING, DetailBanner, DetailBannerTone, DetailBodyState, DetailCategory,
        DetailCategoryContent, DetailEntry, DetailKvRow, DetailSection, DetailStatusBadge,
        DetailStatusTone, DetailViewModel, EMPTY_CATEGORY_PLACEHOLDER, VolumeBarModel,
        VolumeBarTone, format_detail_capacity_bytes, format_link_speed_mbps, format_volume_bar,
        next_displayed_inventory,
    };
    pub use crate::detail_renderer::DetailScene;
    pub use crate::format::{
        UNAVAILABLE_DASH, format_frequency_ghz, format_memory_gb, format_percent,
        format_temperature_celsius, format_throughput_bytes_per_sec, format_vram_gb,
        sanitize_percent_fraction, unavailable_reason,
    };
    pub use crate::host::{
        CompactWindowHitTest, HostBackend, HostController, WakeupAction, WakeupMessage,
        WakeupPoster, WindowInfo, dispatch_compact_click, dispatch_detail_close,
        dispatch_detail_dpi_changed, dispatch_detail_key_down, dispatch_detail_left_click,
        dispatch_detail_mouse_wheel, dispatch_device_change, dispatch_display_change,
        dispatch_display_power, dispatch_dpi_changed, dispatch_end_session,
        dispatch_enter_size_move, dispatch_exit_size_move, dispatch_menu_command, dispatch_moving,
        dispatch_power_suspend, dispatch_reveal_highlight_tick, dispatch_session_lock,
        dispatch_setting_change, dispatch_taskbar_created, dispatch_tray_left_click,
        dispatch_tray_retry_tick, dispatch_wakeup, dispatch_work_area_change,
        run_host_with_backend,
    };
    pub use crate::host_state::{
        D2DERR_RECREATE_TARGET_CODE, DXGI_ERROR_DEVICE_REMOVED_CODE, DXGI_ERROR_DEVICE_RESET_CODE,
        DeviceRecoveryTracker, RenderPauseState, display_state_is_off, is_device_lost_hresult,
    };
    pub use crate::icon::{
        EMBEDDED_ICON_SIZES, build_icon_dib_resource, select_embedded_icon_size,
    };
    pub use crate::menu_model::{
        MenuCommand, MenuEntry, MenuLocalAction, MenuOutcome, MenuState, MetricCategory,
        apply_menu_command, build_menu,
    };
    pub use crate::placement::{
        MonitorDescriptor, ResolvedPlacement, SNAP_THRESHOLD_DIP, SnapResult, anchor_from_rect,
        resize_preserving_anchor, resolve_detail_placement, resolve_placement, snap_drag_rect,
    };
    pub use crate::renderer::{
        CompactScene, RenderError, RendererBackendKind, SharedGpuStack,
        select_d3d_device_with_fallback,
    };
    pub use crate::theme::{ResolvedTheme, Rgba, ThemePalette, resolve_theme};
    pub use crate::tray::{
        TRAY_ICON_ID, TRAY_RETRY_COUNT, TRAY_RETRY_INTERVAL_MS, TrayNotice, TrayState,
        TrayTransition, add_or_refresh_tray_icon, encode_utf16_fixed, init_tray_with_retries,
    };
    pub use crate::window::{
        COMPACT_CARD_BORDER_WIDTH_DIP, COMPACT_CARD_CORNER_RADIUS_DIP,
        COMPACT_CARD_DEFAULT_HEIGHT_DIP, COMPACT_CARD_WIDTH_DIP,
        DETAIL_CLOSE_BUTTON_MARGIN_RIGHT_DIP, DETAIL_CLOSE_BUTTON_SIZE_DIP,
        DETAIL_HEADER_HEIGHT_DIP, DETAIL_WINDOW_BORDER_WIDTH_DIP, DETAIL_WINDOW_CORNER_RADIUS_DIP,
        DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_TITLE, DETAIL_WINDOW_WIDTH_DIP, FALLBACK_INSET_DIP,
        PixelRect, SPI_SETWORKAREA_WPARAM, SettingChangeKind, VK_DOWN_CODE, VK_ESCAPE_CODE,
        VK_NEXT_CODE, VK_PRIOR_CODE, VK_UP_CODE, WHEEL_DELTA, WorkAreaRect,
        center_rect_in_work_area, classify_setting_change, detail_close_button_rect,
        detail_header_rect, dip_to_px, fallback_placement_rect, px_to_dip,
    };
}

/// Read-only latest-value slot polled by the UI thread on wakeup (`C-04@v1`).
pub trait StateReadSlot<T>: Send + Sync {
    fn read_latest(&self) -> T;
}

/// Thread-safe handle used by background workers to wake the UI thread (`C-04@v1`).
#[derive(Clone)]
pub struct UiWakeupHandle {
    shared: Arc<WakeupShared>,
}

/// Failure modes for the Win32/Direct2D desktop UI host (`C-04@v1`).
#[derive(Debug)]
pub enum UiError {
    WindowInitFailed(String),
    RendererInitFailed(String),
    TrayInitFailed(String),
    DeviceLostExhausted,
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowInitFailed(msg) => write!(f, "window initialization failed: {msg}"),
            Self::RendererInitFailed(msg) => write!(f, "renderer initialization failed: {msg}"),
            Self::TrayInitFailed(msg) => write!(f, "system tray initialization failed: {msg}"),
            Self::DeviceLostExhausted => {
                write!(
                    f,
                    "Direct2D/DXGI device recovery failed 3 consecutive times"
                )
            }
        }
    }
}

impl std::error::Error for UiError {}

/// Single-threaded Win32 + Direct2D/DirectComposition UI host (`C-04@v1`).
pub struct DesktopUiHost;

impl DesktopUiHost {
    pub fn run_message_loop(
        initial_config: AppConfig,
        initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(UiWakeupHandle),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        #[cfg(windows)]
        {
            host::run_win32_message_loop(
                initial_config,
                initial_autostart,
                snapshot_slot,
                inventory_slot,
                on_ready,
                on_event,
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (
                initial_config,
                initial_autostart,
                snapshot_slot,
                inventory_slot,
                on_ready,
                on_event,
            );
            Err(UiError::WindowInitFailed(
                "desktop_ui requires Windows".into(),
            ))
        }
    }
}

impl UiWakeupHandle {
    pub(crate) fn from_shared(shared: Arc<WakeupShared>) -> Self {
        Self { shared }
    }

    pub fn notify_snapshot(&self) {
        self.shared.notify_snapshot();
    }

    pub fn notify_inventory(&self) {
        self.shared.notify_inventory();
    }

    pub fn notify_autostart(&self, status: AutostartStatus) {
        self.shared.notify_autostart(status);
    }

    pub fn show_tray_notice(&self, title: &str, body: &str) {
        self.shared.show_tray_notice(title, body);
    }

    pub fn reveal_compact_view(&self) {
        self.shared.reveal_compact_view();
    }

    pub fn request_exit(&self) {
        self.shared.request_exit();
    }

    pub fn cleanup_tray_best_effort(&self) {
        self.shared.cleanup_tray_best_effort();
    }
}
