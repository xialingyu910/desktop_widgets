use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use contracts::{AppConfig, AutostartStatus, InventoryState, MetricSnapshot, UiEvent};

use crate::compact_layout::CompactHitZone;
use crate::menu_model::{MenuCommand, MenuLocalAction, MenuState, apply_menu_command};
use crate::renderer::CompactScene;
use crate::theme::resolve_theme;
use crate::tray::{
    TRAY_RETRY_COUNT, TRAY_RETRY_INTERVAL_MS, TrayNotice, TrayState, TrayTransition,
};
use crate::window::PixelRect;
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
            guard.tray_notices.push_back((title.to_owned(), body.to_owned()));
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
    pub reveal: bool,
    pub exit: bool,
}

/// Single-threaded UI state controller owned by the host message loop.
pub struct HostController {
    config: AppConfig,
    autostart: AutostartStatus,
    compact_visible: bool,
    dirty_while_hidden: bool,
    system_is_light: bool,
    effective_click_through: bool,
    highlight_alpha: f32,
    latest_snapshot: Option<MetricSnapshot>,
    latest_inventory: InventoryState,
    tray_state: TrayState,
    ready_notices: Vec<TrayNotice>,
    end_session_handled: bool,
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    on_event: Box<dyn FnMut(UiEvent) + 'static>,
    shared: Arc<WakeupShared>,
    scene: CompactScene,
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
        let effective_click_through = config.click_through;
        let resolved_theme = resolve_theme(config.theme, system_is_light);
        let scene = CompactScene::from_state(
            &config,
            latest_snapshot.as_ref(),
            resolved_theme,
            effective_click_through,
            0.0,
        );
        let mut tray_state = TrayState::new();
        tray_state.mark_startup_ready();

        Self {
            config,
            autostart,
            compact_visible: true,
            dirty_while_hidden: false,
            system_is_light,
            effective_click_through,
            highlight_alpha: 0.0,
            latest_snapshot,
            latest_inventory,
            tray_state,
            ready_notices: Vec::new(),
            end_session_handled: false,
            snapshot_slot,
            inventory_slot,
            on_event,
            shared,
            scene,
            fatal_error: None,
        }
    }

    pub fn scene(&self) -> &CompactScene {
        &self.scene
    }

    /// Returns whether the system tray icon is currently present.
    ///
    /// Downstream slice #47 reads this to activate/clear **Click-Through Suspension**.
    pub fn tray_present(&self) -> bool {
        self.tray_state.is_present()
    }

    #[allow(dead_code)]
    pub fn compact_visible(&self) -> bool {
        self.compact_visible
    }

    #[allow(dead_code)]
    pub fn autostart(&self) -> AutostartStatus {
        self.autostart
    }

    #[allow(dead_code)]
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn menu_state(&self) -> MenuState {
        MenuState {
            config: self.config.clone(),
            autostart: self.autostart,
            compact_visible: self.compact_visible,
        }
    }

    pub fn set_fatal_error(&mut self, err: UiError) {
        self.fatal_error = Some(err);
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
            self.highlight_alpha,
        );
        if next_scene == self.scene {
            return false;
        }
        self.scene = next_scene;
        true
    }

    fn flush_dirty_scene_for_show(&mut self) -> bool {
        if !self.dirty_while_hidden {
            return false;
        }
        self.dirty_while_hidden = false;
        self.rebuild_scene()
    }

    /// Applies an updated [`AppConfig`] and rebuilds the scene when visible.
    /// Returns `true` only when an immediate redraw is required.
    pub fn apply_config(&mut self, config: AppConfig) -> bool {
        self.effective_click_through = config.click_through;
        self.config = config;
        if !self.compact_visible {
            self.dirty_while_hidden = true;
            return false;
        }
        self.rebuild_scene()
    }

    /// Handles a left-click inside the **Compact View** client area (in logical DIPs).
    ///
    /// Returns `true` when the click hit the `详细 ↗` button and invoked the Part 1 internal
    /// no-op detail hook (replaced with Detail View toggle in Part 2 #17).
    pub fn handle_compact_click(&mut self, x_dip: f32, y_dip: f32) -> bool {
        match self.scene.layout.hit_test(x_dip, y_dip) {
            CompactHitZone::DetailButton => {
                self.on_detail_button_clicked();
                true
            }
            CompactHitZone::CardBody | CompactHitZone::Outside => false,
        }
    }

    /// Part 1 internal hook for the `详细 ↗` button and `详细信息…` menu item (no-op until Part 2 #17).
    fn on_detail_button_clicked(&mut self) {
        log::debug!("Compact View detail action invoked (Part 1 internal no-op hook)");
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
        if !self.end_session_handled {
            self.end_session_handled = true;
            self.emit_event(UiEvent::ExitRequested);
        }
        self.on_exit();
    }

    fn on_exit(&mut self) {
        self.ready_notices.clear();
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
                    reveal: false,
                    exit: false,
                }
            }
            WakeupMessage::Inventory => {
                self.shared.inventory_dirty.swap(false, Ordering::AcqRel);
                self.latest_inventory = self.inventory_slot.read_latest();
                WakeupAction::default()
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
                let redraw = if !self.compact_visible {
                    self.compact_visible = true;
                    self.flush_dirty_scene_for_show()
                } else {
                    false
                };
                WakeupAction {
                    redraw,
                    reveal: true,
                    exit: false,
                }
            }
            WakeupMessage::Exit => WakeupAction {
                redraw: false,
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
    fn init_tray(&mut self) -> Result<(), UiError> {
        Ok(())
    }
    fn try_add_tray_icon(&mut self) -> Result<(), UiError> {
        Ok(())
    }
    fn show_tray_balloon(&mut self, _notice: &TrayNotice) {}
    fn start_tray_retry_timer(&mut self, _interval_ms: u32) {}
    fn stop_tray_retry_timer(&mut self) {}
    fn sync_window_size(&mut self, _width_dip: f32, _height_dip: f32) -> Result<(), UiError> {
        Ok(())
    }
    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), UiError>;
    fn show_compact_no_activate(&mut self);
    fn hide_compact(&mut self) {}
    fn system_is_light_theme(&self) -> bool;
    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster>;
    fn run_event_loop(&mut self, controller: &mut HostController);
    /// Extension hook invoked on `TaskbarCreated` so #45 can recheck desktop-layer pinning.
    fn on_taskbar_created_recheck(&mut self) {}
    /// Extension hook invoked when tray presence changes so #47 can manage **Click-Through Suspension**.
    fn on_tray_presence_changed(&mut self, _present: bool) {}
    fn destroy_tray(&mut self) {}
    fn destroy_renderer(&mut self);
    fn destroy_windows(&mut self);
}

