use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use contracts::{
    AppConfig, AutostartStatus, EdgeAnchor, HardwareInventory, InventoryState, MetricSnapshot,
    ThemeMode, UiEvent, WindowLayer,
};

use crate::click_through::effective_click_through;
use crate::compact_layout::CompactHitZone;
use crate::desktop_layer::{REVEAL_HIGHLIGHT_TICK_MS, RevealHighlight, RevealHighlightTransition};
use crate::detail_layout::{clamp_scroll_offset, scroll_delta_from_wheel, scroll_page_step};
use crate::detail_model::{DetailCategory, next_displayed_inventory};
use crate::detail_renderer::{DetailHitZone, DetailScene, DetailWindowHitTest, detail_hit_test};
use crate::host_state::{DeviceRecoveryTracker, RenderPauseState};
use crate::menu_model::{MenuCommand, MenuLocalAction, MenuState, apply_menu_command};
use crate::placement::{
    MonitorDescriptor, SnapResult, anchor_from_rect, resize_preserving_anchor,
    resolve_detail_placement, resolve_placement, snap_drag_rect,
};
use crate::renderer::{CompactScene, RenderError};
use crate::theme::resolve_theme;
use crate::tray::{
    TRAY_RETRY_COUNT, TRAY_RETRY_INTERVAL_MS, TrayNotice, TrayState, TrayTransition,
};
use crate::window::{
    DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_WIDTH_DIP, PixelRect, VK_DOWN_CODE, VK_ESCAPE_CODE,
    VK_NEXT_CODE, VK_PRIOR_CODE, VK_UP_CODE, dip_to_px,
};
use crate::{StateReadSlot, UiError, UiWakeupHandle};

const MAX_QUEUED_TRAY_NOTICES: usize = 16;

/// Coalesced cross-thread wakeup signal routed to the UI main thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeupMessage {
    Snapshot,
    Inventory,
    Autostart,
    TrayNotice,
    Reveal,
    Exit,
}

/// Platform wakeup delivery seam (Win32 `PostMessageW` in production, channel in headless tests).
pub trait WakeupPoster: Send + Sync {
    fn post(&self, msg: WakeupMessage);
    fn cleanup_tray_best_effort(&self);
}

#[derive(Default)]
struct WakeupMailbox {
    latest_autostart: Option<AutostartStatus>,
    tray_notices: VecDeque<(String, String)>,
}

/// Thread-safe coalescing state shared between [`UiWakeupHandle`] clones and the UI thread.
pub(crate) struct WakeupShared {
    closed: AtomicBool,
    snapshot_dirty: AtomicBool,
    inventory_dirty: AtomicBool,
    autostart_dirty: AtomicBool,
    notice_dirty: AtomicBool,
    reveal_dirty: AtomicBool,
    exit_requested: AtomicBool,
    mailbox: Mutex<WakeupMailbox>,
    poster: Arc<dyn WakeupPoster>,
}

impl WakeupShared {
    pub(crate) fn new(poster: Arc<dyn WakeupPoster>) -> Self {
        Self {
            closed: AtomicBool::new(false),
            snapshot_dirty: AtomicBool::new(false),
            inventory_dirty: AtomicBool::new(false),
            autostart_dirty: AtomicBool::new(false),
            notice_dirty: AtomicBool::new(false),
            reveal_dirty: AtomicBool::new(false),
            exit_requested: AtomicBool::new(false),
            mailbox: Mutex::new(WakeupMailbox::default()),
            poster,
        }
    }

    pub(crate) fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
    }

    pub(crate) fn is_exit_requested(&self) -> bool {
        self.exit_requested.load(Ordering::Acquire)
    }

    fn post_coalesced(&self, flag: &AtomicBool, msg: WakeupMessage) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if !flag.swap(true, Ordering::AcqRel) {
            self.poster.post(msg);
        }
    }

    pub(crate) fn notify_snapshot(&self) {
        self.post_coalesced(&self.snapshot_dirty, WakeupMessage::Snapshot);
    }

    pub(crate) fn notify_inventory(&self) {
        self.post_coalesced(&self.inventory_dirty, WakeupMessage::Inventory);
    }

    pub(crate) fn notify_autostart(&self, status: AutostartStatus) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = self.mailbox.lock() {
            guard.latest_autostart = Some(status);
        }
        self.post_coalesced(&self.autostart_dirty, WakeupMessage::Autostart);
    }

    pub(crate) fn show_tray_notice(&self, title: &str, body: &str) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = self.mailbox.lock() {
            if guard.tray_notices.len() >= MAX_QUEUED_TRAY_NOTICES {
                guard.tray_notices.pop_front();
            }
            guard
                .tray_notices
                .push_back((title.to_owned(), body.to_owned()));
        }
        self.post_coalesced(&self.notice_dirty, WakeupMessage::TrayNotice);
    }

    pub(crate) fn reveal_compact_view(&self) {
        self.post_coalesced(&self.reveal_dirty, WakeupMessage::Reveal);
    }

    pub(crate) fn request_exit(&self) {
        self.post_coalesced(&self.exit_requested, WakeupMessage::Exit);
    }

    pub(crate) fn cleanup_tray_best_effort(&self) {
        self.poster.cleanup_tray_best_effort();
    }

    fn take_autostart(&self) -> Option<AutostartStatus> {
        self.mailbox.lock().ok()?.latest_autostart.take()
    }

    fn drain_notices(&self) -> Vec<(String, String)> {
        match self.mailbox.lock() {
            Ok(mut guard) => guard.tray_notices.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// Geometry and DPI metadata reported after window initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub placement: PixelRect,
    pub dpi: u32,
}

/// Action returned by [`HostController::handle_wakeup`] for the backend to execute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeupAction {
    pub redraw: bool,
    pub detail_redraw: bool,
    pub reveal: bool,
    pub exit: bool,
}

/// Result of `WM_NCHITTEST` classification on the **Compact View** window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactWindowHitTest {
    Client,
    Caption,
}

#[derive(Clone, Copy, Debug)]
struct DragSession {
    start_rect_px: PixelRect,
    last_snapped_anchor: EdgeAnchor,
}

#[derive(Clone, Debug, PartialEq)]
struct DetailViewState {
    selected_category: DetailCategory,
    scroll_offset_dip: f32,
    scene: DetailScene,
    rect_px: PixelRect,
    dpi: u32,
}

/// Single-threaded UI state controller owned by the host message loop.
pub struct HostController {
    config: AppConfig,
    autostart: AutostartStatus,
    compact_visible: bool,
    dirty_while_hidden: bool,
    surface_dirty_while_hidden: bool,
    system_is_light: bool,
    effective_click_through: bool,
    reveal_highlight: RevealHighlight,
    current_rect_px: PixelRect,
    current_dpi: u32,
    is_fallback: bool,
    drag_session: Option<DragSession>,
    pending_size_sync_after_drag: bool,
    latest_snapshot: Option<MetricSnapshot>,
    latest_inventory: InventoryState,
    displayed_inventory: Option<HardwareInventory>,
    tray_state: TrayState,
    render_pause: RenderPauseState,
    device_recovery: DeviceRecoveryTracker,
    ready_notices: Vec<TrayNotice>,
    end_session_handled: bool,
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    on_event: Box<dyn FnMut(UiEvent) + 'static>,
    shared: Arc<WakeupShared>,
    scene: CompactScene,
    detail_view: Option<DetailViewState>,
    fatal_error: Option<UiError>,
}

impl HostController {
    fn new(
        config: AppConfig,
        autostart: AutostartStatus,
        system_is_light: bool,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_event: Box<dyn FnMut(UiEvent) + 'static>,
        shared: Arc<WakeupShared>,
    ) -> Self {
        let latest_snapshot = snapshot_slot.read_latest();
        let latest_inventory = inventory_slot.read_latest();
        let displayed_inventory = next_displayed_inventory(None, &latest_inventory);
        let mut tray_state = TrayState::new();
        tray_state.mark_startup_ready();
        let effective_click_through =
            effective_click_through(config.click_through, tray_state.is_present());
        let resolved_theme = resolve_theme(config.theme, system_is_light);
        let scene = CompactScene::from_state(
            &config,
            latest_snapshot.as_ref(),
            resolved_theme,
            effective_click_through,
            0.0,
        );
        let is_fallback = config.display_anchor.is_none();

        Self {
            config,
            autostart,
            compact_visible: true,
            dirty_while_hidden: false,
            surface_dirty_while_hidden: false,
            system_is_light,
            effective_click_through,
            reveal_highlight: RevealHighlight::new(),
            current_rect_px: PixelRect {
                x: 0,
                y: 0,
                width: dip_to_px(scene.width_dip, 96).max(1),
                height: dip_to_px(scene.height_dip, 96).max(1),
            },
            current_dpi: 96,
            is_fallback,
            drag_session: None,
            pending_size_sync_after_drag: false,
            latest_snapshot,
            latest_inventory,
            displayed_inventory,
            tray_state,
            render_pause: RenderPauseState::new(),
            device_recovery: DeviceRecoveryTracker::new(),
            ready_notices: Vec::new(),
            end_session_handled: false,
            snapshot_slot,
            inventory_slot,
            on_event,
            shared,
            scene,
            detail_view: None,
            fatal_error: None,
        }
    }

    pub fn scene(&self) -> &CompactScene {
        &self.scene
    }

    /// Returns whether the **Detail View** floating window is currently open (`Some`).
    pub fn is_detail_open(&self) -> bool {
        self.detail_view.is_some()
    }

    /// Returns the active **Detail View** render scene when open (`None` when closed).
    pub fn detail_scene(&self) -> Option<&DetailScene> {
        self.detail_view.as_ref().map(|d| &d.scene)
    }

