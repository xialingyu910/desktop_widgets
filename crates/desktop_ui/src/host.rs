use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use contracts::{AppConfig, AutostartStatus, InventoryState, MetricSnapshot, UiEvent};

use crate::compact_layout::CompactHitZone;
use crate::renderer::CompactScene;
use crate::theme::resolve_theme;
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
    system_is_light: bool,
    effective_click_through: bool,
    highlight_alpha: f32,
    latest_snapshot: Option<MetricSnapshot>,
    latest_inventory: InventoryState,
    pending_notices: Vec<(String, String)>,
    snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
    inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
    #[allow(dead_code)]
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

        Self {
            config,
            autostart,
            system_is_light,
            effective_click_through,
            highlight_alpha: 0.0,
            latest_snapshot,
            latest_inventory,
            pending_notices: Vec::new(),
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

    pub fn set_fatal_error(&mut self, err: UiError) {
        self.fatal_error = Some(err);
    }

    fn take_fatal_error(&mut self) -> Option<UiError> {
        self.fatal_error.take()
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

    /// Applies an updated [`AppConfig`] and rebuilds the scene. Returns `true` if redraw is needed.
    #[allow(dead_code)]
    pub fn apply_config(&mut self, config: AppConfig) -> bool {
        self.effective_click_through = config.click_through;
        self.config = config;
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

    /// Part 1 internal hook for the `详细 ↗` button (no-op until Part 2 #17 wires Detail View).
    fn on_detail_button_clicked(&mut self) {
        log::debug!("Compact View '详细 ↗' clicked (Part 1 internal no-op hook)");
    }

    /// Processes a single coalesced wakeup on the UI thread.
    ///
    /// Dirty flags are cleared *before* polling slots so concurrent updates from
    /// background threads can never be lost. Identical snapshots (or snapshots whose
    /// changes affect only hidden categories) skip redraw cleanly.
    pub fn handle_wakeup(&mut self, msg: WakeupMessage) -> WakeupAction {
        match msg {
            WakeupMessage::Snapshot => {
                self.shared.snapshot_dirty.swap(false, Ordering::AcqRel);
                let next_snapshot = self.snapshot_slot.read_latest();
                if next_snapshot == self.latest_snapshot {
                    return WakeupAction::default();
                }
                self.latest_snapshot = next_snapshot;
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
                let notices = self.shared.drain_notices();
                self.pending_notices.extend(notices);
                WakeupAction::default()
            }
            WakeupMessage::Reveal => {
                self.shared.reveal_dirty.swap(false, Ordering::AcqRel);
                WakeupAction {
                    redraw: false,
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
    fn sync_window_size(&mut self, _width_dip: f32, _height_dip: f32) -> Result<(), UiError> {
        Ok(())
    }
    fn render_frame(&mut self, scene: &CompactScene) -> Result<(), UiError>;
    fn show_compact_no_activate(&mut self);
    fn system_is_light_theme(&self) -> bool;
    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster>;
    fn run_event_loop(&mut self, controller: &mut HostController);
    fn destroy_renderer(&mut self);
    fn destroy_windows(&mut self);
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
    if action.reveal {
        backend.show_compact_no_activate();
    }
    if action.redraw {
        let scene = controller.scene();
        if let Err(err) = backend
            .sync_window_size(scene.width_dip, scene.height_dip)
            .and_then(|()| backend.render_frame(scene))
        {
            controller.set_fatal_error(err);
            return true;
        }
    }
    action.exit
}

/// Runs the full `DesktopUiHost` lifecycle against a [`HostBackend`].
///
/// Guarantees:
/// - Renderer is never initialized if window creation fails (`WindowInitFailed`).
/// - Windows are destroyed if renderer initialization fails (`RendererInitFailed`).
/// - `on_ready` executes once on the UI thread after initial frame presentation and before
///   entering the event loop.
/// - Renderer is always destroyed before windows on exit.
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
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

    use contracts::AppConfig;
    use windows::Win32::Foundation::{HWND, LPARAM, S_FALSE, S_OK, WPARAM};
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PostMessageW, PostQuitMessage, TranslateMessage,
    };

    use super::{
        HostBackend, HostController, WakeupMessage, WakeupPoster, WindowInfo, dispatch_wakeup,
    };
    use crate::UiError;
    use crate::compact_layout::compute_compact_layout;
    use crate::renderer::CompactScene;
    use crate::renderer::win32::DCompRenderer;
    use crate::theme::query_system_apps_use_light_theme;
    use crate::window::COMPACT_CARD_WIDTH_DIP;
    use crate::window::win32::{HostDispatchTrampoline, HostWindows, wakeup_to_win32_msg};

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
    /// best-effort tray icon removal identity (populated by tray slice #43).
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
        }

        fn disconnect(&self) {
            self.host_hwnd.store(0, Ordering::Release);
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
            let raw_hwnd = self.tray_hwnd.load(Ordering::Acquire);
            if icon_id == 0 || raw_hwnd == 0 {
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

    unsafe fn on_win32_wakeup(ctx: *const (), msg: WakeupMessage) {
        let cell = unsafe { &*(ctx as *const RefCell<LoopContext<'_>>) };
        let should_quit = match cell.try_borrow_mut() {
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
            // SAFETY: Signals the UI thread's `GetMessageW` loop to exit cleanly.
            unsafe { PostQuitMessage(0) };
        }
    }

    unsafe fn on_win32_compact_click(ctx: *const (), x_dip: f32, y_dip: f32) {
        let cell = unsafe { &*(ctx as *const RefCell<LoopContext<'_>>) };
        match cell.try_borrow_mut() {
            Ok(mut guard) => {
                let _ = guard.controller.handle_compact_click(x_dip, y_dip);
            }
            Err(_) => {
                log::warn!("re-entrant compact click skipped while host context is borrowed");
            }
        }
    }

    pub(crate) struct Win32HostBackend {
        _com: ComGuard,
        windows: Option<HostWindows>,
        renderer: Option<DCompRenderer>,
        poster: Arc<Win32WakeupPoster>,
    }

    impl Win32HostBackend {
        pub(crate) fn new() -> Self {
            Self {
                _com: ComGuard::init_sta(),
                windows: None,
                renderer: None,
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

            let cell = RefCell::new(LoopContext {
                backend: self,
                controller,
            });
            let trampoline = HostDispatchTrampoline {
                on_wakeup: on_win32_wakeup,
                on_compact_click: on_win32_compact_click,
                ctx: (&cell as *const RefCell<LoopContext<'_>>).cast::<()>(),
            };

            // SAFETY: `trampoline` and `cell` live on this stack frame until `_guard` drops;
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
