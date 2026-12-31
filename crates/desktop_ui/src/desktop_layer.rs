use contracts::WindowLayer;

/// Opaque window handle integer representation for platform-independent desktop-layer logic.
pub type RawHwnd = isize;

/// Tick interval in milliseconds for the `reveal_compact_view()` border highlight blink.
pub const REVEAL_HIGHLIGHT_TICK_MS: u32 = 150;

/// Two crisp border highlight flashes (`on -> off -> on -> off`).
const REVEAL_HIGHLIGHT_SEQUENCE: [f32; 4] = [1.0, 0.0, 1.0, 0.0];

/// Discovered Windows desktop shell topology hosting `SHELLDLL_DefView`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopShellTopology {
    /// Windows 11 `24H2+` (or fresh shell before split): `Progman` directly owns `SHELLDLL_DefView`.
    Progman { progman: RawHwnd, def_view: RawHwnd },
    /// Windows 10 / Windows 11 `<24H2`: a top-level `WorkerW` owns `SHELLDLL_DefView`.
    WorkerW {
        worker_w: RawHwnd,
        def_view: RawHwnd,
        progman: Option<RawHwnd>,
    },
    /// Desktop shell host is currently absent (e.g. `explorer.exe` is restarting).
    Unavailable,
}

impl DesktopShellTopology {
    /// Returns the top-level desktop host HWND owning `SHELLDLL_DefView`.
    #[allow(dead_code)]
    pub const fn host_hwnd(self) -> Option<RawHwnd> {
        match self {
            Self::Progman { progman, .. } => Some(progman),
            Self::WorkerW { worker_w, .. } => Some(worker_w),
            Self::Unavailable => None,
        }
    }

    /// Returns the `SHELLDLL_DefView` child HWND, if discovered.
    #[allow(dead_code)]
    pub const fn def_view_hwnd(self) -> Option<RawHwnd> {
        match self {
            Self::Progman { def_view, .. } | Self::WorkerW { def_view, .. } => Some(def_view),
            Self::Unavailable => None,
        }
    }

    /// Returns `true` when `hwnd` belongs to the desktop shell host (owning host,
    /// `SHELLDLL_DefView`, or `Progman` in a `WorkerW` topology).
    pub const fn is_desktop_shell_hwnd(self, hwnd: RawHwnd) -> bool {
        if hwnd == 0 {
            return false;
        }
        match self {
            Self::Progman { progman, def_view } => hwnd == progman || hwnd == def_view,
            Self::WorkerW {
                worker_w,
                def_view,
                progman,
            } => {
                hwnd == worker_w
                    || hwnd == def_view
                    || matches!(progman, Some(p) if hwnd == p)
            }
            Self::Unavailable => false,
        }
    }
}

/// Snapshot of candidate top-level desktop shell windows gathered from Win32 or test fixtures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellWindowSnapshot {
    /// Top-level `"Progman"` window handle, if present.
    pub progman: Option<RawHwnd>,
    /// Direct `"SHELLDLL_DefView"` child of `"Progman"`, if present (Win11 `24H2+`).
    pub progman_def_view: Option<RawHwnd>,
    /// Top-level `"WorkerW"` windows paired with their direct `"SHELLDLL_DefView"` child, if any.
    pub worker_w_windows: Vec<(RawHwnd, Option<RawHwnd>)>,
}

/// Resolves the active desktop shell host from a [`ShellWindowSnapshot`].
///
/// Checks `Progman -> SHELLDLL_DefView` first (Win11 `24H2+` and unsplit Explorer sessions),
/// then scans top-level `WorkerW -> SHELLDLL_DefView` (Win10 / Win11 `<24H2`).
pub fn resolve_desktop_shell_topology(snapshot: &ShellWindowSnapshot) -> DesktopShellTopology {
    if let (Some(progman), Some(def_view)) = (snapshot.progman, snapshot.progman_def_view)
        && progman != 0
        && def_view != 0
    {
        return DesktopShellTopology::Progman { progman, def_view };
    }

    for &(worker_w, def_view) in &snapshot.worker_w_windows {
        if worker_w != 0
            && let Some(dv) = def_view
            && dv != 0
        {
            let progman = snapshot.progman.filter(|&p| p != 0);
            return DesktopShellTopology::WorkerW {
                worker_w,
                def_view: dv,
                progman,
            };
        }
    }

    DesktopShellTopology::Unavailable
}