    /// Returns the active **Detail Category** when **Detail View** is open (`None` when closed).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn detail_selected_category(&self) -> Option<DetailCategory> {
        self.detail_view.as_ref().map(|d| d.selected_category)
    }

    /// Returns the active right-pane vertical scroll offset in DIPs when **Detail View** is open
    /// (`None` when closed).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn detail_scroll_offset_dip(&self) -> Option<f32> {
        self.detail_view.as_ref().map(|d| d.scroll_offset_dip)
    }

    /// Returns the tracked **Detail View** physical rectangle when open.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn detail_rect_px(&self) -> Option<PixelRect> {
        self.detail_view.as_ref().map(|d| d.rect_px)
    }

    /// Returns the tracked **Detail View** monitor DPI when open.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn detail_dpi(&self) -> Option<u32> {
        self.detail_view.as_ref().map(|d| d.dpi)
    }

    /// Classifies a client-area DIP point inside the **Detail View** window.
    pub fn detail_hit_test(&self, x_dip: f32, y_dip: f32) -> DetailHitZone {
        match &self.detail_view {
            Some(detail) => detail.scene.layout.hit_test(x_dip, y_dip),
            None => detail_hit_test(x_dip, y_dip),
        }
    }

    /// Classifies a client-area DIP point for **Detail View** `WM_NCHITTEST`.
    ///
    /// Always independent of **Compact View**'s `locked` and **Click-Through** settings.
    #[cfg_attr(not(any(windows, feature = "test-support")), allow(dead_code))]
    pub fn detail_window_hit_test(&self, x_dip: f32, y_dip: f32) -> DetailWindowHitTest {
        self.detail_hit_test(x_dip, y_dip).window_hit_test()
    }

    fn detail_can_copy(&self) -> bool {
        self.detail_view
            .as_ref()
            .is_some_and(|d| d.scene.layout.copy_button.enabled)
    }

    fn detail_can_refresh(&self) -> bool {
        self.detail_view
            .as_ref()
            .is_some_and(|d| d.scene.layout.refresh_button.enabled)
    }

    fn update_inventory_state(&mut self, next_inventory: InventoryState) -> bool {
        if next_inventory == self.latest_inventory {
            return false;
        }
        self.displayed_inventory =
            next_displayed_inventory(self.displayed_inventory.take(), &next_inventory);
        self.latest_inventory = next_inventory;
        true
    }

    fn sync_detail_theme_if_open(&mut self) -> bool {
        let resolved_theme = resolve_theme(self.config.theme, self.system_is_light);
        let Some(detail) = self.detail_view.as_mut() else {
            return false;
        };
        if detail.scene.theme == resolved_theme {
            return false;
        }
        detail.scene.theme = resolved_theme;
        !self.render_pause.is_paused()
    }

    /// Rebuilds the open **Detail View** scene from `latest_inventory`, retained
    /// `displayed_inventory`, `selected_category`, `scroll_offset_dip` (clamped into the new
    /// `0.0..=max_scroll_dip`), and the resolved theme. Returns `true` only when the visible scene
    /// changed and **Render Pause** is not active.
    fn rebuild_detail_scene(&mut self) -> bool {
        let resolved_theme = resolve_theme(self.config.theme, self.system_is_light);
        let Some(detail) = self.detail_view.as_mut() else {
            return false;
        };
        let next_scene = DetailScene::from_state_with_scroll(
            resolved_theme,
            &self.latest_inventory,
            self.displayed_inventory.as_ref(),
            detail.selected_category,
            detail.scroll_offset_dip,
        );
        detail.scroll_offset_dip = next_scene.layout.scroll_offset_dip;
        if next_scene == detail.scene {
            return false;
        }
        detail.scene = next_scene;
        !self.render_pause.is_paused()
    }

    /// Switches the active **Detail Category** when **Detail View** is open and resets the right
    /// pane scroll offset to `0.0`.
    ///
    /// Returns `true` only when the category actually changed and **Render Pause** is inactive.
    fn select_detail_category(&mut self, category: DetailCategory) -> bool {
        let Some(detail) = self.detail_view.as_mut() else {
            return false;
        };
        if detail.selected_category == category {
            return false;
        }
        detail.selected_category = category;
        detail.scroll_offset_dip = 0.0;
        self.rebuild_detail_scene()
    }

    /// Adjusts the open **Detail View** right-pane scroll offset by `delta_dip`, clamping strictly
    /// within `0.0..=max_scroll_dip`.
    ///
    /// Returns `true` only when the clamped offset actually changed and **Render Pause** is
    /// inactive (so boundary hits and paused updates skip redundant redraws).
    fn scroll_detail_by(&mut self, delta_dip: f32) -> bool {
        if !delta_dip.is_finite() || delta_dip == 0.0 {
            return false;
        }
        let Some(detail) = self.detail_view.as_mut() else {
            return false;
        };
        let next_offset = clamp_scroll_offset(
            detail.scroll_offset_dip + delta_dip,
            detail.scene.layout.max_scroll_dip,
        );
        if (next_offset - detail.scroll_offset_dip).abs() <= f32::EPSILON {
            return false;
        }
        detail.scroll_offset_dip = next_offset;
        self.rebuild_detail_scene()
    }

    /// Returns whether the system tray icon is currently present.
    pub fn tray_present(&self) -> bool {
        self.tray_state.is_present()
    }

    /// Returns the effective **Click-Through** state (`config.click_through && tray_present`).
    pub fn effective_click_through(&self) -> bool {
        self.effective_click_through
    }

    #[allow(dead_code)]
    pub fn compact_visible(&self) -> bool {
        self.compact_visible
    }

    pub fn is_render_paused(&self) -> bool {
        self.render_pause.is_paused()
    }

    #[allow(dead_code)]
    pub fn autostart(&self) -> AutostartStatus {
        self.autostart
    }

    #[allow(dead_code)]
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    #[allow(dead_code)]
    pub fn current_rect_px(&self) -> PixelRect {
        self.current_rect_px
    }

    #[allow(dead_code)]
    pub fn current_dpi(&self) -> u32 {
        self.current_dpi
    }

    #[allow(dead_code)]
    pub fn is_fallback_placement(&self) -> bool {
        self.is_fallback
    }

    fn set_placement_state(&mut self, rect_px: PixelRect, dpi: u32, is_fallback: bool) {
        self.current_rect_px = rect_px;
        self.current_dpi = dpi.max(1);
        self.is_fallback = is_fallback;
    }

    fn is_dragging(&self) -> bool {
        self.drag_session.is_some()
    }

    /// Classifies a client-area DIP point for `WM_NCHITTEST`.
    ///
    /// - When `config.locked` is `true`, always returns [`CompactWindowHitTest::Client`] so
    ///   dragging is disabled while `详细 ↗` clicks and right-click menus keep working.
    /// - Otherwise, `CardBody` returns [`CompactWindowHitTest::Caption`] and `DetailButton`
    ///   returns [`CompactWindowHitTest::Client`].
    pub fn compact_hit_test(&self, x_dip: f32, y_dip: f32) -> CompactWindowHitTest {
        if self.config.locked {
            return CompactWindowHitTest::Client;
        }
        match self.scene.layout.hit_test(x_dip, y_dip) {
            CompactHitZone::CardBody => CompactWindowHitTest::Caption,
            CompactHitZone::DetailButton | CompactHitZone::Outside => CompactWindowHitTest::Client,
        }
    }

    fn handle_enter_size_move(&mut self, rect_px: PixelRect) {
        self.current_rect_px = rect_px;
        if self.config.locked {
            self.drag_session = None;
            return;
        }
        self.drag_session = Some(DragSession {
            start_rect_px: rect_px,
            last_snapped_anchor: EdgeAnchor::None,
        });
    }

    fn handle_moving(
        &mut self,
        monitors: &[MonitorDescriptor],
        candidate_rect_px: PixelRect,
        alt_pressed: bool,
    ) -> SnapResult {
        if self.config.locked {
            return SnapResult {
                rect_px: self.current_rect_px,
                anchor: EdgeAnchor::None,
                monitor_index: 0,
            };
        }
        let start_rect = self.current_rect_px;
        let snap = snap_drag_rect(monitors, candidate_rect_px, alt_pressed);
        self.current_rect_px = snap.rect_px;
        let session = self.drag_session.get_or_insert(DragSession {
            start_rect_px: start_rect,
            last_snapped_anchor: EdgeAnchor::None,
        });
        session.last_snapped_anchor = snap.anchor;
        snap
    }

    /// Finalizes a user drag (`WM_EXITSIZEMOVE`).
    ///
    /// Emits **exactly one** `UiEvent::ConfigChanged` when unlocked and the window actually moved
    /// (including when dragging out of **Fallback Placement**, which overwrites the saved anchor).
    fn handle_exit_size_move(
        &mut self,
        monitors: &[MonitorDescriptor],
        final_rect_px: PixelRect,
    ) -> bool {
        let session = self.drag_session.take();
        self.current_rect_px = final_rect_px;
        if self.config.locked {
            return false;
        }
        let Some(session) = session else {
            return false;
        };
        let moved = final_rect_px.x != session.start_rect_px.x
            || final_rect_px.y != session.start_rect_px.y;
        if !moved {
            return false;
        }

        let Some(new_anchor) =
            anchor_from_rect(monitors, final_rect_px, session.last_snapped_anchor)
        else {
            return false;
        };
        if let Some(mon) = monitors.iter().find(|m| {
            m.device_path
                .eq_ignore_ascii_case(&new_anchor.monitor_device_path)
        }) {
            self.current_dpi = mon.dpi.max(1);
        }
        self.config.display_anchor = Some(new_anchor);
        self.is_fallback = false;
        let updated = self.config.clone();
        self.emit_event(UiEvent::ConfigChanged(updated));
        true
    }

    pub fn menu_state(&self) -> MenuState<'_> {
        let (available_gpus, available_nics) = match &self.latest_snapshot {
            Some(snapshot) => (
                snapshot.available_gpus.as_slice(),
                snapshot.available_nics.as_slice(),
            ),
            None => (&[][..], &[][..]),
        };
        MenuState {
            config: self.config.clone(),
            autostart: self.autostart,
            compact_visible: self.compact_visible,
            available_gpus,
            available_nics,
        }
    }

    pub fn set_fatal_error(&mut self, err: UiError) {
        self.fatal_error = Some(err);
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn has_fatal_error(&self) -> bool {
        self.fatal_error.is_some()
    }

    fn take_fatal_error(&mut self) -> Option<UiError> {
        self.fatal_error.take()
    }

    fn drain_ready_notices(&mut self) -> Vec<TrayNotice> {
        std::mem::take(&mut self.ready_notices)
    }

    /// Rebuilds the rendered scene from current controller state.
    ///
    /// Returns `true` only when the visible scene actually changed.
    fn rebuild_scene(&mut self) -> bool {
        let resolved_theme = resolve_theme(self.config.theme, self.system_is_light);
        let next_scene = CompactScene::from_state(
            &self.config,
            self.latest_snapshot.as_ref(),
            resolved_theme,
            self.effective_click_through,
            self.reveal_highlight.alpha(),
        );
        if next_scene == self.scene {
            return false;
        }
        self.scene = next_scene;
        true
    }

    fn flush_dirty_scene_for_show(&mut self) -> bool {
        let surface_dirty = std::mem::take(&mut self.surface_dirty_while_hidden);
        let logical_dirty = std::mem::take(&mut self.dirty_while_hidden);
        if !surface_dirty && !logical_dirty {
            return false;
        }
        let scene_changed = self.rebuild_scene();
        surface_dirty || scene_changed
    }

    /// Updates the observed OS light-theme preference.
    ///
    /// Always tracks the latest OS preference so switching back to [`ThemeMode::System`]
    /// immediately uses the up-to-date value. Returns `true` only when the visible
    /// **Compact View** scene actually changed and requires an immediate redraw.
    pub fn set_system_is_light(&mut self, system_is_light: bool) -> bool {
        if self.system_is_light == system_is_light {
            return false;
        }
        self.system_is_light = system_is_light;
        if self.config.theme != ThemeMode::System {
            return false;
        }
        if !self.compact_visible {
            self.dirty_while_hidden = true;
            return false;
        }
        if self.render_pause.is_paused() {
            return false;
        }
        self.rebuild_scene()
    }

    /// Applies an updated [`AppConfig`] and rebuilds the scene when visible.
    /// Returns `true` only when an immediate redraw is required.
    pub fn apply_config(&mut self, config: AppConfig) -> bool {
        self.effective_click_through =
            effective_click_through(config.click_through, self.tray_state.is_present());
        self.config = config;
        if !self.compact_visible {
            self.dirty_while_hidden = true;
            return false;
        }
        if self.render_pause.is_paused() {
            return false;
        }
        self.rebuild_scene()
    }

    /// Recomputes effective **Click-Through** after tray presence changes (**Click-Through Suspension**).
    ///
    /// Never mutates persisted `config.click_through` and never emits `UiEvent::ConfigChanged`.
    /// Returns `(Some(next_effective), needs_redraw)` when effective **Click-Through** changed.
    fn sync_click_through_for_tray_presence(&mut self) -> (Option<bool>, bool) {
        let next = effective_click_through(self.config.click_through, self.tray_state.is_present());
        if next == self.effective_click_through {
            return (None, false);
        }
        self.effective_click_through = next;
        if !self.compact_visible {
            self.dirty_while_hidden = true;
            return (Some(next), false);
        }
        if self.render_pause.is_paused() {
            return (Some(next), false);
        }
        (Some(next), self.rebuild_scene())
    }

    /// Handles a left-click inside the **Compact View** client area (in logical DIPs).
    ///
    /// Returns `true` when the click hit the `详细 ↗` button. Production and lifecycle callers
    /// should use [`dispatch_compact_click`] so hitting `详细 ↗` opens or focuses **Detail View**.
    pub fn handle_compact_click(&mut self, x_dip: f32, y_dip: f32) -> bool {
        matches!(
            self.scene.layout.hit_test(x_dip, y_dip),
            CompactHitZone::DetailButton
        )
    }

    fn emit_event(&mut self, event: UiEvent) {
        (self.on_event)(event);
    }

    fn handle_taskbar_created(&mut self, immediate_add_succeeded: bool) -> TrayTransition {
        self.tray_state.on_taskbar_created(immediate_add_succeeded)
    }

    fn handle_tray_retry_tick(&mut self, add_succeeded: bool) -> TrayTransition {
        self.tray_state.on_retry_timer_tick(add_succeeded)
    }

    fn tray_retry_timer_active(&self) -> bool {
        self.tray_state.retry_timer_active()
    }

    fn handle_end_session(&mut self) {
        self.shared.mark_closed();
        if !self.end_session_handled {
            self.end_session_handled = true;
            self.emit_event(UiEvent::ExitRequested);
        }
        self.on_exit();
    }

    fn handle_reveal_highlight_tick(&mut self) -> RevealHighlightTransition {
        self.reveal_highlight.on_tick()
    }

    fn cancel_reveal_highlight(&mut self) -> RevealHighlightTransition {
        let transition = self.reveal_highlight.cancel();
        if transition.alpha_changed {
            self.dirty_while_hidden = true;
        }
        transition
    }

    fn on_exit(&mut self) {
        self.ready_notices.clear();
        let _ = self.reveal_highlight.cancel();
        self.tray_state.on_exit();
    }

    /// Processes a single coalesced wakeup on the UI thread.
    ///
    /// Dirty flags are cleared *before* polling slots so concurrent updates from
    /// background threads can never be lost. Identical snapshots, hidden-category changes,
    /// and updates arriving while **Compact View** is hidden skip redraw cleanly.
    pub fn handle_wakeup(&mut self, msg: WakeupMessage) -> WakeupAction {
        match msg {
            WakeupMessage::Snapshot => {
                self.shared.snapshot_dirty.swap(false, Ordering::AcqRel);
                if self.render_pause.is_paused() {
                    return WakeupAction::default();
                }
                let next_snapshot = self.snapshot_slot.read_latest();
                if next_snapshot == self.latest_snapshot {
                    return WakeupAction::default();
                }
                self.latest_snapshot = next_snapshot;
                if !self.compact_visible {
                    self.dirty_while_hidden = true;
                    return WakeupAction::default();
                }
                let redraw = self.rebuild_scene();
                WakeupAction {
                    redraw,
                    detail_redraw: false,
                    reveal: false,
                    exit: false,
                }
            }
            WakeupMessage::Inventory => {
                self.shared.inventory_dirty.swap(false, Ordering::AcqRel);
                let next_inventory = self.inventory_slot.read_latest();
                if !self.update_inventory_state(next_inventory) {
                    return WakeupAction::default();
                }
                let detail_redraw = self.rebuild_detail_scene();
                WakeupAction {
                    redraw: false,
                    detail_redraw,
                    reveal: false,
                    exit: false,
                }
            }
            WakeupMessage::Autostart => {
                self.shared.autostart_dirty.swap(false, Ordering::AcqRel);
                if let Some(status) = self.shared.take_autostart() {
                    self.autostart = status;
                }
                WakeupAction::default()
            }
            WakeupMessage::TrayNotice => {
                self.shared.notice_dirty.swap(false, Ordering::AcqRel);
                for (title, body) in self.shared.drain_notices() {
                    if let Some(ready) = self.tray_state.enqueue_notice(TrayNotice { title, body })
                    {
                        self.ready_notices.push(ready);
                    }
                }
                WakeupAction::default()
            }
            WakeupMessage::Reveal => {
                self.shared.reveal_dirty.swap(false, Ordering::AcqRel);
                let surface_dirty = if !self.compact_visible {
                    self.compact_visible = true;
                    self.dirty_while_hidden = false;
                    std::mem::take(&mut self.surface_dirty_while_hidden)
                } else {
                    false
                };
                let _ = self.reveal_highlight.start();
                let redraw = if self.render_pause.is_paused() {
                    if surface_dirty {
                        self.surface_dirty_while_hidden = true;
                    }
                    false
                } else {
                    self.rebuild_scene() || surface_dirty
                };
                WakeupAction {
                    redraw,
                    detail_redraw: false,
                    reveal: true,
                    exit: false,
                }
            }
            WakeupMessage::Exit => WakeupAction {
                redraw: false,
                detail_redraw: false,
                reveal: false,
                exit: true,
            },
        }
    }
}