fn render_current_scene<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    let scene = controller.scene();
    if let Err(err) = backend
        .sync_window_size(scene.width_dip, scene.height_dip)
        .and_then(|()| backend.render_frame(scene))
    {
        controller.set_fatal_error(err);
        return true;
    }
    false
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
        backend.hide_compact();
        return false;
    }
    if controller.flush_dirty_scene_for_show() && render_current_scene(backend, controller) {
        return true;
    }
    backend.show_compact_no_activate();
    false
}

fn apply_tray_transition<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
    transition: TrayTransition,
) {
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
    if transition.presence_changed {
        backend.on_tray_presence_changed(controller.tray_present());
    }
    if let Some(notice) = transition.flush_notice {
        backend.show_tray_balloon(&notice);
    }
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
    let action = controller.handle_wakeup(msg);
    for notice in controller.drain_ready_notices() {
        backend.show_tray_balloon(&notice);
    }
    if action.redraw && render_current_scene(backend, controller) {
        return true;
    }
    if action.reveal {
        backend.show_compact_no_activate();
    }
    action.exit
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
    let outcome = apply_menu_command(&controller.menu_state(), command);
    if let Some(new_config) = outcome.new_config
        && controller.apply_config(new_config)
        && render_current_scene(backend, controller)
    {
        return true;
    }
    for event in outcome.events {
        controller.emit_event(event);
    }
    match outcome.local_action {
        MenuLocalAction::None => false,
        MenuLocalAction::SetCompactVisible(visible) => {
            apply_compact_visibility(backend, controller, visible)
        }
        MenuLocalAction::OpenDetailView => {
            controller.on_detail_button_clicked();
            false
        }
    }
}

/// Handles a system tray left-click by toggling **Compact View** visibility.
pub fn dispatch_tray_left_click<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) -> bool {
    dispatch_menu_command(backend, controller, MenuCommand::ToggleCompactVisibility)
}

/// Handles a `TaskbarCreated` broadcast: invokes the desktop-layer recheck hook, attempts
/// immediate tray re-registration, and starts `5 × 500 ms` retries on failure.
pub fn dispatch_taskbar_created<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) {
    backend.on_taskbar_created_recheck();
    let ok = backend.try_add_tray_icon().is_ok();
    let transition = controller.handle_taskbar_created(ok);
    apply_tray_transition(backend, controller, transition);
}

/// Handles one `500 ms` `TaskbarCreated` retry timer tick.
pub fn dispatch_tray_retry_tick<B: HostBackend + ?Sized>(
    backend: &mut B,
    controller: &mut HostController,
) {
    if !controller.tray_retry_timer_active() {
        return;
    }
    let ok = backend.try_add_tray_icon().is_ok();
    let transition = controller.handle_tray_retry_tick(ok);
    apply_tray_transition(backend, controller, transition);
}