/// Decision produced for `WM_WINDOWPOSCHANGING` on the **Compact View** window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowPosChangingAction {
    /// Leave `WINDOWPOS` untouched.
    PassThrough,
    /// Override `WINDOWPOS.hwndInsertAfter = HWND_BOTTOM` to keep **Compact View** beneath normal windows.
    PinToBottom,
}

/// Pure `WM_WINDOWPOSCHANGING` bottom-pinning decision.
///
/// - In [`WindowLayer::AlwaysOnTop`], bottom-pinning is inactive.
/// - In [`WindowLayer::Desktop`], skips rewriting when `SWP_NOZORDER` is already set or when an
///   internal Z-order transition (`Win+D` recovery raise or `HWND_NOTOPMOST` demotion) is active.
/// - Otherwise enforces [`WindowPosChangingAction::PinToBottom`].
pub const fn decide_window_pos_changing(
    layer: WindowLayer,
    no_zorder_flag: bool,
    allow_internal_zorder: bool,
) -> WindowPosChangingAction {
    match layer {
        WindowLayer::AlwaysOnTop => WindowPosChangingAction::PassThrough,
        WindowLayer::Desktop => {
            if no_zorder_flag || allow_internal_zorder {
                WindowPosChangingAction::PassThrough
            } else {
                WindowPosChangingAction::PinToBottom
            }
        }
    }
}

/// Classification of the foreground window reported by `EVENT_SYSTEM_FOREGROUND`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForegroundWindowKind {
    /// Desktop shell host (`WorkerW`/`Progman` hosting `SHELLDLL_DefView`) or `SHELLDLL_DefView`.
    DesktopShell,
    /// One of our own windows (`host_hwnd`, `compact_hwnd`, `helper_hwnd`) or a taskbar window.
    OwnOrTaskbar,
    /// Any regular application window.
    NormalWindow,
}

/// Z-order action requested by [`DesktopLayerState`] for the Win32 layer to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopZOrderCommand {
    None,
    /// Place the invisible helper anchor at `HWND_TOP` and **Compact View** right behind it
    /// so **Compact View** stays visible above the desktop shell after `Win+D`.
    RaiseAboveDesktopShell,
    /// Pin **Compact View** to `HWND_BOTTOM` beneath all normal application windows.
    PinToBottom,
    /// Promote **Compact View** to `HWND_TOPMOST`.
    SetAlwaysOnTop,
    /// Demote from `HWND_TOPMOST` (`HWND_NOTOPMOST`) and pin to `HWND_BOTTOM`.
    DemoteToDesktopBottom,
}

/// Pure state machine coordinating desktop bottom-pinning, `Win+D` survival, `AlwaysOnTop`,
/// and `TaskbarCreated` shell re-discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopLayerState {
    layer: WindowLayer,
    topology: DesktopShellTopology,
    raised_above_desktop: bool,
}

impl DesktopLayerState {
    pub const fn new(initial_layer: WindowLayer, topology: DesktopShellTopology) -> Self {
        Self {
            layer: initial_layer,
            topology,
            raised_above_desktop: false,
        }
    }

    #[allow(dead_code)]
    pub const fn layer(&self) -> WindowLayer {
        self.layer
    }

    pub const fn topology(&self) -> DesktopShellTopology {
        self.topology
    }

    pub const fn is_raised_above_desktop(&self) -> bool {
        self.raised_above_desktop
    }

    pub fn update_topology(&mut self, topology: DesktopShellTopology) {
        self.topology = topology;
    }

    /// Returns the Z-order command needed to apply the initial [`WindowLayer`] at startup.
    pub fn initial_apply_command(&mut self) -> DesktopZOrderCommand {
        self.raised_above_desktop = false;
        match self.layer {
            WindowLayer::Desktop => DesktopZOrderCommand::DemoteToDesktopBottom,
            WindowLayer::AlwaysOnTop => DesktopZOrderCommand::SetAlwaysOnTop,
        }
    }

    /// Transitions to a new [`WindowLayer`], returning the Z-order command to execute.
    pub fn set_layer(&mut self, next: WindowLayer) -> DesktopZOrderCommand {
        if self.layer == next {
            return DesktopZOrderCommand::None;
        }
        self.layer = next;
        self.raised_above_desktop = false;
        match next {
            WindowLayer::Desktop => DesktopZOrderCommand::DemoteToDesktopBottom,
            WindowLayer::AlwaysOnTop => DesktopZOrderCommand::SetAlwaysOnTop,
        }
    }