/// Platform host backend abstraction implemented by Win32 in production and fakes in tests.
pub trait HostBackend {
    fn init_windows(&mut self, config: &AppConfig) -> Result<WindowInfo, UiError>;
    fn init_renderer(&mut self, window: &WindowInfo) -> Result<(), UiError>;
    /// Drops and recreates the Direct2D/DXGI/DirectComposition renderer on the existing window
    /// after a recoverable device loss (`D2DERR_RECREATE_TARGET`, `DXGI_ERROR_DEVICE_REMOVED`,
    /// `DXGI_ERROR_DEVICE_RESET`).
    fn recreate_renderer(&mut self) -> Result<(), UiError> {
        Ok(())
    }
    fn init_tray(&mut self) -> Result<(), UiError> {
        Ok(())
    }
    fn try_add_tray_icon(&mut self) -> Result<(), UiError> {
        Ok(())
    }
    fn show_tray_balloon(&mut self, _notice: &TrayNotice) {}
    fn start_tray_retry_timer(&mut self, _interval_ms: u32) {}
    fn stop_tray_retry_timer(&mut self) {}
    fn apply_window_layer(&mut self, _layer: WindowLayer) {}
    fn apply_click_through(&mut self, _enabled: bool) {}
    fn start_reveal_highlight_timer(&mut self, _interval_ms: u32) {}
    fn stop_reveal_highlight_timer(&mut self) {}
    fn sync_window_size(&mut self, _width_dip: f32, _height_dip: f32) -> Result<(), RenderError> {
        Ok(())
    }
    /// Refreshes and returns the active monitor topology.
    ///
    /// Returns an empty list for headless backends that do not model multi-monitor geometry.
    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        Vec::new()
    }
    /// Returns the most recently cached monitor topology for hot-path `WM_MOVING` snapping.
    fn cached_monitors(&mut self) -> Vec<MonitorDescriptor> {
        self.enumerate_monitors()
    }
    /// Moves and resizes the **Compact View** window to `rect` and synchronizes swap-chain `dpi`.
    fn apply_window_placement(&mut self, _rect: PixelRect, _dpi: u32) -> Result<(), RenderError> {
        Ok(())
    }
    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError>;
    fn show_compact_no_activate(&mut self);
    fn hide_compact(&mut self) {}
    /// Opens a fresh **Detail View** floating window (hidden until first frame renders) and
    /// initializes its per-window renderer bound to the shared GPU devices.
    ///
    /// Returns [`RenderError::DeviceLost`] when the shared GPU device was lost before opening so
    /// the host can run unified device-lost recovery and retry cleanly.
    fn open_detail_window(&mut self, _rect: PixelRect, _dpi: u32) -> Result<(), RenderError> {
        Ok(())
    }
    /// Restores (if minimized), shows, and attempts a single `SetForegroundWindow` focus on the
    /// open **Detail View** window without using `AttachThreadInput`.
    fn focus_detail_window(&mut self) {}
    /// Renders one frame of the open **Detail View** window.
    fn render_detail(&mut self, _scene: &DetailScene) -> Result<(), RenderError> {
        Ok(())
    }
    /// Applies a `WM_DPICHANGED` placement/DPI update to the open **Detail View** window and
    /// resizes its per-window swap chain.
    fn apply_detail_placement(&mut self, _rect: PixelRect, _dpi: u32) -> Result<(), RenderError> {
        Ok(())
    }
    /// Immediately drops the **Detail View** per-window renderer (flushing DComp) and destroys
    /// its `HWND`, keeping shared GPU devices alive.
    fn close_detail_window(&mut self) {}
    fn system_is_light_theme(&self) -> bool;
    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster>;
    fn run_event_loop(&mut self, controller: &mut HostController);
    /// Extension hook invoked on `TaskbarCreated` so #45 can recheck desktop-layer pinning.
    fn on_taskbar_created_recheck(&mut self) {}
    /// Extension hook invoked when tray presence changes so #47 can manage **Click-Through Suspension**.
    fn on_tray_presence_changed(&mut self, _present: bool) {}
    fn destroy_tray(&mut self) {}
    fn destroy_renderer(&mut self);
    fn destroy_desktop_layer(&mut self) {}
    fn destroy_windows(&mut self);
}

fn run_with_device_recovery<B, F>(
    backend: &mut B,
    controller: &mut HostController,
    mut op: F,
) -> Result<(), UiError>
where
    B: HostBackend + ?Sized,
    F: FnMut(&mut B, &mut HostController, bool) -> Result<(), RenderError>,
{
    match op(backend, controller, false) {
        Ok(()) => {
            controller.device_recovery.record_success();
            return Ok(());
        }
        Err(RenderError::Fatal(err)) => return Err(err),
        Err(RenderError::DeviceLost(reason)) => {
            log::warn!("Direct2D/DXGI device lost ({reason}); starting silent recovery");
        }
    }

    loop {
        match backend.recreate_renderer() {
            Ok(()) => match op(backend, controller, true) {
                Ok(()) => {
                    controller.device_recovery.record_success();
                    log::info!("Direct2D/DXGI device recovered cleanly");
                    return Ok(());
                }
                Err(RenderError::Fatal(err)) => return Err(err),
                Err(RenderError::DeviceLost(reason)) => {
                    let exhausted = controller.device_recovery.record_failure();
                    log::warn!(
                        "Direct2D/DXGI retry render lost device again ({reason}); consecutive failures = {}/{}",
                        controller.device_recovery.consecutive_failures(),
                        DeviceRecoveryTracker::MAX_CONSECUTIVE_FAILURES
                    );
                    if exhausted {
                        return Err(UiError::DeviceLostExhausted);
                    }
                }
            },
            Err(recreate_err) => {
                let exhausted = controller.device_recovery.record_failure();
                log::warn!(
                    "Direct2D/DXGI renderer recreate failed ({recreate_err}); consecutive failures = {}/{}",
                    controller.device_recovery.consecutive_failures(),
                    DeviceRecoveryTracker::MAX_CONSECUTIVE_FAILURES
                );
                if exhausted {
                    return Err(UiError::DeviceLostExhausted);
                }
            }
        }
    }
}

fn sync_placement_for_scene_size<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> Result<(), RenderError> {
    let width_dip = controller.scene().width_dip;
    let height_dip = controller.scene().height_dip;
    let expected_w = dip_to_px(width_dip, controller.current_dpi).max(1);
    let expected_h = dip_to_px(height_dip, controller.current_dpi).max(1);

    if controller.is_dragging() {
        if expected_w != controller.current_rect_px.width
            || expected_h != controller.current_rect_px.height
        {
            controller.pending_size_sync_after_drag = true;
        }
        return Ok(());
    }

    let monitors = backend.cached_monitors();
    if monitors.is_empty() {
        return backend.sync_window_size(width_dip, height_dip);
    }

    if expected_w == controller.current_rect_px.width
        && expected_h == controller.current_rect_px.height
    {
        return Ok(());
    }

    let resolved = resize_preserving_anchor(
        &monitors,
        controller.current_rect_px,
        controller.config.display_anchor.as_ref(),
        controller.is_fallback,
        (width_dip, height_dip),
    );
    controller.set_placement_state(resolved.rect_px, resolved.dpi, resolved.is_fallback);
    backend.apply_window_placement(resolved.rect_px, resolved.dpi)
}

/// Restores **Compact View** after a unified device-lost recovery initiated by **Detail View**
/// (deferring repaint via `surface_dirty_while_hidden` while hidden or paused so neither view
/// is left blank).
fn rerender_compact_after_recovery<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> Result<(), RenderError> {
    if !controller.compact_visible || controller.is_render_paused() {
        controller.surface_dirty_while_hidden = true;
        return Ok(());
    }
    sync_placement_for_scene_size(backend, controller)?;
    backend.render_frame(controller.scene())
}