/// Handles `WM_ENDSESSION`: when `ending` is `true`, emits `UiEvent::ExitRequested`, discards
/// buffered tray notices, and returns `true` so the host tears down and exits immediately.
pub fn dispatch_end_session<B: HostBackend + ?Sized>(
    _backend: &mut B,
    controller: &mut HostController,
    ending: bool,
) -> bool {
    if !ending {
        return false;
    }
    controller.handle_end_session();
    true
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
        backend.destroy_windows();
        return Err(err);
    }

    if let Err(err) = backend.init_tray() {
        backend.destroy_renderer();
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

    if let Err(err) = backend
        .sync_window_size(controller.scene().width_dip, controller.scene().height_dip)
        .and_then(|()| backend.render_frame(controller.scene()))
    {
        shared.mark_closed();
        controller.on_exit();
        backend.destroy_tray();
        backend.destroy_renderer();
        backend.destroy_windows();
        return Err(err);
    }

    backend.show_compact_no_activate();
    on_ready(UiWakeupHandle::from_shared(Arc::clone(&shared)));

    if !shared.is_exit_requested() {
        backend.run_event_loop(&mut controller);
    }

    shared.mark_closed();
    controller.on_exit();
    backend.destroy_tray();
    backend.destroy_renderer();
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

    use contracts::AppConfig;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, S_FALSE, S_OK, WPARAM};
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EndMenu, GetMessageW, MSG, PostMessageW, PostQuitMessage,
        TranslateMessage,
    };

    use super::{
        HostBackend, HostController, WakeupMessage, WakeupPoster, WindowInfo, dispatch_end_session,
        dispatch_menu_command, dispatch_taskbar_created, dispatch_tray_left_click,
        dispatch_tray_retry_tick, dispatch_wakeup,
    };
    use crate::UiError;
    use crate::compact_layout::compute_compact_layout;
    use crate::menu_model::build_menu;
    use crate::renderer::CompactScene;
    use crate::renderer::win32::DCompRenderer;
    use crate::theme::query_system_apps_use_light_theme;
    use crate::tray::win32::{Win32Tray, show_popup_menu};
    use crate::tray::{TRAY_ICON_ID, TrayNotice};
    use crate::window::win32::{
        HostDispatchTrampoline, HostWindows, Win32WindowEvent, wakeup_to_win32_msg,
    };
    use crate::window::{COMPACT_CARD_WIDTH_DIP, timer};

    struct ComGuard {
        should_uninitialize: bool,
    }

    impl ComGuard {
        fn init_sta() -> Self {
            // SAFETY: Single-threaded STA COM init for DirectComposition / Shell APIs on UI thread.
            let hr = unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            };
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
        menu_open: Cell<bool>,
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

    unsafe fn on_win32_window_event(ctx: *const (), event: Win32WindowEvent) -> Option<LRESULT> {
        let state = unsafe { &*(ctx as *const LoopState<'_>) };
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
                        log::warn!("re-entrant wakeup {msg:?} skipped while host context is borrowed");
                        false
                    }
                };
                if should_quit {
                    signal_quit(state.menu_open.get());
                }
                None
            }
            Win32WindowEvent::CompactLeftClick { x_dip, y_dip } => {
                if let Ok(mut guard) = state.ctx.try_borrow_mut() {
                    let _ = guard.controller.handle_compact_click(x_dip, y_dip);
                }
                None
            }
            Win32WindowEvent::TrayLeftClick => {
                let should_quit = match state.ctx.try_borrow_mut() {
                    Ok(mut guard) => {
                        let LoopContext {
                            backend,
                            controller,
                        } = &mut *guard;
                        dispatch_tray_left_click(*backend, controller)
                    }
                    Err(_) => false,
                };
                if should_quit {
                    signal_quit(state.menu_open.get());
                }
                None
            }
            Win32WindowEvent::TrayContextMenu { screen_x, screen_y }
            | Win32WindowEvent::CompactContextMenu { screen_x, screen_y } => {
                if state.menu_open.get() {
                    return None;
                }
                state.menu_open.set(true);
                let _guard = MenuOpenGuard(&state.menu_open);

                // Materialize menu entries during a short borrow, then release the RefCell
                // BEFORE entering Win32's nested modal loop (`TrackPopupMenuEx`) so background
                // wakeups and `WM_ENDSESSION` still execute cleanly while the menu is open.
                let menu_snapshot = match state.ctx.try_borrow() {
                    Ok(guard) => {
                        let host_hwnd = guard.backend.windows.as_ref().map(HostWindows::host_hwnd);
                        host_hwnd.map(|hwnd| (hwnd, build_menu(&guard.controller.menu_state())))
                    }
                    Err(_) => None,
                };

                if let Some((host_hwnd, entries)) = menu_snapshot
                    && let Some(command) = show_popup_menu(host_hwnd, screen_x, screen_y, &entries)
                {
                    let should_quit = match state.ctx.try_borrow_mut() {
                        Ok(mut guard) => {
                            let LoopContext {
                                backend,
                                controller,
                            } = &mut *guard;
                            dispatch_menu_command(*backend, controller, command)
                        }
                        Err(_) => false,
                    };
                    if should_quit {
                        signal_quit(false);
                    }
                }
                None
            }
            Win32WindowEvent::TaskbarCreated => {
                if let Ok(mut guard) = state.ctx.try_borrow_mut() {
                    let LoopContext {
                        backend,
                        controller,
                    } = &mut *guard;
                    dispatch_taskbar_created(*backend, controller);
                }
                None
            }
            Win32WindowEvent::Timer { timer_id } => {
                if timer_id == timer::TRAY_RETRY
                    && let Ok(mut guard) = state.ctx.try_borrow_mut()
                {
                    let LoopContext {
                        backend,
                        controller,
                    } = &mut *guard;
                    dispatch_tray_retry_tick(*backend, controller);
                }
                None
            }
            Win32WindowEvent::EndSession { ending } => {
                let should_quit = match state.ctx.try_borrow_mut() {
                    Ok(mut guard) => {
                        let LoopContext {
                            backend,
                            controller,
                        } = &mut *guard;
                        let quit = dispatch_end_session(*backend, controller, ending);
                        if quit {
                            // Eagerly release tray and GPU resources in case Windows terminates
                            // the process right after WM_ENDSESSION returns.
                            backend.destroy_tray();
                            backend.destroy_renderer();
                        }
                        quit
                    }
                    Err(_) => ending,
                };
                if should_quit {
                    signal_quit(state.menu_open.get());
                }
                None
            }
        }
    }

    pub(crate) struct Win32HostBackend {
        _com: ComGuard,
        windows: Option<HostWindows>,
        renderer: Option<DCompRenderer>,
        tray: Option<Win32Tray>,
        poster: Arc<Win32WakeupPoster>,
    }

    impl Win32HostBackend {
        pub(crate) fn new() -> Self {
            Self {
                _com: ComGuard::init_sta(),
                windows: None,
                renderer: None,
                tray: None,
                poster: Arc::new(Win32WakeupPoster::new()),
            }
        }
    }

    impl HostBackend for Win32HostBackend {
        fn init_windows(&mut self, config: &AppConfig) -> Result<WindowInfo, UiError> {
            let initial_height =
                compute_compact_layout(config, None, config.click_through).card_height_dip;
            let windows = HostWindows::create(COMPACT_CARD_WIDTH_DIP, initial_height)?;
            self.poster.set_host_hwnd(windows.host_hwnd());
            let info = WindowInfo {
                placement: windows.placement(),
                dpi: windows.dpi(),
            };
            self.windows = Some(windows);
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

            let renderer = DCompRenderer::new(
                compact_hwnd,
                window.placement.width.max(1) as u32,
                window.placement.height.max(1) as u32,
                window.dpi,
            )?;
            self.renderer = Some(renderer);
            Ok(())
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

        fn sync_window_size(&mut self, width_dip: f32, height_dip: f32) -> Result<(), UiError> {
            let Some(windows) = self.windows.as_mut() else {
                return Ok(());
            };
            let (width_px, height_px, dpi) = windows.resize_compact(width_dip, height_dip);
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.resize(width_px, height_px, dpi)?;
            }
            Ok(())
        }

        fn render_frame(&mut self, scene: &CompactScene) -> Result<(), UiError> {
            let renderer = self.renderer.as_mut().ok_or_else(|| {
                UiError::RendererInitFailed("renderer unavailable during render_frame".into())
            })?;
            renderer.render(scene)
        }

        fn show_compact_no_activate(&mut self) {
            if let Some(windows) = &self.windows {
                windows.show_compact_no_activate();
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
            let host_windows_ptr = match self.windows.as_ref() {
                Some(w) => w as *const HostWindows,
                None => return,
            };

            let state = LoopState {
                ctx: RefCell::new(LoopContext {
                    backend: self,
                    controller,
                }),
                menu_open: Cell::new(false),
            };
            let trampoline = HostDispatchTrampoline {
                on_event: on_win32_window_event,
                ctx: (&state as *const LoopState<'_>).cast::<()>(),
            };

            // SAFETY: `trampoline` and `state` live on this stack frame until `_guard` drops;
            // `host_windows_ptr` remains valid for the entire loop (windows are destroyed after
            // `run_event_loop` returns).
            let _guard = unsafe { (&*host_windows_ptr).attach_dispatch_trampoline(&trampoline) };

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
            self.renderer = None;
        }

        fn destroy_windows(&mut self) {
            self.poster.disconnect();
            if let Some(mut windows) = self.windows.take() {
                windows.destroy();
            }
        }
    }
}