    /// Classifies a foreground `HWND` against our own/taskbar handles and the discovered shell topology.
    pub fn classify_foreground_hwnd(
        &self,
        fg_hwnd: RawHwnd,
        own_or_taskbar_hwnds: &[RawHwnd],
    ) -> ForegroundWindowKind {
        if fg_hwnd == 0 || own_or_taskbar_hwnds.contains(&fg_hwnd) {
            return ForegroundWindowKind::OwnOrTaskbar;
        }
        if self.topology.is_desktop_shell_hwnd(fg_hwnd) {
            return ForegroundWindowKind::DesktopShell;
        }
        ForegroundWindowKind::NormalWindow
    }

    /// Processes an `EVENT_SYSTEM_FOREGROUND` notification.
    pub fn on_foreground_changed(&mut self, fg: ForegroundWindowKind) -> DesktopZOrderCommand {
        if self.layer != WindowLayer::Desktop {
            return DesktopZOrderCommand::None;
        }
        match fg {
            ForegroundWindowKind::DesktopShell => {
                self.raised_above_desktop = true;
                DesktopZOrderCommand::RaiseAboveDesktopShell
            }
            ForegroundWindowKind::OwnOrTaskbar => DesktopZOrderCommand::None,
            ForegroundWindowKind::NormalWindow => {
                if self.raised_above_desktop {
                    self.raised_above_desktop = false;
                    DesktopZOrderCommand::PinToBottom
                } else {
                    DesktopZOrderCommand::None
                }
            }
        }
    }

    /// Re-applies the active layer after `TaskbarCreated` (`explorer.exe` restart) with a fresh
    /// desktop shell topology.
    pub fn on_taskbar_created(
        &mut self,
        next_topology: DesktopShellTopology,
    ) -> DesktopZOrderCommand {
        self.topology = next_topology;
        self.raised_above_desktop = false;
        match self.layer {
            WindowLayer::Desktop => DesktopZOrderCommand::DemoteToDesktopBottom,
            WindowLayer::AlwaysOnTop => DesktopZOrderCommand::SetAlwaysOnTop,
        }
    }
}

/// Output of a [`RevealHighlight`] state transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RevealHighlightTransition {
    pub alpha: f32,
    pub alpha_changed: bool,
    pub start_timer: bool,
    pub stop_timer: bool,
}

/// Pure state machine driving the 2-flash (~600 ms) `reveal_compact_view()` border highlight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RevealHighlight {
    step_index: Option<usize>,
}

impl RevealHighlight {
    pub const fn new() -> Self {
        Self { step_index: None }
    }

    #[allow(dead_code)]
    pub const fn is_active(&self) -> bool {
        self.step_index.is_some()
    }

    pub const fn alpha(&self) -> f32 {
        match self.step_index {
            Some(idx) if idx < REVEAL_HIGHLIGHT_SEQUENCE.len() => REVEAL_HIGHLIGHT_SEQUENCE[idx],
            _ => 0.0,
        }
    }

    /// Starts or restarts the 2-flash highlight sequence at step 0 (`alpha = 1.0`).
    pub fn start(&mut self) -> RevealHighlightTransition {
        let prev = self.alpha();
        self.step_index = Some(0);
        let next = self.alpha();
        RevealHighlightTransition {
            alpha: next,
            alpha_changed: (next - prev).abs() > f32::EPSILON,
            start_timer: true,
            stop_timer: false,
        }
    }

    /// Advances the highlight sequence on a `150 ms` timer tick, stopping cleanly at `0.0`.
    pub fn on_tick(&mut self) -> RevealHighlightTransition {
        let Some(idx) = self.step_index else {
            return RevealHighlightTransition {
                alpha: 0.0,
                alpha_changed: false,
                start_timer: false,
                stop_timer: false,
            };
        };

        let prev = self.alpha();
        let next_idx = idx + 1;
        if next_idx + 1 >= REVEAL_HIGHLIGHT_SEQUENCE.len() {
            self.step_index = None;
            let next = 0.0;
            RevealHighlightTransition {
                alpha: next,
                alpha_changed: (next - prev).abs() > f32::EPSILON,
                start_timer: false,
                stop_timer: true,
            }
        } else {
            self.step_index = Some(next_idx);
            let next = self.alpha();
            RevealHighlightTransition {
                alpha: next,
                alpha_changed: (next - prev).abs() > f32::EPSILON,
                start_timer: false,
                stop_timer: false,
            }
        }
    }