/// Restores open **Detail View** after a unified device-lost recovery initiated by **Compact View**
/// (skipping draw while in **Render Pause**, since resume repaints unconditionally).
fn rerender_detail_after_recovery<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> Result<(), RenderError> {
    if !controller.is_detail_open() || controller.is_render_paused() {
        return Ok(());
    }
    let Some(scene) = controller.detail_scene() else {
        return Ok(());
    };
    backend.render_detail(scene)
}

/// Renders **Compact View** through unified device-lost recovery.
///
/// Returns `(fatal_error, detail_rendered_during_recovery)` so callers that also plan to repaint
/// **Detail View** (e.g. theme switch or unpause) avoid redundant double-renders after recovery.
fn render_current_scene_with_status<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> (bool, bool) {
    if controller.end_session_handled {
        return (false, false);
    }
    let mut detail_rendered_on_recovery = false;
    let result = run_with_device_recovery(backend, controller, |backend, controller, recovered| {
        detail_rendered_on_recovery = false;
        sync_placement_for_scene_size(backend, controller)?;
        backend.render_frame(controller.scene())?;
        if recovered && controller.is_detail_open() && !controller.is_render_paused() {
            rerender_detail_after_recovery(backend, controller)?;
            detail_rendered_on_recovery = true;
        }
        Ok(())
    });
    if let Err(err) = result {
        controller.set_fatal_error(err);
        return (true, false);
    }
    (false, detail_rendered_on_recovery)
}

fn render_current_scene<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    render_current_scene_with_status(backend, controller).0
}

fn render_current_detail_scene<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    if controller.end_session_handled || !controller.is_detail_open() {
        return false;
    }
    let result = run_with_device_recovery(backend, controller, |backend, controller, recovered| {
        let Some(scene) = controller.detail_scene() else {
            return Ok(());
        };
        backend.render_detail(scene)?;
        if recovered {
            rerender_compact_after_recovery(backend, controller)?;
        }
        Ok(())
    });
    if let Err(err) = result {
        controller.set_fatal_error(err);
        return true;
    }
    false
}

fn open_or_focus_detail_view<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    if controller.end_session_handled {
        return false;
    }
    if controller.detail_view.is_some() {
        backend.focus_detail_window();
        return false;
    }

    let monitors = backend.enumerate_monitors();
    let (rect_px, dpi) = resolve_detail_placement(
        &monitors,
        controller.current_rect_px,
        controller.compact_visible,
    );
    let theme = resolve_theme(controller.config.theme, controller.system_is_light);
    let selected_category = DetailCategory::Cpu;
    let scene = DetailScene::from_state_with_scroll(
        theme,
        &controller.latest_inventory,
        controller.displayed_inventory.as_ref(),
        selected_category,
        0.0,
    );

    let mut window_opened = false;
    let mut any_recovered = false;
    let result = run_with_device_recovery(backend, controller, |backend, controller, recovered| {
        if recovered {
            any_recovered = true;
        }
        if !window_opened {
            backend.open_detail_window(rect_px, dpi)?;
            window_opened = true;
            controller.detail_view = Some(DetailViewState {
                selected_category,
                scroll_offset_dip: 0.0,
                scene: scene.clone(),
                rect_px,
                dpi,
            });
        }
        if !controller.is_render_paused()
            && let Some(active_scene) = controller.detail_scene()
        {
            backend.render_detail(active_scene)?;
        }
        if recovered {
            rerender_compact_after_recovery(backend, controller)?;
        }
        Ok(())
    });

    match result {
        Ok(()) => {
            backend.focus_detail_window();
            controller.emit_event(UiEvent::RequestVolumeRefresh);
            false
        }
        Err(UiError::DeviceLostExhausted) => {
            if controller.detail_view.take().is_some() {
                backend.close_detail_window();
            }
            controller.set_fatal_error(UiError::DeviceLostExhausted);
            true
        }
        Err(err) => {
            if !window_opened {
                log::warn!("failed to open Detail View window: {err}");
                if any_recovered {
                    if !controller.compact_visible || controller.is_render_paused() {
                        controller.surface_dirty_while_hidden = true;
                    } else {
                        return render_current_scene(backend, controller);
                    }
                }
                false
            } else {
                if controller.detail_view.take().is_some() {
                    backend.close_detail_window();
                }
                controller.set_fatal_error(err);
                true
            }
        }
    }
}

/// Handles a left-click inside the **Compact View** client area (in logical DIPs).
///
/// Clicking `详细 ↗` opens **Detail View** (emitting `UiEvent::RequestVolumeRefresh` once) or
/// focuses the existing instance without emitting a duplicate refresh event.
pub fn dispatch_compact_click<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    x_dip: f32,
    y_dip: f32,
) -> bool {
    if !controller.handle_compact_click(x_dip, y_dip) {
        return false;
    }
    open_or_focus_detail_view(backend, controller)
}

/// Handles a left-click inside the **Detail View** client area (in logical DIPs).
pub fn dispatch_detail_left_click<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    x_dip: f32,
    y_dip: f32,
) -> bool {
    if !controller.is_detail_open() {
        return false;
    }
    match controller.detail_hit_test(x_dip, y_dip) {
        DetailHitZone::CloseButton => dispatch_detail_close(backend, controller),
        DetailHitZone::CopySummaryButton => {
            if controller.detail_can_copy() {
                controller.emit_event(UiEvent::CopyInventorySummary);
            }
            false
        }
        DetailHitZone::RefreshButton => {
            if controller.detail_can_refresh() {
                controller.emit_event(UiEvent::RequestInventoryRefresh);
            }
            false
        }
        DetailHitZone::NavItem(category) => {
            if controller.select_detail_category(category) {
                render_current_detail_scene(backend, controller)
            } else {
                false
            }
        }
        DetailHitZone::HeaderDrag | DetailHitZone::Body | DetailHitZone::Outside => false,
    }
}

/// Handles `WM_KEYDOWN` on the **Detail View** window (`Esc` closes immediately; `↑/↓` switches
/// the active **Detail Category**; `PageUp`/`PageDown` scrolls the right-pane detail viewport).
pub fn dispatch_detail_key_down<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    vkey: u16,
) -> bool {
    if !controller.is_detail_open() {
        return false;
    }
    match vkey {
        VK_ESCAPE_CODE => dispatch_detail_close(backend, controller),
        VK_UP_CODE => {
            let Some(current) = controller.detail_selected_category() else {
                return false;
            };
            if controller.select_detail_category(current.prev()) {
                render_current_detail_scene(backend, controller)
            } else {
                false
            }
        }
        VK_DOWN_CODE => {
            let Some(current) = controller.detail_selected_category() else {
                return false;
            };
            if controller.select_detail_category(current.next()) {
                render_current_detail_scene(backend, controller)
            } else {
                false
            }
        }
        VK_PRIOR_CODE => {
            let step = controller
                .detail_scene()
                .map(|s| scroll_page_step(s.layout.content_viewport_rect.height))
                .unwrap_or(0.0);
            if controller.scroll_detail_by(-step) {
                render_current_detail_scene(backend, controller)
            } else {
                false
            }
        }
        VK_NEXT_CODE => {
            let step = controller
                .detail_scene()
                .map(|s| scroll_page_step(s.layout.content_viewport_rect.height))
                .unwrap_or(0.0);
            if controller.scroll_detail_by(step) {
                render_current_detail_scene(backend, controller)
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Handles `WM_MOUSEWHEEL` on the **Detail View** window, scrolling the right-pane content
/// clamped to `0.0..=max_scroll_dip` and redrawing only when the clamped offset changes.
pub fn dispatch_detail_mouse_wheel<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    delta: i16,
) -> bool {
    if !controller.is_detail_open() {
        return false;
    }
    let delta_dip = scroll_delta_from_wheel(delta);
    if controller.scroll_detail_by(delta_dip) {
        render_current_detail_scene(backend, controller)
    } else {
        false
    }
}

/// Immediately closes the **Detail View** window and drops its per-window rendering resources.
///
/// Idempotent: calling when already closed is a safe no-op.
pub fn dispatch_detail_close<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    if controller.detail_view.take().is_none() {
        return false;
    }
    backend.close_detail_window();
    false
}

/// Handles `WM_DPICHANGED` on the **Detail View** window, preserving the drag-anchored
/// `suggested_rect_px` origin while recomputing exact `600×430 DIP` dimensions at `effective_dpi`
/// and rebuilding DPI-dependent swap-chain/D2D target resources.
pub fn dispatch_detail_dpi_changed<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    new_dpi: u32,
    suggested_rect_px: PixelRect,
) -> bool {
    if controller.end_session_handled {
        return false;
    }
    let effective_dpi = new_dpi.max(96);
    let rect_px = PixelRect {
        x: suggested_rect_px.x,
        y: suggested_rect_px.y,
        width: dip_to_px(DETAIL_WINDOW_WIDTH_DIP, effective_dpi).max(1),
        height: dip_to_px(DETAIL_WINDOW_HEIGHT_DIP, effective_dpi).max(1),
    };
    let Some(detail) = controller.detail_view.as_mut() else {
        return false;
    };
    detail.rect_px = rect_px;
    detail.dpi = effective_dpi;

    let result = run_with_device_recovery(backend, controller, |backend, controller, recovered| {
        backend.apply_detail_placement(rect_px, effective_dpi)?;
        if !controller.is_render_paused()
            && let Some(scene) = controller.detail_scene()
        {
            backend.render_detail(scene)?;
        }
        if recovered {
            rerender_compact_after_recovery(backend, controller)?;
        }
        Ok(())
    });
    if let Err(err) = result {
        controller.set_fatal_error(err);
        return true;
    }
    false
}

fn apply_resolved_placement<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    rect_px: PixelRect,
    dpi: u32,
    is_fallback: bool,
    force_redraw: bool,
) -> bool {
    if controller.end_session_handled {
        return false;
    }
    let prev_rect = controller.current_rect_px;
    let prev_dpi = controller.current_dpi;
    controller.set_placement_state(rect_px, dpi, is_fallback);

    let needs_redraw = force_redraw
        || prev_rect.width != rect_px.width
        || prev_rect.height != rect_px.height
        || prev_dpi != dpi;

    let result = run_with_device_recovery(backend, controller, |backend, controller, recovered| {
        backend.apply_window_placement(rect_px, dpi)?;
        if needs_redraw || recovered {
            if !controller.compact_visible || controller.is_render_paused() {
                controller.surface_dirty_while_hidden = true;
            } else {
                backend.render_frame(controller.scene())?;
            }
        }
        if recovered {
            rerender_detail_after_recovery(backend, controller)?;
        }
        Ok(())
    });

    if let Err(err) = result {
        controller.set_fatal_error(err);
        return true;
    }
    false
}

fn reset_position_to_primary<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    let monitors = backend.enumerate_monitors();
    if monitors.is_empty() {
        controller.is_fallback = true;
        return false;
    }
    let resolved = resolve_placement(
        &monitors,
        None,
        (controller.scene().width_dip, controller.scene().height_dip),
    );
    apply_resolved_placement(
        backend,
        controller,
        resolved.rect_px,
        resolved.dpi,
        true,
        false,
    )
}

fn apply_compact_visibility<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    visible: bool,
) -> bool {
    if controller.compact_visible == visible {
        return false;
    }
    controller.compact_visible = visible;
    if !visible {
        let transition = controller.cancel_reveal_highlight();
        if transition.stop_timer {
            backend.stop_reveal_highlight_timer();
        }
        backend.hide_compact();
        return false;
    }
    if !controller.is_render_paused()
        && controller.flush_dirty_scene_for_show()
        && render_current_scene(backend, controller)
    {
        return true;
    }
    backend.show_compact_no_activate();
    false
}