    /// Cancels an active highlight (e.g. when hiding **Compact View** or exiting).
    pub fn cancel(&mut self) -> RevealHighlightTransition {
        let Some(_) = self.step_index else {
            return RevealHighlightTransition {
                alpha: 0.0,
                alpha_changed: false,
                start_timer: false,
                stop_timer: false,
            };
        };

        let prev = self.alpha();
        self.step_index = None;
        RevealHighlightTransition {
            alpha: 0.0,
            alpha_changed: prev.abs() > f32::EPSILON,
            start_timer: false,
            stop_timer: true,
        }
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use std::cell::{Cell, RefCell};
    use std::ptr;
    use std::rc::{Rc, Weak};

    use contracts::WindowLayer;
    use windows::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Accessibility::{
        HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_SYSTEM_FOREGROUND, FindWindowExW,
        FindWindowW, GetClassNameW, GetForegroundWindow, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP,
        HWND_TOPMOST, IsWindow, MA_NOACTIVATE, RegisterClassExW, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WINDOWPOS, WINEVENT_OUTOFCONTEXT, WM_MOUSEACTIVATE,
        WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{
        DesktopLayerState, DesktopShellTopology, DesktopZOrderCommand, ForegroundWindowKind,
        RawHwnd, ShellWindowSnapshot, WindowPosChangingAction, decide_window_pos_changing,
        resolve_desktop_shell_topology,
    };
    use crate::UiError;

    const ANCHOR_WINDOW_CLASS: PCWSTR = w!("DesktopWidgetsDesktopAnchor");
    const MAX_WORKER_W_SCAN: usize = 1024;

    struct DesktopLayerShared {
        host_hwnd: HWND,
        compact_hwnd: HWND,
        helper_hwnd: Cell<HWND>,
        layer: Cell<WindowLayer>,
        allow_internal_zorder: Cell<bool>,
        state: RefCell<DesktopLayerState>,
    }

    thread_local! {
        static ACTIVE_DESKTOP_LAYER: RefCell<Option<Weak<DesktopLayerShared>>> =
            const { RefCell::new(None) };
    }

    struct InternalZOrderGuard<'a> {
        flag: &'a Cell<bool>,
        prev: bool,
    }

    impl<'a> InternalZOrderGuard<'a> {
        fn enter(flag: &'a Cell<bool>) -> Self {
            let prev = flag.replace(true);
            Self { flag, prev }
        }
    }

    impl Drop for InternalZOrderGuard<'_> {
        fn drop(&mut self) {
            self.flag.set(self.prev);
        }
    }

    /// Discovers the current Windows desktop shell topology (`Progman` on Win11 `24H2+`
    /// or `WorkerW` on Win10 / Win11 `<24H2`).
    pub fn discover_desktop_shell_topology() -> DesktopShellTopology {
        let mut snapshot = ShellWindowSnapshot::default();

        // SAFETY: Read-only Win32 window hierarchy queries.
        let progman = unsafe { FindWindowW(w!("Progman"), None) }
            .ok()
            .filter(|h| !h.0.is_null());
        if let Some(progman_hwnd) = progman {
            snapshot.progman = Some(progman_hwnd.0 as RawHwnd);
            snapshot.progman_def_view =
                unsafe { FindWindowExW(progman_hwnd, None, w!("SHELLDLL_DefView"), None) }
                    .ok()
                    .filter(|h| !h.0.is_null())
                    .map(|h| h.0 as RawHwnd);
        }

        let mut prev = HWND(ptr::null_mut());
        for _ in 0..MAX_WORKER_W_SCAN {
            // SAFETY: Enumerating top-level `WorkerW` windows.
            let next = match unsafe { FindWindowExW(None, prev, w!("WorkerW"), None) } {
                Ok(h) if !h.0.is_null() => h,
                _ => break,
            };
            let def_view = unsafe { FindWindowExW(next, None, w!("SHELLDLL_DefView"), None) }
                .ok()
                .filter(|h| !h.0.is_null())
                .map(|h| h.0 as RawHwnd);
            snapshot.worker_w_windows.push((next.0 as RawHwnd, def_view));
            prev = next;
        }

        resolve_desktop_shell_topology(&snapshot)
    }

    /// Applies `WM_WINDOWPOSCHANGING` bottom-pinning to `wp_ptr` when `hwnd` is the active
    /// **Compact View** window in [`WindowLayer::Desktop`].
    ///
    /// Uses only `Cell::get()` (zero `RefCell` borrow) so synchronous `SetWindowPos` calls from
    /// inside `HostController` dispatch can never trigger re-entrant borrow conflicts.
    ///
    /// # Safety
    /// `wp_ptr` must be a valid, non-null `*mut WINDOWPOS` provided by Windows.
    pub(crate) unsafe fn handle_window_pos_changing(hwnd: HWND, wp_ptr: *mut WINDOWPOS) -> bool {
        let Some(shared) = ACTIVE_DESKTOP_LAYER.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(Weak::upgrade)
        }) else {
            return false;
        };

        if shared.compact_hwnd != hwnd {
            return false;
        }

        // SAFETY: Caller guarantees `wp_ptr` points to a valid `WINDOWPOS`.
        let wp = unsafe { &mut *wp_ptr };
        let no_zorder = (wp.flags & SWP_NOZORDER).0 != 0;
        let action = decide_window_pos_changing(
            shared.layer.get(),
            no_zorder,
            shared.allow_internal_zorder.get(),
        );
        if action == WindowPosChangingAction::PinToBottom {
            wp.hwndInsertAfter = HWND_BOTTOM;
            true
        } else {
            false
        }
    }

    /// Manages Rainmeter-style desktop bottom-pinning, `Win+D` survival via an invisible
    /// auxiliary anchor window + `EVENT_SYSTEM_FOREGROUND` hook, `AlwaysOnTop`, and
    /// `TaskbarCreated` recovery on the UI thread.
    pub struct DesktopLayerController {
        shared: Rc<DesktopLayerShared>,
        hook: HWINEVENTHOOK,
    }

    impl DesktopLayerController {
        pub fn new(
            host_hwnd: HWND,
            compact_hwnd: HWND,
            initial_layer: WindowLayer,
        ) -> Result<Self, UiError> {
            let helper_hwnd = create_helper_anchor_window()?;
            let topology = discover_desktop_shell_topology();
            log::debug!("desktop_ui discovered desktop shell topology: {topology:?}");

            let shared = Rc::new(DesktopLayerShared {
                host_hwnd,
                compact_hwnd,
                helper_hwnd: Cell::new(helper_hwnd),
                layer: Cell::new(initial_layer),
                allow_internal_zorder: Cell::new(false),
                state: RefCell::new(DesktopLayerState::new(initial_layer, topology)),
            });

            ACTIVE_DESKTOP_LAYER.with(|slot| {
                *slot.borrow_mut() = Some(Rc::downgrade(&shared));
            });

            let hook = install_foreground_hook();
            if hook.is_invalid() {
                log::warn!("SetWinEventHook(EVENT_SYSTEM_FOREGROUND) failed; Win+D hook unavailable");
            }

            let mut controller = Self { shared, hook };
            controller.apply_initial_layer();
            Ok(controller)
        }

        #[allow(dead_code)]
        pub fn topology(&self) -> DesktopShellTopology {
            self.shared.state.borrow().topology()
        }

        #[allow(dead_code)]
        pub fn helper_hwnd(&self) -> HWND {
            self.shared.helper_hwnd.get()
        }

        #[allow(dead_code)]
        pub fn is_hook_installed(&self) -> bool {
            !self.hook.is_invalid()
        }

        fn apply_initial_layer(&mut self) {
            let cmd = self.shared.state.borrow_mut().initial_apply_command();
            execute_zorder_command(&self.shared, cmd);
        }

        /// Switches between [`WindowLayer::Desktop`] and [`WindowLayer::AlwaysOnTop`].
        pub fn apply_layer(&mut self, next: WindowLayer) {
            let cmd = self.shared.state.borrow_mut().set_layer(next);
            execute_zorder_command(&self.shared, cmd);
        }

        /// Ensures **Compact View** stays visible above the desktop shell when re-shown while
        /// the desktop shell is currently foreground (e.g. during `Win+D`).
        pub fn sync_after_show(&mut self) {
            if self.shared.layer.get() != WindowLayer::Desktop {
                return;
            }
            // SAFETY: Read-only foreground window query.
            let fg = unsafe { GetForegroundWindow() };
            let should_raise = {
                let mut state = self.shared.state.borrow_mut();
                if state.is_raised_above_desktop() {
                    true
                } else {
                    classify_and_refresh_foreground(&self.shared, &mut state, fg)
                        == ForegroundWindowKind::DesktopShell
                }
            };
            if should_raise {
                let cmd = self
                    .shared
                    .state
                    .borrow_mut()
                    .on_foreground_changed(ForegroundWindowKind::DesktopShell);
                execute_zorder_command(&self.shared, cmd);
            }
        }

        /// Re-discovers the desktop shell (`WorkerW`/`Progman`) after `TaskbarCreated`
        /// (`explorer.exe` restart), ensures the foreground hook is active, and re-applies
        /// the current [`WindowLayer`].
        pub fn recheck_after_taskbar_created(&mut self) {
            let topology = discover_desktop_shell_topology();
            log::debug!("TaskbarCreated desktop shell re-discovery: {topology:?}");
            if self.hook.is_invalid() {
                self.hook = install_foreground_hook();
            }
            let cmd = self.shared.state.borrow_mut().on_taskbar_created(topology);
            execute_zorder_command(&self.shared, cmd);
        }

        /// Processes a foreground window notification (used both by the live WinEvent hook and
        /// by desktop-session smoke tests).
        #[allow(dead_code)]
        pub fn handle_foreground_hwnd(&mut self, fg_hwnd: HWND) {
            process_foreground_event(&self.shared, fg_hwnd);
        }
    }

    impl Drop for DesktopLayerController {
        fn drop(&mut self) {
            ACTIVE_DESKTOP_LAYER.with(|slot| {
                let mut borrow = slot.borrow_mut();
                if let Some(existing) = borrow.as_ref()
                    && existing.ptr_eq(&Rc::downgrade(&self.shared))
                {
                    *borrow = None;
                }
            });

            if !self.hook.is_invalid() {
                // SAFETY: Unhooking the WinEvent hook previously installed on this UI thread.
                let _ = unsafe { UnhookWinEvent(self.hook) };
                self.hook = HWINEVENTHOOK::default();
            }

            let helper = self.shared.helper_hwnd.replace(HWND(ptr::null_mut()));
            if !helper.0.is_null() {
                // SAFETY: Destroying the invisible anchor window on the owning UI thread.
                unsafe {
                    if IsWindow(helper).as_bool() {
                        let _ = DestroyWindow(helper);
                    }
                }
            }
        }
    }

    fn install_foreground_hook() -> HWINEVENTHOOK {
        // SAFETY: Out-of-context hook runs exclusively on this UI thread's message loop.
        unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        }
    }

    unsafe extern "system" fn foreground_win_event_proc(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        if event != EVENT_SYSTEM_FOREGROUND || hwnd.0.is_null() {
            return;
        }
        let Some(shared) = ACTIVE_DESKTOP_LAYER.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(Weak::upgrade)
        }) else {
            return;
        };
        process_foreground_event(&shared, hwnd);
    }

    fn process_foreground_event(shared: &DesktopLayerShared, fg_hwnd: HWND) {
        if shared.layer.get() != WindowLayer::Desktop {
            return;
        }
        let cmd = match shared.state.try_borrow_mut() {
            Ok(mut state) => {
                let kind = classify_and_refresh_foreground(shared, &mut state, fg_hwnd);
                state.on_foreground_changed(kind)
            }
            Err(_) => return,
        };
        execute_zorder_command(shared, cmd);
    }

    fn classify_and_refresh_foreground(
        shared: &DesktopLayerShared,
        state: &mut DesktopLayerState,
        fg_hwnd: HWND,
    ) -> ForegroundWindowKind {
        let raw_fg = fg_hwnd.0 as RawHwnd;
        let own = [
            shared.host_hwnd.0 as RawHwnd,
            shared.compact_hwnd.0 as RawHwnd,
            shared.helper_hwnd.get().0 as RawHwnd,
        ];
        let initial = state.classify_foreground_hwnd(raw_fg, &own);
        if initial != ForegroundWindowKind::NormalWindow {
            return initial;
        }

        if let Some(class_name) = window_class_name(fg_hwnd) {
            if is_taskbar_or_menu_class(&class_name) {
                return ForegroundWindowKind::OwnOrTaskbar;
            }
            if matches!(
                class_name.as_str(),
                "WorkerW" | "Progman" | "SHELLDLL_DefView"
            ) {
                // Explorer may lazily move SHELLDLL_DefView between Progman and WorkerW
                // (e.g. wallpaper slideshow); refresh topology on demand.
                let fresh = discover_desktop_shell_topology();
                state.update_topology(fresh);
                return state.classify_foreground_hwnd(raw_fg, &own);
            }
        }

        ForegroundWindowKind::NormalWindow
    }

    fn is_taskbar_or_menu_class(class_name: &str) -> bool {
        matches!(
            class_name,
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "#32768"
        )
    }

    fn window_class_name(hwnd: HWND) -> Option<String> {
        if hwnd.0.is_null() {
            return None;
        }
        let mut buf = [0u16; 128];
        // SAFETY: `GetClassNameW` writes at most `buf.len()` UTF-16 code units.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn execute_zorder_command(shared: &DesktopLayerShared, cmd: DesktopZOrderCommand) {
        let compact = shared.compact_hwnd;
        if compact.0.is_null() {
            return;
        }
        // SAFETY: All `SetWindowPos` calls run on the UI thread owning `compact` and `helper`
        // with `SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE` so focus and geometry never change.
        unsafe {
            if !IsWindow(compact).as_bool() {
                return;
            }
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            match cmd {
                DesktopZOrderCommand::None => {}
                DesktopZOrderCommand::PinToBottom => {
                    shared.layer.set(WindowLayer::Desktop);
                    let _ = SetWindowPos(compact, HWND_BOTTOM, 0, 0, 0, 0, flags);
                }
                DesktopZOrderCommand::SetAlwaysOnTop => {
                    shared.layer.set(WindowLayer::AlwaysOnTop);
                    let _ = SetWindowPos(compact, HWND_TOPMOST, 0, 0, 0, 0, flags);
                }
                DesktopZOrderCommand::DemoteToDesktopBottom => {
                    shared.layer.set(WindowLayer::Desktop);
                    {
                        // Allow HWND_NOTOPMOST through WM_WINDOWPOSCHANGING so WS_EX_TOPMOST is cleared.
                        let _guard = InternalZOrderGuard::enter(&shared.allow_internal_zorder);
                        let _ = SetWindowPos(compact, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
                    }
                    let _ = SetWindowPos(compact, HWND_BOTTOM, 0, 0, 0, 0, flags);
                }
                DesktopZOrderCommand::RaiseAboveDesktopShell => {
                    let _guard = InternalZOrderGuard::enter(&shared.allow_internal_zorder);
                    let helper = shared.helper_hwnd.get();
                    if !helper.0.is_null() && IsWindow(helper).as_bool() {
                        let _ = SetWindowPos(helper, HWND_TOP, 0, 0, 0, 0, flags);
                        if SetWindowPos(compact, helper, 0, 0, 0, 0, flags).is_err() {
                            let _ = SetWindowPos(compact, HWND_TOP, 0, 0, 0, 0, flags);
                        }
                    } else {
                        let _ = SetWindowPos(compact, HWND_TOP, 0, 0, 0, 0, flags);
                    }
                }
            }
        }
    }

    fn create_helper_anchor_window() -> Result<HWND, UiError> {
        // SAFETY: Passing `None` retrieves the current executable module handle.
        let hmodule = unsafe { GetModuleHandleW(None) }
            .map_err(|e| UiError::WindowInitFailed(format!("GetModuleHandleW failed: {e}")))?;
        let hinstance: HINSTANCE = hmodule.into();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(anchor_wnd_proc),
            hInstance: hinstance,
            lpszClassName: ANCHOR_WINDOW_CLASS,
            ..Default::default()
        };
        // SAFETY: Static class name and valid wndproc.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(UiError::WindowInitFailed(format!(
                    "RegisterClassExW(DesktopAnchor) failed with error {err:?}"
                )));
            }
        }

        // Invisible 0x0 tool window used strictly as a Z-order anchor for Win+D recovery.
        // SAFETY: Class registered above on this UI thread.
        unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                ANCHOR_WINDOW_CLASS,
                w!("DesktopWidgetsDesktopAnchor"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                hinstance,
                None,
            )
        }
        .map_err(|e| {
            UiError::WindowInitFailed(format!("failed to create desktop anchor window: {e}"))
        })
    }

    unsafe extern "system" fn anchor_wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        // SAFETY: Standard Win32 default window procedure.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