fn apply_tray_transition<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    transition: TrayTransition,
) -> bool {
    if transition.start_retry_timer {
        backend.start_tray_retry_timer(TRAY_RETRY_INTERVAL_MS);
    }
    if transition.stop_retry_timer {
        backend.stop_tray_retry_timer();
    }
    if transition.retries_exhausted {
        log::warn!(
            "tray icon rebuild failed after {TRAY_RETRY_COUNT} retries; waiting for next TaskbarCreated"
        );
    }
    let mut needs_redraw = false;
    if transition.presence_changed {
        let (effective_change, scene_changed) = controller.sync_click_through_for_tray_presence();
        if let Some(enabled) = effective_change {
            backend.apply_click_through(enabled);
        }
        needs_redraw = scene_changed;
        backend.on_tray_presence_changed(controller.tray_present());
    }
    if let Some(notice) = transition.flush_notice {
        backend.show_tray_balloon(&notice);
    }
    needs_redraw && render_current_scene(backend, controller)
}

/// Executes one wakeup message against `controller` and `backend`.
///
/// Returns `true` when the message loop should exit (either due to [`WakeupMessage::Exit`]
/// or a fatal render error recorded on `controller`).
pub fn dispatch_wakeup<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    msg: WakeupMessage,
) -> bool {
    if controller.end_session_handled {
        return matches!(msg, WakeupMessage::Exit);
    }
    let action = controller.handle_wakeup(msg);
    for notice in controller.drain_ready_notices() {
        backend.show_tray_balloon(&notice);
    }
    if action.redraw && render_current_scene(backend, controller) {
        return true;
    }
    if action.detail_redraw && render_current_detail_scene(backend, controller) {
        return true;
    }
    if action.reveal {
        backend.show_compact_no_activate();
        backend.start_reveal_highlight_timer(REVEAL_HIGHLIGHT_TICK_MS);
    }
    action.exit
}

/// Handles one `150 ms` reveal-highlight blink timer tick (`timer::REVEAL_HIGHLIGHT`).
///
/// Updates `CompactScene::highlight_alpha`, repaints when visible, and stops the timer cleanly
/// once the 2-flash sequence settles back to `0.0` (guaranteeing zero idle frames).
pub fn dispatch_reveal_highlight_tick<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    let transition = controller.handle_reveal_highlight_tick();
    if transition.stop_timer {
        backend.stop_reveal_highlight_timer();
    }
    if !transition.alpha_changed || !controller.compact_visible() || controller.is_render_paused() {
        return false;
    }
    if controller.rebuild_scene() {
        return render_current_scene(backend, controller);
    }
    false
}

/// Executes a chosen context menu command against `controller` and `backend`.
///
/// Returns `true` only if a fatal render error occurred; `MenuCommand::Exit` emits
/// `UiEvent::ExitRequested` and returns `false` so teardown waits for `request_exit()`.
pub fn dispatch_menu_command<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    command: MenuCommand,
) -> bool {
    let prev_layer = controller.config().window_layer;
    let prev_effective_click_through = controller.effective_click_through();
    let is_exit = command == MenuCommand::Exit;
    let outcome = apply_menu_command(&controller.menu_state(), command);
    if let Some(new_config) = outcome.new_config {
        let next_layer = new_config.window_layer;
        let needs_redraw = controller.apply_config(new_config);
        let detail_needs_redraw = controller.sync_detail_theme_if_open();
        let next_effective_click_through = controller.effective_click_through();
        if next_layer != prev_layer {
            backend.apply_window_layer(next_layer);
        }
        if next_effective_click_through != prev_effective_click_through {
            backend.apply_click_through(next_effective_click_through);
        }
        let mut detail_already_rendered = false;
        if needs_redraw {
            let (fatal, detail_rendered) = render_current_scene_with_status(backend, controller);
            if fatal {
                return true;
            }
            detail_already_rendered = detail_rendered;
        }
        if detail_needs_redraw
            && !detail_already_rendered
            && render_current_detail_scene(backend, controller)
        {
            return true;
        }
    }
    if is_exit {
        let _ = dispatch_detail_close(backend, controller);
    }
    for event in outcome.events {
        controller.emit_event(event);
    }
    match outcome.local_action {
        MenuLocalAction::None => false,
        MenuLocalAction::SetCompactVisible(visible) => {
            apply_compact_visibility(backend, controller, visible)
        }
        MenuLocalAction::OpenDetailView => open_or_focus_detail_view(backend, controller),
        MenuLocalAction::ResetPositionToPrimary => reset_position_to_primary(backend, controller),
    }
}

/// Handles `WM_ENTERSIZEMOVE` on the **Compact View** window: refreshes monitor geometry and
/// records the drag start rectangle.
pub fn dispatch_enter_size_move<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    rect_px: PixelRect,
) {
    let _ = backend.enumerate_monitors();
    controller.handle_enter_size_move(rect_px);
}

/// Handles `WM_MOVING` on the **Compact View** window: snaps `candidate_rect_px` within `14 DIP`
/// unless `alt_pressed` is `true`, emitting zero `ConfigChanged` events.
pub fn dispatch_moving<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    candidate_rect_px: PixelRect,
    alt_pressed: bool,
) -> SnapResult {
    let monitors = backend.cached_monitors();
    controller.handle_moving(&monitors, candidate_rect_px, alt_pressed)
}

/// Handles `WM_EXITSIZEMOVE` on the **Compact View** window: computes the inverse `DisplayAnchor`,
/// overwrites `config.display_anchor` (even when dragging out of **Fallback Placement**), and emits
/// **exactly one** `UiEvent::ConfigChanged` if the window actually moved.
///
/// Any snapshot-driven size change deferred during the active drag is applied cleanly here at the
/// final dragged monitor/anchor.
pub fn dispatch_exit_size_move<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    final_rect_px: PixelRect,
) -> bool {
    let monitors = backend.cached_monitors();
    let moved = controller.handle_exit_size_move(&monitors, final_rect_px);
    if std::mem::take(&mut controller.pending_size_sync_after_drag)
        && !controller.end_session_handled
    {
        if controller.compact_visible && !controller.is_render_paused() {
            let _ = render_current_scene(backend, controller);
        } else {
            let res =
                run_with_device_recovery(backend, controller, |backend, controller, recovered| {
                    sync_placement_for_scene_size(backend, controller)?;
                    controller.surface_dirty_while_hidden = true;
                    if recovered {
                        rerender_detail_after_recovery(backend, controller)?;
                    }
                    Ok(())
                });
            if let Err(err) = res {
                controller.set_fatal_error(err);
            }
        }
    }
    moved
}

/// Handles `WM_DPICHANGED` on the **Compact View** window.
///
/// - During an active user drag, preserves the cursor-anchored `suggested_rect_px` origin while
///   scaling dimensions to `new_dpi` and resizing the swap chain.
/// - Outside a drag, re-enumerates monitors and re-resolves against the saved `DisplayAnchor`
///   without mutating it.
pub fn dispatch_dpi_changed<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    new_dpi: u32,
    suggested_rect_px: PixelRect,
) -> bool {
    let monitors = backend.enumerate_monitors();
    let width_dip = controller.scene().width_dip;
    let height_dip = controller.scene().height_dip;

    if controller.is_dragging() {
        let effective_dpi = new_dpi.max(96);
        let rect = PixelRect {
            x: suggested_rect_px.x,
            y: suggested_rect_px.y,
            width: dip_to_px(width_dip, effective_dpi).max(1),
            height: dip_to_px(height_dip, effective_dpi).max(1),
        };
        return apply_resolved_placement(
            backend,
            controller,
            rect,
            effective_dpi,
            controller.is_fallback,
            true,
        );
    }

    if !monitors.is_empty() {
        let resolved = resolve_placement(
            &monitors,
            controller.config.display_anchor.as_ref(),
            (width_dip, height_dip),
        );
        return apply_resolved_placement(
            backend,
            controller,
            resolved.rect_px,
            resolved.dpi,
            resolved.is_fallback,
            true,
        );
    }

    let effective_dpi = new_dpi.max(96);
    let rect = PixelRect {
        x: suggested_rect_px.x,
        y: suggested_rect_px.y,
        width: dip_to_px(width_dip, effective_dpi).max(1),
        height: dip_to_px(height_dip, effective_dpi).max(1),
    };
    apply_resolved_placement(
        backend,
        controller,
        rect,
        effective_dpi,
        controller.is_fallback,
        true,
    )
}

/// Handles `WM_SETTINGCHANGE`: re-queries the OS light-theme preference and immediately
/// repaints if `ThemeMode::System` resolved to a different theme while visible.
///
/// Returns `true` only if a fatal render error occurred.
pub fn dispatch_setting_change<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    let is_light = backend.system_is_light_theme();
    let compact_needs_redraw = controller.set_system_is_light(is_light);
    let detail_needs_redraw = controller.sync_detail_theme_if_open();
    let mut detail_already_rendered = false;
    if compact_needs_redraw {
        let (fatal, detail_rendered) = render_current_scene_with_status(backend, controller);
        if fatal {
            return true;
        }
        detail_already_rendered = detail_rendered;
    }
    detail_needs_redraw
        && !detail_already_rendered
        && render_current_detail_scene(backend, controller)
}

/// Handles `WM_DISPLAYCHANGE`: re-enumerates monitors and re-resolves placement against the saved
/// `DisplayAnchor` (entering **Fallback Placement** without overwriting it on disconnect, and
/// restoring the original position on reconnect).
pub fn dispatch_display_change<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    let monitors = backend.enumerate_monitors();
    if monitors.is_empty() {
        return false;
    }
    let resolved = resolve_placement(
        &monitors,
        controller.config.display_anchor.as_ref(),
        (controller.scene().width_dip, controller.scene().height_dip),
    );
    apply_resolved_placement(
        backend,
        controller,
        resolved.rect_px,
        resolved.dpi,
        resolved.is_fallback,
        false,
    )
}

/// Handles `WM_SETTINGCHANGE(SPI_SETWORKAREA)`: re-enumerates monitor work areas and
/// re-resolves edge-anchored placement when the taskbar resizes, moves, or toggles auto-hide.
pub fn dispatch_work_area_change<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    dispatch_display_change(backend, controller)
}

/// Handles a system tray left-click by toggling **Compact View** visibility.
pub fn dispatch_tray_left_click<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    dispatch_menu_command(backend, controller, MenuCommand::ToggleCompactVisibility)
}

/// Handles a `TaskbarCreated` broadcast: invokes the desktop-layer recheck hook, attempts
/// immediate tray re-registration, starts `5 × 500 ms` retries on failure, and synchronizes
/// **Click-Through Suspension** when tray presence changes.
///
/// Returns `true` only if a fatal render error occurred while repainting the updated badge.
pub fn dispatch_taskbar_created<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    backend.on_taskbar_created_recheck();
    let ok = backend.try_add_tray_icon().is_ok();
    let transition = controller.handle_taskbar_created(ok);
    apply_tray_transition(backend, controller, transition)
}

/// Handles one `500 ms` `TaskbarCreated` retry timer tick, restoring **Click-Through** once the
/// tray icon returns.
///
/// Returns `true` only if a fatal render error occurred while repainting the updated badge.
pub fn dispatch_tray_retry_tick<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    if !controller.tray_retry_timer_active() {
        return false;
    }
    let ok = backend.try_add_tray_icon().is_ok();
    let transition = controller.handle_tray_retry_tick(ok);
    apply_tray_transition(backend, controller, transition)
}

/// Handles `WM_ENDSESSION`: when `ending` is `true`, emits `UiEvent::ExitRequested`, discards
/// buffered tray notices, and returns `true` so the host tears down and exits immediately.
pub fn dispatch_end_session<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    ending: bool,
) -> bool {
    if !ending {
        return false;
    }
    let _ = dispatch_detail_close(backend, controller);
    controller.handle_end_session();
    true
}

fn apply_pause_transition<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    transition: Option<bool>,
) -> bool {
    let Some(paused) = transition else {
        return false;
    };
    controller.emit_event(UiEvent::PowerPauseChanged { paused });
    if paused {
        return false;
    }

    // Exiting Render Pause: clear dirty flags before reading the latest slots so concurrent
    // updates cannot be missed, rebuild scenes, and repaint active views once.
    controller
        .shared
        .snapshot_dirty
        .swap(false, Ordering::AcqRel);
    controller.latest_snapshot = controller.snapshot_slot.read_latest();
    controller
        .shared
        .inventory_dirty
        .swap(false, Ordering::AcqRel);
    let next_inventory = controller.inventory_slot.read_latest();
    let _ = controller.update_inventory_state(next_inventory);
    let _ = controller.rebuild_detail_scene();

    let mut detail_already_rendered = false;
    if controller.compact_visible {
        let _ = controller.rebuild_scene();
        controller.dirty_while_hidden = false;
        controller.surface_dirty_while_hidden = false;
        let (fatal, detail_rendered) = render_current_scene_with_status(backend, controller);
        if fatal {
            return true;
        }
        detail_already_rendered = detail_rendered;
    } else {
        controller.dirty_while_hidden = true;
    }

    if controller.is_detail_open() && !detail_already_rendered {
        return render_current_detail_scene(backend, controller);
    }
    false
}

/// Handles `WM_WTSSESSION_CHANGE` (`WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`).
///
/// Emits `UiEvent::PowerPauseChanged` only when combined **Render Pause** flips; when leaving
/// **Render Pause**, polls the latest snapshot and renders once (unless user-hidden).
pub fn dispatch_session_lock<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    locked: bool,
) -> bool {
    let transition = controller.render_pause.set_session_locked(locked);
    apply_pause_transition(backend, controller, transition)
}

/// Handles `WM_POWERBROADCAST` system suspend/resume (`PBT_APMSUSPEND` /
/// `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`).
pub fn dispatch_power_suspend<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    suspended: bool,
) -> bool {
    let transition = controller.render_pause.set_system_suspended(suspended);
    apply_pause_transition(backend, controller, transition)
}

/// Handles `WM_POWERBROADCAST` (`PBT_POWERSETTINGCHANGE` for `GUID_CONSOLE_DISPLAY_STATE`).
pub fn dispatch_display_power<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    off: bool,
) -> bool {
    let transition = controller.render_pause.set_display_off(off);
    apply_pause_transition(backend, controller, transition)
}

/// Handles `WM_DEVICECHANGE`, forwarding every event verbatim as
/// `UiEvent::DeviceTopologyChanged` with zero UI-side debouncing.
pub fn dispatch_device_change(controller: &mut HostController) {
    controller.emit_event(UiEvent::DeviceTopologyChanged);
}

/// Runs the full `DesktopUiHost` lifecycle against a [`HostBackend`].
///
/// Guarantees:
/// - Renderer is never initialized if window creation fails (`WindowInitFailed`).
/// - Windows are destroyed if renderer initialization fails (`RendererInitFailed`).
/// - Renderer and windows are destroyed if tray initialization fails (`TrayInitFailed`),
///   without calling `on_ready`.
/// - `on_ready` executes once on the UI thread after initial frame presentation and before
///   entering the event loop.
/// - Tray and renderer are always destroyed before windows on exit.
pub fn run_host_with_backend<B: HostBackend>(
    mut backend: B,
    initial_config: AppConfig,
    initial_autostart: AutostartStatus,
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    on_ready: impl FnOnce(UiWakeupHandle),
    on_event: impl FnMut(UiEvent) + 'static,
) -> Result<(), UiError> {
    let window_info = backend.init_windows(&initial_config)?;

    if let Err(err) = backend.init_renderer(&window_info) {
        backend.destroy_desktop_layer();
        backend.destroy_windows();
        return Err(err);
    }

    if let Err(err) = backend.init_tray() {
        backend.destroy_renderer();
        backend.destroy_desktop_layer();
        backend.destroy_windows();
        return Err(err);
    }

    let shared = Arc::new(WakeupShared::new(backend.wakeup_poster()));
    let system_is_light = backend.system_is_light_theme();
    let mut controller = HostController::new(
        initial_config,
        initial_autostart,
        system_is_light,
        snapshot_slot,
        inventory_slot,
        Box::new(on_event),
        Arc::clone(&shared),
    );

    let initial_monitors = backend.cached_monitors();
    let initial_render_result = if !initial_monitors.is_empty() {
        let resolved = resolve_placement(
            &initial_monitors,
            controller.config().display_anchor.as_ref(),
            (controller.scene().width_dip, controller.scene().height_dip),
        );
        controller.set_placement_state(resolved.rect_px, resolved.dpi, resolved.is_fallback);
        run_with_device_recovery(&mut backend, &mut controller, |backend, controller, _| {
            backend.apply_window_placement(resolved.rect_px, resolved.dpi)?;
            backend.render_frame(controller.scene())
        })
    } else {
        controller.set_placement_state(
            window_info.placement,
            window_info.dpi,
            controller.config().display_anchor.is_none(),
        );
        run_with_device_recovery(&mut backend, &mut controller, |backend, controller, _| {
            backend
                .sync_window_size(controller.scene().width_dip, controller.scene().height_dip)?;
            backend.render_frame(controller.scene())
        })
    };

    if let Err(err) = initial_render_result {
        shared.mark_closed();
        controller.on_exit();
        backend.destroy_tray();
        backend.destroy_renderer();
        backend.destroy_desktop_layer();
        backend.destroy_windows();
        return Err(err);
    }

    backend.apply_window_layer(controller.config().window_layer);
    backend.apply_click_through(controller.effective_click_through());
    backend.show_compact_no_activate();
    on_ready(UiWakeupHandle::from_shared(Arc::clone(&shared)));

    if !shared.is_exit_requested() {
        backend.run_event_loop(&mut controller);
    }

    shared.mark_closed();
    let _ = dispatch_detail_close(&mut backend, &mut controller);
    controller.on_exit();
    backend.destroy_tray();
    backend.destroy_renderer();
    backend.destroy_desktop_layer();
    backend.destroy_windows();

    match controller.take_fatal_error() {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(windows)]
pub(crate) fn run_win32_message_loop(
    initial_config: AppConfig,
    initial_autostart: AutostartStatus,
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    on_ready: impl FnOnce(UiWakeupHandle),
    on_event: impl FnMut(UiEvent) + 'static,
) -> Result<(), UiError> {
    let backend = win32::Win32HostBackend::new();
    run_host_with_backend(
        backend,
        initial_config,
        initial_autostart,
        snapshot_slot,
        inventory_slot,
        on_ready,
        on_event,
    )
}

#[cfg(windows)]
mod win32 {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

    use contracts::{AppConfig, WindowLayer};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, S_FALSE, S_OK, WPARAM};
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EndMenu, GetMessageW, HTCAPTION, HTCLIENT, MSG, PostMessageW,
        PostQuitMessage, TranslateMessage,
    };

    use super::{
        CompactWindowHitTest, HostBackend, HostController, WakeupMessage, WakeupPoster, WindowInfo,
        dispatch_compact_click, dispatch_detail_close, dispatch_detail_dpi_changed,
        dispatch_detail_key_down, dispatch_detail_left_click, dispatch_detail_mouse_wheel,
        dispatch_device_change, dispatch_display_change, dispatch_display_power,
        dispatch_dpi_changed, dispatch_end_session, dispatch_enter_size_move,
        dispatch_exit_size_move, dispatch_menu_command, dispatch_moving, dispatch_power_suspend,
        dispatch_reveal_highlight_tick, dispatch_session_lock, dispatch_setting_change,
        dispatch_taskbar_created, dispatch_tray_left_click, dispatch_tray_retry_tick,
        dispatch_wakeup, dispatch_work_area_change,
    };
    use crate::UiError;
    use crate::click_through::win32::Win32ClickThroughController;
    use crate::compact_layout::compute_compact_layout;
    use crate::desktop_layer::win32::DesktopLayerController;
    use crate::detail_renderer::win32::DetailRenderer;
    use crate::detail_renderer::{DetailScene, DetailWindowHitTest};
    use crate::menu_model::build_menu;
    use crate::placement::MonitorDescriptor;
    use crate::renderer::win32::{DCompRenderer, SharedGpuDevices};
    use crate::renderer::{CompactScene, RenderError, SharedGpuStack};
    use crate::theme::query_system_apps_use_light_theme;
    use crate::tray::win32::{Win32Tray, show_popup_menu};
    use crate::tray::{TRAY_ICON_ID, TrayNotice};
    use crate::window::win32::{
        HostDispatchTrampoline, HostWindows, Win32WindowEvent, wakeup_to_win32_msg,
    };
    use crate::window::{COMPACT_CARD_WIDTH_DIP, PixelRect, timer};

    struct ComGuard {
        should_uninitialize: bool,
    }

    impl ComGuard {
        fn init_sta() -> Self {
            // SAFETY: Single-threaded STA COM init for DirectComposition / Shell APIs on UI thread.
            let hr =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            Self {
                should_uninitialize: hr == S_OK || hr == S_FALSE,
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninitialize {
                // SAFETY: Paired with successful `CoInitializeEx` on this same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Thread-safe Win32 `PostMessageW` poster with atomic HWND disconnect and
    /// best-effort tray icon removal identity (usable synchronously from panic hooks).
    pub(crate) struct Win32WakeupPoster {
        host_hwnd: AtomicIsize,
        tray_hwnd: AtomicIsize,
        tray_icon_id: AtomicU32,
    }

    impl Win32WakeupPoster {
        fn new() -> Self {
            Self {
                host_hwnd: AtomicIsize::new(0),
                tray_hwnd: AtomicIsize::new(0),
                tray_icon_id: AtomicU32::new(0),
            }
        }

        fn set_host_hwnd(&self, hwnd: HWND) {
            self.host_hwnd.store(hwnd.0 as isize, Ordering::Release);
            self.tray_hwnd.store(hwnd.0 as isize, Ordering::Release);
        }

        fn set_tray_identity(&self, hwnd: HWND, icon_id: u32) {
            self.tray_hwnd.store(hwnd.0 as isize, Ordering::Release);
            self.tray_icon_id.store(icon_id, Ordering::Release);
        }

        fn clear_tray_identity(&self) {
            self.tray_icon_id.store(0, Ordering::Release);
        }

        fn disconnect(&self) {
            self.host_hwnd.store(0, Ordering::Release);
            self.tray_icon_id.store(0, Ordering::Release);
            self.tray_hwnd.store(0, Ordering::Release);
        }
    }

    impl WakeupPoster for Win32WakeupPoster {
        fn post(&self, msg: WakeupMessage) {
            let raw = self.host_hwnd.load(Ordering::Acquire);
            if raw == 0 {
                return;
            }
            let hwnd = HWND(raw as *mut c_void);
            let msg_id = wakeup_to_win32_msg(msg);
            // SAFETY: `PostMessageW` is thread-safe and harmlessly returns an error if the
            // target HWND is concurrently closing.
            let _ = unsafe { PostMessageW(hwnd, msg_id, WPARAM(0), LPARAM(0)) };
        }

        fn cleanup_tray_best_effort(&self) {
            let icon_id = self.tray_icon_id.swap(0, Ordering::AcqRel);
            if icon_id == 0 {
                return;
            }
            let raw_hwnd = self.tray_hwnd.load(Ordering::Acquire);
            if raw_hwnd == 0 {
                return;
            }
            let data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: HWND(raw_hwnd as *mut c_void),
                uID: icon_id,
                ..Default::default()
            };
            // SAFETY: `Shell_NotifyIconW(NIM_DELETE, ...)` is safe to invoke synchronously on any
            // thread (including panic hooks) to avoid leaving a ghost tray icon behind.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
        }
    }

    struct LoopContext<'a> {
        backend: &'a mut Win32HostBackend,
        controller: &'a mut HostController,
    }

    struct LoopState<'a> {
        ctx: RefCell<LoopContext<'a>>,
        host_hwnd: HWND,
        menu_open: Cell<bool>,
        end_session_handled: Cell<bool>,
    }

    struct MenuOpenGuard<'a>(&'a Cell<bool>);

    impl Drop for MenuOpenGuard<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    fn signal_quit(menu_open: bool) {
        if menu_open {
            // Dismiss any active TrackPopupMenuEx modal loop so exit proceeds immediately.
            // SAFETY: Safe on the UI thread owning the popup menu.
            let _ = unsafe { EndMenu() };
        }
        // SAFETY: Signals the UI thread's `GetMessageW` loop to exit cleanly.
        unsafe { PostQuitMessage(0) };
    }

    fn dispatch_mut<F>(state: &LoopState<'_>, f: F)
    where
        F: FnOnce(&mut Win32HostBackend, &mut HostController) -> bool,
    {
        let should_quit = match state.ctx.try_borrow_mut() {
            Ok(mut guard) => {
                let LoopContext {
                    backend,
                    controller,
                } = &mut *guard;
                f(backend, controller)
            }
            Err(_) => false,
        };
        if should_quit {
            signal_quit(state.menu_open.get());
        }
    }

    unsafe fn on_win32_window_event(ctx: *const (), event: Win32WindowEvent) -> Option<LRESULT> {
        let state = unsafe { &*(ctx as *const LoopState<'_>) };
        if state.end_session_handled.get() {
            return None;
        }
        match event {
            Win32WindowEvent::Wakeup(msg) => {
                let should_quit = match state.ctx.try_borrow_mut() {
                    Ok(mut guard) => {
                        let LoopContext {
                            backend,
                            controller,
                        } = &mut *guard;
                        dispatch_wakeup(*backend, controller, msg)
                    }
                    Err(_) => {
                        if !state.end_session_handled.get() && !state.host_hwnd.0.is_null() {
                            log::debug!(
                                "re-entrant wakeup {msg:?} deferred via PostMessageW while host context is borrowed"
                            );
                            // SAFETY: Re-posting our custom wakeup message to our own UI thread
                            // HWND guarantees the outer message loop drains it once the borrow ends.
                            let _ = unsafe {
                                PostMessageW(
                                    state.host_hwnd,
                                    wakeup_to_win32_msg(msg),
                                    WPARAM(0),
                                    LPARAM(0),
                                )
                            };
                        }
                        false
                    }
                };
                if should_quit {
                    signal_quit(state.menu_open.get());
                }
                None
            }
            Win32WindowEvent::CompactLeftClick { x_dip, y_dip } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_compact_click(backend, controller, x_dip, y_dip)
                });
                None
            }
            Win32WindowEvent::CompactHitTest { x_dip, y_dip } => {
                let hit = match state.ctx.try_borrow() {
                    Ok(guard) => guard.controller.compact_hit_test(x_dip, y_dip),
                    Err(_) => CompactWindowHitTest::Client,
                };
                let code = match hit {
                    CompactWindowHitTest::Caption => HTCAPTION,
                    CompactWindowHitTest::Client => HTCLIENT,
                };
                Some(LRESULT(code as isize))
            }
            Win32WindowEvent::EnterSizeMove { rect_px } => {
                dispatch_mut(state, |backend, controller| {
                    if let Some(windows) = backend.windows.as_mut() {
                        windows.sync_observed_rect(rect_px);
                    }
                    dispatch_enter_size_move(backend, controller, rect_px);
                    false
                });
                None
            }
            Win32WindowEvent::Moving {
                rect_ptr,
                alt_pressed,
            } => {
                if let Ok(mut guard) = state.ctx.try_borrow_mut() {
                    let LoopContext {
                        backend,
                        controller,
                    } = &mut *guard;
                    // SAFETY: `rect_ptr` is a valid non-null `*mut RECT` provided by Windows for `WM_MOVING`.
                    let raw = unsafe { *rect_ptr };
                    let candidate = PixelRect::from_ltrb(raw.left, raw.top, raw.right, raw.bottom);
                    let snap = dispatch_moving(*backend, controller, candidate, alt_pressed);
                    // SAFETY: Writing snapped rectangle back into Windows' `WM_MOVING` `RECT`.
                    unsafe {
                        *rect_ptr = RECT {
                            left: snap.rect_px.x,
                            top: snap.rect_px.y,
                            right: snap.rect_px.right(),
                            bottom: snap.rect_px.bottom(),
                        };
                    }
                    if let Some(windows) = backend.windows.as_mut() {
                        windows.sync_observed_rect(snap.rect_px);
                    }
                    return Some(LRESULT(1));
                }
                None
            }
            Win32WindowEvent::ExitSizeMove { rect_px } => {
                dispatch_mut(state, |backend, controller| {
                    if let Some(windows) = backend.windows.as_mut() {
                        windows.sync_observed_rect(rect_px);
                    }
                    let _ = dispatch_exit_size_move(backend, controller, rect_px);
                    controller.has_fatal_error()
                });
                None
            }
            Win32WindowEvent::DpiChanged {
                new_dpi,
                suggested_rect_px,
            } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_dpi_changed(backend, controller, new_dpi, suggested_rect_px)
                });
                None
            }
            Win32WindowEvent::DisplayChange => {
                dispatch_mut(state, dispatch_display_change);
                None
            }
            Win32WindowEvent::WorkAreaChange => {
                dispatch_mut(state, dispatch_work_area_change);
                None
            }
            Win32WindowEvent::SettingChange => {
                dispatch_mut(state, dispatch_setting_change);
                None
            }
            Win32WindowEvent::TrayLeftClick => {
                dispatch_mut(state, dispatch_tray_left_click);
                None
            }
            Win32WindowEvent::TrayContextMenu { screen_x, screen_y }
            | Win32WindowEvent::CompactContextMenu { screen_x, screen_y } => {
                if state.menu_open.get() {
                    return None;
                }

                let chosen_command = {
                    state.menu_open.set(true);
                    let _guard = MenuOpenGuard(&state.menu_open);

                    // Materialize menu entries during a short borrow, then release the RefCell
                    // BEFORE entering Win32's nested modal loop (`TrackPopupMenuEx`) so background
                    // wakeups and `WM_ENDSESSION` still execute cleanly while the menu is open.
                    let menu_snapshot = match state.ctx.try_borrow() {
                        Ok(guard) => {
                            let host_hwnd =
                                guard.backend.windows.as_ref().map(HostWindows::host_hwnd);
                            host_hwnd.map(|hwnd| (hwnd, build_menu(&guard.controller.menu_state())))
                        }
                        Err(_) => None,
                    };

                    menu_snapshot.and_then(|(host_hwnd, entries)| {
                        show_popup_menu(host_hwnd, screen_x, screen_y, &entries)
                    })
                };

                if !state.end_session_handled.get()
                    && let Some(command) = chosen_command
                {
                    dispatch_mut(state, |backend, controller| {
                        dispatch_menu_command(backend, controller, command)
                    });
                }
                None
            }
            Win32WindowEvent::TaskbarCreated => {
                dispatch_mut(state, dispatch_taskbar_created);
                None
            }
            Win32WindowEvent::Timer { timer_id } => {
                if timer_id == timer::TRAY_RETRY {
                    dispatch_mut(state, dispatch_tray_retry_tick);
                } else if timer_id == timer::REVEAL_HIGHLIGHT {
                    dispatch_mut(state, dispatch_reveal_highlight_tick);
                }
                None
            }
            Win32WindowEvent::EndSession { ending } => {
                if !ending {
                    return None;
                }
                state.end_session_handled.set(true);
                if let Ok(mut guard) = state.ctx.try_borrow_mut() {
                    let LoopContext {
                        backend,
                        controller,
                    } = &mut *guard;
                    if dispatch_end_session(*backend, controller, true) {
                        // Eagerly release tray and GPU resources in case Windows terminates
                        // the process right after WM_ENDSESSION returns.
                        backend.destroy_tray();
                        backend.destroy_renderer();
                    }
                }
                signal_quit(state.menu_open.get());
                None
            }
            Win32WindowEvent::SessionLockChanged { locked } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_session_lock(backend, controller, locked)
                });
                None
            }
            Win32WindowEvent::PowerSuspendChanged { suspended } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_power_suspend(backend, controller, suspended)
                });
                None
            }
            Win32WindowEvent::DisplayPowerChanged { off } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_display_power(backend, controller, off)
                });
                None
            }
            Win32WindowEvent::DeviceChange => {
                dispatch_mut(state, |_, controller| {
                    dispatch_device_change(controller);
                    false
                });
                None
            }
            Win32WindowEvent::DetailHitTest { x_dip, y_dip } => {
                let hit = match state.ctx.try_borrow() {
                    Ok(guard) => guard.controller.detail_window_hit_test(x_dip, y_dip),
                    Err(_) => DetailWindowHitTest::Client,
                };
                let code = match hit {
                    DetailWindowHitTest::Caption => HTCAPTION,
                    DetailWindowHitTest::Client => HTCLIENT,
                };
                Some(LRESULT(code as isize))
            }
            Win32WindowEvent::DetailLeftClick { x_dip, y_dip } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_detail_left_click(backend, controller, x_dip, y_dip)
                });
                None
            }
            Win32WindowEvent::DetailKeyDown { vkey } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_detail_key_down(backend, controller, vkey)
                });
                None
            }
            Win32WindowEvent::DetailMouseWheel { delta } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_detail_mouse_wheel(backend, controller, delta)
                });
                None
            }
            Win32WindowEvent::DetailCloseRequested => {
                dispatch_mut(state, dispatch_detail_close);
                None
            }
            Win32WindowEvent::DetailDpiChanged {
                dpi,
                suggested_rect,
            } => {
                dispatch_mut(state, |backend, controller| {
                    dispatch_detail_dpi_changed(backend, controller, dpi, suggested_rect)
                });
                None
            }
        }
    }

    struct WindowRenderers {
        compact: DCompRenderer,
        detail: Option<DetailRenderer>,
    }

    pub(crate) struct Win32HostBackend {
        // Drop order is significant:
        // 1. Tray and GPU stack (per-window renderers before shared devices) drop before windows.
        // 2. `_com` drops last so COM remains initialized while all D3D/DXGI/D2D/DComp objects drop.
        tray: Option<Win32Tray>,
        gpu: SharedGpuStack<SharedGpuDevices, WindowRenderers>,
        click_through: Option<Win32ClickThroughController>,
        desktop_layer: Option<DesktopLayerController>,
        windows: Option<HostWindows>,
        monitors: Vec<MonitorDescriptor>,
        poster: Arc<Win32WakeupPoster>,
        _com: ComGuard,
    }

    impl Win32HostBackend {
        pub(crate) fn new() -> Self {
            Self {
                tray: None,
                gpu: SharedGpuStack::new(),
                click_through: None,
                desktop_layer: None,
                windows: None,
                monitors: Vec::new(),
                poster: Arc::new(Win32WakeupPoster::new()),
                _com: ComGuard::init_sta(),
            }
        }
    }

    impl HostBackend for Win32HostBackend {
        fn init_windows(&mut self, config: &AppConfig) -> Result<WindowInfo, UiError> {
            let initial_height =
                compute_compact_layout(config, None, config.click_through).card_height_dip;
            let (mut windows, monitors, _resolved) = HostWindows::create(
                config.display_anchor.as_ref(),
                COMPACT_CARD_WIDTH_DIP,
                initial_height,
            )?;
            let desktop_layer = match DesktopLayerController::new(
                windows.host_hwnd(),
                windows.compact_hwnd(),
                config.window_layer,
            ) {
                Ok(layer) => layer,
                Err(err) => {
                    windows.destroy();
                    return Err(err);
                }
            };
            let click_through = Win32ClickThroughController::for_hwnd(windows.compact_hwnd());
            self.poster.set_host_hwnd(windows.host_hwnd());
            let info = WindowInfo {
                placement: windows.placement(),
                dpi: windows.dpi(),
            };
            self.monitors = monitors;
            self.windows = Some(windows);
            self.desktop_layer = Some(desktop_layer);
            self.click_through = Some(click_through);
            Ok(info)
        }

        fn init_renderer(&mut self, window: &WindowInfo) -> Result<(), UiError> {
            let compact_hwnd = self
                .windows
                .as_ref()
                .map(HostWindows::compact_hwnd)
                .ok_or_else(|| {
                    UiError::RendererInitFailed(
                        "compact window missing during renderer init".into(),
                    )
                })?;

            self.gpu.init(SharedGpuDevices::new, |devices| {
                let compact = DCompRenderer::new(
                    devices,
                    compact_hwnd,
                    window.placement.width.max(1) as u32,
                    window.placement.height.max(1) as u32,
                    window.dpi,
                )?;
                Ok(WindowRenderers {
                    compact,
                    detail: None,
                })
            })
        }

        fn recreate_renderer(&mut self) -> Result<(), UiError> {
            // Drop per-window renderer(s) FIRST, commit DComp detach, then drop SharedGpuDevices
            // before rebuilding SharedGpuDevices (hardware -> WARP fallback) and per-window
            // renderer(s) for both Compact View and (when open) Detail View.
            let Some(windows) = self.windows.as_ref() else {
                self.gpu.destroy(SharedGpuDevices::commit_dcomp_best_effort);
                return Err(UiError::RendererInitFailed(
                    "compact window missing during renderer recreate".into(),
                ));
            };
            let compact_hwnd = windows.compact_hwnd();
            let placement = windows.placement();
            let dpi = windows.dpi();
            let detail_info = windows.detail_window_info();

            self.gpu.recreate(
                SharedGpuDevices::commit_dcomp_best_effort,
                SharedGpuDevices::new,
                |devices| {
                    let compact = DCompRenderer::new(
                        devices,
                        compact_hwnd,
                        placement.width.max(1) as u32,
                        placement.height.max(1) as u32,
                        dpi,
                    )?;
                    let detail = match detail_info {
                        Some((detail_hwnd, detail_rect, detail_dpi)) => Some(
                            DetailRenderer::new(
                                devices,
                                detail_hwnd,
                                detail_rect.width.max(1) as u32,
                                detail_rect.height.max(1) as u32,
                                detail_dpi,
                            )
                            .map_err(RenderError::into_ui_error)?,
                        ),
                        None => None,
                    };
                    Ok(WindowRenderers { compact, detail })
                },
            )
        }

        fn init_tray(&mut self) -> Result<(), UiError> {
            let (host_hwnd, dpi) = self
                .windows
                .as_ref()
                .map(|w| (w.host_hwnd(), w.dpi()))
                .ok_or_else(|| {
                    UiError::TrayInitFailed("host window missing during tray init".into())
                })?;

            let mut tray = Win32Tray::new(host_hwnd, dpi)?;
            tray.init_with_retries()?;
            self.poster.set_tray_identity(host_hwnd, TRAY_ICON_ID);
            self.tray = Some(tray);
            Ok(())
        }

        fn try_add_tray_icon(&mut self) -> Result<(), UiError> {
            self.poster.clear_tray_identity();
            let host_hwnd = self
                .windows
                .as_ref()
                .map(HostWindows::host_hwnd)
                .ok_or_else(|| UiError::TrayInitFailed("host window missing".into()))?;
            let tray = self
                .tray
                .as_mut()
                .ok_or_else(|| UiError::TrayInitFailed("tray not initialized".into()))?;
            tray.try_add_icon().map_err(UiError::TrayInitFailed)?;
            self.poster.set_tray_identity(host_hwnd, TRAY_ICON_ID);
            Ok(())
        }

        fn show_tray_balloon(&mut self, notice: &TrayNotice) {
            if let Some(tray) = &self.tray {
                tray.show_balloon(notice);
            }
        }

        fn start_tray_retry_timer(&mut self, interval_ms: u32) {
            if let Some(windows) = &self.windows {
                windows.start_timer(timer::TRAY_RETRY, interval_ms);
            }
        }

        fn stop_tray_retry_timer(&mut self) {
            if let Some(windows) = &self.windows {
                windows.stop_timer(timer::TRAY_RETRY);
            }
        }

        fn apply_window_layer(&mut self, layer: WindowLayer) {
            if let Some(desktop_layer) = self.desktop_layer.as_mut() {
                desktop_layer.apply_layer(layer);
            }
        }

        fn apply_click_through(&mut self, enabled: bool) {
            if let Some(click_through) = self.click_through.as_mut()
                && let Err(err) = click_through.set_enabled(enabled)
            {
                log::warn!("failed to apply click-through ({enabled}): {err}");
            }
        }

        fn start_reveal_highlight_timer(&mut self, interval_ms: u32) {
            if let Some(windows) = &self.windows {
                windows.start_timer(timer::REVEAL_HIGHLIGHT, interval_ms);
            }
        }

        fn stop_reveal_highlight_timer(&mut self) {
            if let Some(windows) = &self.windows {
                windows.stop_timer(timer::REVEAL_HIGHLIGHT);
            }
        }

        fn on_taskbar_created_recheck(&mut self) {
            if let Some(desktop_layer) = self.desktop_layer.as_mut() {
                desktop_layer.recheck_after_taskbar_created();
            }
        }

        fn sync_window_size(&mut self, width_dip: f32, height_dip: f32) -> Result<(), RenderError> {
            let Some(windows) = self.windows.as_mut() else {
                return Ok(());
            };
            let (width_px, height_px, dpi) = windows.resize_compact(width_dip, height_dip);
            if let Some(renderers) = self.gpu.windows_mut() {
                renderers.compact.resize(width_px, height_px, dpi)?;
            }
            Ok(())
        }

        fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
            self.monitors = crate::placement::win32::enumerate_monitors();
            self.monitors.clone()
        }

        fn cached_monitors(&mut self) -> Vec<MonitorDescriptor> {
            if self.monitors.is_empty() {
                self.enumerate_monitors()
            } else {
                self.monitors.clone()
            }
        }

        fn apply_window_placement(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
            let Some(windows) = self.windows.as_mut() else {
                return Ok(());
            };
            let (width_px, height_px, effective_dpi) = windows.apply_placement(rect, dpi);
            if let Some(renderers) = self.gpu.windows_mut() {
                renderers
                    .compact
                    .resize(width_px, height_px, effective_dpi)?;
            }
            Ok(())
        }

        fn render_frame(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
            let (devices, renderers) = self.gpu.parts_mut().ok_or_else(|| {
                RenderError::Fatal(UiError::RendererInitFailed(
                    "renderer unavailable during render_frame".into(),
                ))
            })?;
            renderers.compact.render(devices, scene)
        }

        fn open_detail_window(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
            let Some(windows) = self.windows.as_mut() else {
                return Err(RenderError::Fatal(UiError::WindowInitFailed(
                    "host windows unavailable during open_detail_window".into(),
                )));
            };
            let (detail_hwnd, actual_rect, actual_dpi) = windows
                .create_detail_window(rect, dpi)
                .map_err(RenderError::Fatal)?;

            let init_res = match self.gpu.parts_mut() {
                Some((devices, renderers)) => {
                    let res = DetailRenderer::new(
                        devices,
                        detail_hwnd,
                        actual_rect.width.max(1) as u32,
                        actual_rect.height.max(1) as u32,
                        actual_dpi,
                    );
                    match res {
                        Ok(detail_renderer) => {
                            renderers.detail = Some(detail_renderer);
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
                None => Err(RenderError::Fatal(UiError::RendererInitFailed(
                    "shared GPU devices unavailable during open_detail_window".into(),
                ))),
            };

            if let Err(err) = init_res {
                windows.destroy_detail_window();
                return Err(err);
            }
            Ok(())
        }

        fn focus_detail_window(&mut self) {
            if let Some(windows) = &self.windows {
                windows.focus_detail_window();
            }
        }

        fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
            let (devices, renderers) = self.gpu.parts_mut().ok_or_else(|| {
                RenderError::Fatal(UiError::RendererInitFailed(
                    "shared GPU devices unavailable during render_detail".into(),
                ))
            })?;
            let detail = renderers.detail.as_mut().ok_or_else(|| {
                RenderError::Fatal(UiError::RendererInitFailed(
                    "detail renderer unavailable during render_detail".into(),
                ))
            })?;
            detail.render(devices, scene)
        }

        fn apply_detail_placement(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
            let Some(windows) = self.windows.as_mut() else {
                return Ok(());
            };
            let (width_px, height_px, effective_dpi) = windows.apply_detail_placement(rect, dpi);
            if let Some(renderers) = self.gpu.windows_mut()
                && let Some(detail) = renderers.detail.as_mut()
            {
                detail.resize(width_px, height_px, effective_dpi)?;
            }
            Ok(())
        }

        fn close_detail_window(&mut self) {
            // Drop per-window DetailRenderer FIRST and commit DComp detach immediately before
            // destroying the HWND so DWM releases swap chain and visual resources right away,
            // while keeping SharedGpuDevices and Compact View alive (ADR-0002).
            if let Some((devices, renderers)) = self.gpu.parts_mut()
                && renderers.detail.take().is_some()
            {
                devices.commit_dcomp_best_effort();
            }
            if let Some(windows) = self.windows.as_mut() {
                windows.destroy_detail_window();
            }
        }

        fn show_compact_no_activate(&mut self) {
            if let Some(windows) = &self.windows {
                windows.show_compact_no_activate();
            }
            if let Some(desktop_layer) = self.desktop_layer.as_mut() {
                desktop_layer.sync_after_show();
            }
        }

        fn hide_compact(&mut self) {
            if let Some(windows) = &self.windows {
                windows.hide_compact();
            }
        }

        fn system_is_light_theme(&self) -> bool {
            query_system_apps_use_light_theme()
        }

        fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
            self.poster.clone()
        }

        fn run_event_loop(&mut self, controller: &mut HostController) {
            let Some((host_hwnd, compact_hwnd, detail_tracker, active_trampoline)) =
                self.windows.as_ref().map(|w| {
                    (
                        w.host_hwnd(),
                        w.compact_hwnd(),
                        w.detail_hwnd_tracker(),
                        w.active_trampoline_cell(),
                    )
                })
            else {
                return;
            };

            let state = LoopState {
                ctx: RefCell::new(LoopContext {
                    backend: self,
                    controller,
                }),
                host_hwnd,
                menu_open: Cell::new(false),
                end_session_handled: Cell::new(false),
            };
            let trampoline = HostDispatchTrampoline {
                on_event: on_win32_window_event,
                ctx: (&state as *const LoopState<'_>).cast::<()>(),
            };

            // SAFETY: `trampoline` and `state` live on this stack frame until `_guard` drops;
            // `host_hwnd` and `compact_hwnd` are `Copy` Win32 handles (no aliasing references).
            let _guard = unsafe {
                HostWindows::attach_dispatch_trampoline_for_hwnds(
                    host_hwnd,
                    compact_hwnd,
                    detail_tracker,
                    active_trampoline,
                    &trampoline,
                )
            };

            let mut msg = MSG::default();
            loop {
                // SAFETY: Blocking wait on this thread's message queue (0% idle CPU, 0 idle frames).
                let status = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if status.0 <= 0 {
                    if status.0 < 0 {
                        log::error!("GetMessageW returned -1; exiting message loop");
                    }
                    break;
                }
                // SAFETY: Standard message dispatch on the UI thread.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        fn destroy_tray(&mut self) {
            self.stop_tray_retry_timer();
            self.poster.clear_tray_identity();
            if let Some(mut tray) = self.tray.take() {
                tray.remove_icon();
            }
        }

        fn destroy_renderer(&mut self) {
            self.gpu.destroy(SharedGpuDevices::commit_dcomp_best_effort);
        }

        fn destroy_desktop_layer(&mut self) {
            self.desktop_layer = None;
        }

        fn destroy_windows(&mut self) {
            self.stop_reveal_highlight_timer();
            self.click_through = None;
            self.desktop_layer = None;
            self.poster.disconnect();
            if let Some(mut windows) = self.windows.take() {
                windows.destroy();
            }
        }
    }
}
