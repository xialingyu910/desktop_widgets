/// Fixed logical width of the **Compact View** card in DIPs.
pub const COMPACT_CARD_WIDTH_DIP: f32 = 288.0;

/// Initial empty-card height in DIPs used by placement helpers when no layout is computed yet.
#[allow(dead_code)]
pub const COMPACT_CARD_DEFAULT_HEIGHT_DIP: f32 = 160.0;

/// Outer rounded corner radius of the **Compact View** card in DIPs.
pub const COMPACT_CARD_CORNER_RADIUS_DIP: f32 = 12.0;

/// Outer border stroke thickness of the **Compact View** card in DIPs.
pub const COMPACT_CARD_BORDER_WIDTH_DIP: f32 = 1.0;

/// Fixed logical width of the **Detail View** floating window in DIPs.
pub const DETAIL_WINDOW_WIDTH_DIP: f32 = 600.0;

/// Fixed logical height of the **Detail View** floating window in DIPs.
pub const DETAIL_WINDOW_HEIGHT_DIP: f32 = 430.0;

/// Outer rounded corner radius of the **Detail View** card in DIPs.
pub const DETAIL_WINDOW_CORNER_RADIUS_DIP: f32 = 12.0;

/// Outer border stroke thickness of the **Detail View** card in DIPs.
pub const DETAIL_WINDOW_BORDER_WIDTH_DIP: f32 = 1.0;

/// Height of the draggable **Detail View** header bar in DIPs.
pub const DETAIL_HEADER_HEIGHT_DIP: f32 = 44.0;

/// Square size of the **Detail View** close (`×`) button in DIPs.
pub const DETAIL_CLOSE_BUTTON_SIZE_DIP: f32 = 28.0;

/// Right margin of the **Detail View** close (`×`) button inside the header in DIPs.
pub const DETAIL_CLOSE_BUTTON_MARGIN_RIGHT_DIP: f32 = 10.0;

/// Window and header title for the **Detail View** floating window.
pub const DETAIL_WINDOW_TITLE: &str = "硬件详细信息";

/// Win32 virtual-key code for `Escape` (`VK_ESCAPE`), shared across pure controller and Win32 code.
#[allow(dead_code)]
pub const VK_ESCAPE_CODE: u16 = 0x1B;

/// Win32 virtual-key code for `PageUp` (`VK_PRIOR`), used to scroll the **Detail View** pane up.
#[allow(dead_code)]
pub const VK_PRIOR_CODE: u16 = 0x21;

/// Win32 virtual-key code for `PageDown` (`VK_NEXT`), used to scroll the **Detail View** pane down.
#[allow(dead_code)]
pub const VK_NEXT_CODE: u16 = 0x22;

/// Win32 virtual-key code for `Up Arrow` (`VK_UP`), used to step to the previous **Detail Category**.
#[allow(dead_code)]
pub const VK_UP_CODE: u16 = 0x26;

/// Win32 virtual-key code for `Down Arrow` (`VK_DOWN`), used to step to the next **Detail Category**.
#[allow(dead_code)]
pub const VK_DOWN_CODE: u16 = 0x28;

/// Standard Win32 `WM_MOUSEWHEEL` notch delta (`WHEEL_DELTA = 120`).
pub const WHEEL_DELTA: i16 = 120;

/// Inset from the primary monitor work-area top-right corner for **Fallback Placement** in DIPs.
pub const FALLBACK_INSET_DIP: f32 = 16.0;

/// Win32 `SPI_SETWORKAREA` (`0x002F`) action carried in `WM_SETTINGCHANGE`'s `wParam` when
/// monitor work areas change (e.g. taskbar resize, move, or auto-hide toggle).
pub const SPI_SETWORKAREA_WPARAM: usize = 0x002F;

/// Classification of a `WM_SETTINGCHANGE` broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingChangeKind {
    /// Monitor work-area change (`SPI_SETWORKAREA`); re-resolve **Display Anchor** placement.
    WorkArea,
    /// System theme or other settings change (e.g. `wParam == 0`, `ImmersiveColorSet`).
    ThemeOrOther,
}

/// Classifies a `WM_SETTINGCHANGE` `wParam` into [`SettingChangeKind`].
pub const fn classify_setting_change(wparam: usize) -> SettingChangeKind {
    if wparam == SPI_SETWORKAREA_WPARAM {
        SettingChangeKind::WorkArea
    } else {
        SettingChangeKind::ThemeOrOther
    }
}

/// Reserved custom `WM_APP + N` message table shared across `desktop_ui` slices (#40–#48).
#[allow(dead_code)]
pub(crate) mod msg {
    const WM_APP_BASE: u32 = 0x8000;
    pub const WM_WAKEUP_SNAPSHOT: u32 = WM_APP_BASE + 1;
    pub const WM_WAKEUP_INVENTORY: u32 = WM_APP_BASE + 2;
    pub const WM_WAKEUP_AUTOSTART: u32 = WM_APP_BASE + 3;
    pub const WM_WAKEUP_TRAY_NOTICE: u32 = WM_APP_BASE + 4;
    pub const WM_WAKEUP_REVEAL: u32 = WM_APP_BASE + 5;
    pub const WM_WAKEUP_EXIT: u32 = WM_APP_BASE + 6;
    pub const WM_TRAY_CALLBACK: u32 = WM_APP_BASE + 20;
}

/// Reserved Win32 timer IDs shared across `desktop_ui` slices (#43, #45).
#[allow(dead_code)]
pub(crate) mod timer {
    pub const TRAY_RETRY: usize = 1;
    pub const REVEAL_HIGHLIGHT: usize = 2;
}

/// Monitor work area rectangle in physical screen pixels (`[left, right) x [top, bottom)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkAreaRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Window position and dimensions in physical screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    pub const fn right(&self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub const fn from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            x: left,
            y: top,
            width: right.saturating_sub(left),
            height: bottom.saturating_sub(top),
        }
    }

    pub const fn to_work_area(self) -> WorkAreaRect {
        WorkAreaRect {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

/// Converts logical DIPs to physical pixels at the given monitor DPI (`96` = 100%).
pub fn dip_to_px(dip: f32, dpi: u32) -> i32 {
    let effective_dpi = dpi.max(1) as f32;
    (dip * effective_dpi / 96.0).round() as i32
}

/// Converts physical pixels to logical DIPs at the given monitor DPI (`96` = 100%).
pub fn px_to_dip(px: i32, dpi: u32) -> f32 {
    let effective_dpi = dpi.max(1) as f32;
    px as f32 * 96.0 / effective_dpi
}

/// Computes the **Fallback Placement** pixel rectangle: top-right of the primary work area
/// with a `16 DIP` inset from the top and right edges, clamped so the top-left remains
/// inside the work area on narrow or short displays.
pub fn fallback_placement_rect(
    work_area: WorkAreaRect,
    card_width_dip: f32,
    card_height_dip: f32,
    dpi: u32,
) -> PixelRect {
    let width = dip_to_px(card_width_dip, dpi).max(1);
    let height = dip_to_px(card_height_dip, dpi).max(1);
    let inset = dip_to_px(FALLBACK_INSET_DIP, dpi);

    let x = work_area
        .right
        .saturating_sub(inset)
        .saturating_sub(width)
        .max(work_area.left);
    let max_y = work_area.bottom.saturating_sub(height).max(work_area.top);
    let y = work_area.top.saturating_add(inset).min(max_y);

    PixelRect {
        x,
        y,
        width,
        height,
    }
}

/// Returns the **Detail View** top header bar bounds in client-area DIPs.
pub fn detail_header_rect() -> crate::compact_layout::DipRect {
    crate::compact_layout::DipRect::new(0.0, 0.0, DETAIL_WINDOW_WIDTH_DIP, DETAIL_HEADER_HEIGHT_DIP)
}

/// Returns the **Detail View** close (`×`) button bounds in client-area DIPs.
pub fn detail_close_button_rect() -> crate::compact_layout::DipRect {
    let x = DETAIL_WINDOW_WIDTH_DIP
        - DETAIL_CLOSE_BUTTON_MARGIN_RIGHT_DIP
        - DETAIL_CLOSE_BUTTON_SIZE_DIP;
    let y = (DETAIL_HEADER_HEIGHT_DIP - DETAIL_CLOSE_BUTTON_SIZE_DIP) * 0.5;
    crate::compact_layout::DipRect::new(
        x,
        y,
        DETAIL_CLOSE_BUTTON_SIZE_DIP,
        DETAIL_CLOSE_BUTTON_SIZE_DIP,
    )
}

/// Computes a centered physical pixel rectangle of `width_dip × height_dip` inside `work_area`
/// at `dpi`, clamping the top-left origin inside `work_area` when the display is smaller than
/// the window.
pub fn center_rect_in_work_area(
    work_area: WorkAreaRect,
    width_dip: f32,
    height_dip: f32,
    dpi: u32,
) -> PixelRect {
    let width = dip_to_px(width_dip, dpi).max(1);
    let height = dip_to_px(height_dip, dpi).max(1);
    let wa_w = work_area.right.saturating_sub(work_area.left);
    let wa_h = work_area.bottom.saturating_sub(work_area.top);

    let centered_x = work_area
        .left
        .saturating_add(wa_w.saturating_sub(width) / 2);
    let centered_y = work_area
        .top
        .saturating_add(wa_h.saturating_sub(height) / 2);

    let max_x = work_area.right.saturating_sub(width).max(work_area.left);
    let max_y = work_area.bottom.saturating_sub(height).max(work_area.top);

    PixelRect {
        x: centered_x.clamp(work_area.left, max_x),
        y: centered_y.clamp(work_area.top, max_y),
        width,
        height,
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use std::cell::Cell;
    use std::ptr;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use contracts::DisplayAnchor;
    use windows::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
        RECT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT, ScreenToClient};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Power::{
        HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
        UnregisterPowerSettingNotification,
    };
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
    };
    use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_MENU, VK_NEXT, VK_PRIOR,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        ChangeWindowMessageFilterEx, CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW,
        DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, GetWindowRect, HTCLIENT,
        IDC_ARROW, IsIconic, IsWindow, KillTimer, LoadCursorW, MA_NOACTIVATE, MSGFLT_ALLOW,
        PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE,
        RegisterClassExW, RegisterWindowMessageW, SC_KEYMENU, SC_MAXIMIZE, SC_MINIMIZE,
        SC_MOUSEMENU, SC_SIZE, SPI_SETWORKAREA, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
        SetWindowPos, ShowWindow, WHEEL_DELTA as WIN32_WHEEL_DELTA, WINDOWPOS, WM_CLOSE,
        WM_CONTEXTMENU, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION,
        WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_LBUTTONUP,
        WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WM_MOVING, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
        WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONUP,
        WM_SETTINGCHANGE, WM_SYSCOMMAND, WM_TIMER, WM_WINDOWPOSCHANGING, WM_WTSSESSION_CHANGE,
        WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };
    use windows::core::{PCWSTR, w};

    use super::{
        DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_WIDTH_DIP, PixelRect, SPI_SETWORKAREA_WPARAM,
        SettingChangeKind, VK_NEXT_CODE, VK_PRIOR_CODE, WHEEL_DELTA, classify_setting_change,
        dip_to_px, msg,
    };
    use crate::UiError;
    use crate::host::WakeupMessage;
    use crate::placement::{MonitorDescriptor, ResolvedPlacement, resolve_placement};

    const _: () = assert!(SPI_SETWORKAREA.0 as usize == SPI_SETWORKAREA_WPARAM);
    const _: () = assert!(VK_PRIOR.0 == VK_PRIOR_CODE);
    const _: () = assert!(VK_NEXT.0 == VK_NEXT_CODE);
    const _: () = assert!(WIN32_WHEEL_DELTA as i16 == WHEEL_DELTA);

    pub(crate) const HOST_WINDOW_CLASS: PCWSTR = w!("DesktopWidgetsHostWindow");
    pub(crate) const COMPACT_WINDOW_CLASS: PCWSTR = w!("DesktopWidgetsCompactWindow");
    pub(crate) const DETAIL_WINDOW_CLASS: PCWSTR = w!("DesktopWidgetsDetailWindow");

    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

    /// Typed Win32 window events dispatched from `host_wnd_proc` and `compact_wnd_proc`
    /// into [`crate::host`].
    ///
    /// Downstream slices (#44–#48) extend this enum without changing [`HostDispatchTrampoline`].
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Win32WindowEvent {
        Wakeup(WakeupMessage),
        CompactLeftClick {
            x_dip: f32,
            y_dip: f32,
        },
        CompactHitTest {
            x_dip: f32,
            y_dip: f32,
        },
        CompactContextMenu {
            screen_x: i32,
            screen_y: i32,
        },
        EnterSizeMove {
            rect_px: PixelRect,
        },
        Moving {
            rect_ptr: *mut RECT,
            alt_pressed: bool,
        },
        ExitSizeMove {
            rect_px: PixelRect,
        },
        DpiChanged {
            new_dpi: u32,
            suggested_rect_px: PixelRect,
        },
        DisplayChange,
        WorkAreaChange,
        SettingChange,
        TrayLeftClick,
        TrayContextMenu {
            screen_x: i32,
            screen_y: i32,
        },
        TaskbarCreated,
        Timer {
            timer_id: usize,
        },
        EndSession {
            ending: bool,
        },
        SessionLockChanged {
            locked: bool,
        },
        PowerSuspendChanged {
            suspended: bool,
        },
        DisplayPowerChanged {
            off: bool,
        },
        DeviceChange,
        DetailHitTest {
            x_dip: f32,
            y_dip: f32,
        },
        DetailLeftClick {
            x_dip: f32,
            y_dip: f32,
        },
        DetailKeyDown {
            vkey: u16,
        },
        DetailMouseWheel {
            delta: i16,
        },
        DetailCloseRequested,
        DetailDpiChanged {
            dpi: u32,
            suggested_rect: PixelRect,
        },
    }

    /// Type-erased callback trampoline stored in `host_hwnd` and `compact_hwnd`'s `GWLP_USERDATA`
    /// for the duration of the Win32 message loop.
    pub(crate) struct HostDispatchTrampoline {
        pub(crate) on_event: unsafe fn(*const (), Win32WindowEvent) -> Option<LRESULT>,
        pub(crate) ctx: *const (),
    }

    /// Owns the hidden top-level host `HWND`, the **Compact View** top-level `HWND`, and the
    /// on-demand **Detail View** floating `HWND`.
    pub(crate) struct HostWindows {
        hinstance: HINSTANCE,
        host_hwnd: HWND,
        compact_hwnd: HWND,
        detail_hwnd: HWND,
        detail_rect: PixelRect,
        detail_dpi: u32,
        detail_hwnd_tracker: Rc<Cell<HWND>>,
        active_trampoline: Rc<Cell<*const HostDispatchTrampoline>>,
        placement: PixelRect,
        dpi: u32,
        wts_registered: bool,
        power_notify: Option<HPOWERNOTIFY>,
    }

    impl HostWindows {
        pub(crate) fn create(
            saved_anchor: Option<&DisplayAnchor>,
            card_width_dip: f32,
            card_height_dip: f32,
        ) -> Result<(Self, Vec<MonitorDescriptor>, ResolvedPlacement), UiError> {
            enable_per_monitor_dpi_awareness();
            let taskbar_created_msg = register_taskbar_created_message();

            let hinstance = current_hinstance()?;
            register_window_class(hinstance, HOST_WINDOW_CLASS, Some(host_wnd_proc))?;
            register_window_class(hinstance, COMPACT_WINDOW_CLASS, Some(compact_wnd_proc))?;
            register_window_class(hinstance, DETAIL_WINDOW_CLASS, Some(detail_wnd_proc))?;

            // Hidden top-level host window (NOT HWND_MESSAGE, so system broadcasts like
            // TaskbarCreated, WM_SETTINGCHANGE, WM_DISPLAYCHANGE, WM_POWERBROADCAST are delivered).
            // SAFETY: Class is registered above with valid `hinstance` and no parent/menu.
            let host_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    HOST_WINDOW_CLASS,
                    w!("DesktopWidgetsHost"),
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
            .map_err(|e| UiError::WindowInitFailed(format!("failed to create host window: {e}")))?;

            if taskbar_created_msg != 0 {
                // Allow TaskbarCreated even if the process runs at a higher integrity level than explorer.exe.
                // SAFETY: `host_hwnd` is valid on this thread.
                let _ = unsafe {
                    ChangeWindowMessageFilterEx(host_hwnd, taskbar_created_msg, MSGFLT_ALLOW, None)
                };
            }

            let monitors = crate::placement::win32::enumerate_monitors();
            let mut resolved =
                resolve_placement(&monitors, saved_anchor, (card_width_dip, card_height_dip));

            // Compact View top-level window: WS_POPUP (no WS_MINIMIZEBOX), tool window, no-activate,
            // no GDI redirection bitmap (DirectComposition owns presentation).
            // SAFETY: Class is registered above; coordinates come from resolved monitor placement.
            let compact_hwnd = match unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                    COMPACT_WINDOW_CLASS,
                    w!("DesktopWidgetsCompact"),
                    WS_POPUP,
                    resolved.rect_px.x,
                    resolved.rect_px.y,
                    resolved.rect_px.width,
                    resolved.rect_px.height,
                    None,
                    None,
                    hinstance,
                    None,
                )
            } {
                Ok(hwnd) => hwnd,
                Err(e) => {
                    // Clean up the already-created host window before failing.
                    // SAFETY: `host_hwnd` was created on this thread moments ago.
                    let _ = unsafe { DestroyWindow(host_hwnd) };
                    return Err(UiError::WindowInitFailed(format!(
                        "failed to create compact view window: {e}"
                    )));
                }
            };

            // SAFETY: `compact_hwnd` is a valid HWND created on this thread.
            let window_dpi = unsafe { GetDpiForWindow(compact_hwnd) };
            if window_dpi > 0 && window_dpi != resolved.dpi {
                let adjusted_w = dip_to_px(card_width_dip, window_dpi).max(1);
                let adjusted_h = dip_to_px(card_height_dip, window_dpi).max(1);
                resolved.dpi = window_dpi;
                resolved.rect_px.width = adjusted_w;
                resolved.rect_px.height = adjusted_h;
                // SAFETY: Re-syncing window size with the actual window DPI before first present.
                let _ = unsafe {
                    SetWindowPos(
                        compact_hwnd,
                        None,
                        resolved.rect_px.x,
                        resolved.rect_px.y,
                        resolved.rect_px.width,
                        resolved.rect_px.height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }

            // Register session lock/unlock and console display power notifications on `host_hwnd`.
            // SAFETY: `host_hwnd` is a valid top-level window on this UI thread.
            let wts_registered =
                match unsafe { WTSRegisterSessionNotification(host_hwnd, NOTIFY_FOR_THIS_SESSION) }
                {
                    Ok(()) => true,
                    Err(e) => {
                        log::warn!("WTSRegisterSessionNotification failed: {e}");
                        false
                    }
                };
            // SAFETY: `host_hwnd` is a valid window handle; `GUID_CONSOLE_DISPLAY_STATE` is a static GUID.
            let power_notify = match unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(host_hwnd.0),
                    &GUID_CONSOLE_DISPLAY_STATE,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            } {
                Ok(handle) => Some(handle),
                Err(e) => {
                    log::warn!(
                        "RegisterPowerSettingNotification(GUID_CONSOLE_DISPLAY_STATE) failed: {e}"
                    );
                    None
                }
            };

            let windows = Self {
                hinstance,
                host_hwnd,
                compact_hwnd,
                detail_hwnd: HWND(ptr::null_mut()),
                detail_rect: PixelRect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                detail_dpi: 96,
                detail_hwnd_tracker: Rc::new(Cell::new(HWND(ptr::null_mut()))),
                active_trampoline: Rc::new(Cell::new(ptr::null())),
                placement: resolved.rect_px,
                dpi: resolved.dpi,
                wts_registered,
                power_notify,
            };
            Ok((windows, monitors, resolved))
        }

        pub(crate) fn detail_hwnd_tracker(&self) -> Rc<Cell<HWND>> {
            Rc::clone(&self.detail_hwnd_tracker)
        }

        pub(crate) fn active_trampoline_cell(&self) -> Rc<Cell<*const HostDispatchTrampoline>> {
            Rc::clone(&self.active_trampoline)
        }

        pub(crate) fn detail_window_info(&self) -> Option<(HWND, PixelRect, u32)> {
            if self.detail_hwnd.0.is_null() {
                return None;
            }
            Some((self.detail_hwnd, self.detail_rect, self.detail_dpi))
        }

        /// Creates the independent top-level **Detail View** window (`WS_POPUP`, no owner,
        /// `WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP`) initially hidden so the first
        /// DirectComposition frame presents before showing.
        pub(crate) fn create_detail_window(
            &mut self,
            rect_px: PixelRect,
            dpi: u32,
        ) -> Result<(HWND, PixelRect, u32), UiError> {
            self.destroy_detail_window();

            let mut final_rect = PixelRect {
                x: rect_px.x,
                y: rect_px.y,
                width: rect_px.width.max(1),
                height: rect_px.height.max(1),
            };
            let mut final_dpi = dpi.max(96);

            // SAFETY: `DETAIL_WINDOW_CLASS` is registered on `self.hinstance`; no owner HWND
            // ensures Detail View is independent in taskbar and Alt+Tab.
            let detail_hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                    DETAIL_WINDOW_CLASS,
                    w!("硬件详细信息"),
                    WS_POPUP,
                    final_rect.x,
                    final_rect.y,
                    final_rect.width,
                    final_rect.height,
                    None,
                    None,
                    self.hinstance,
                    None,
                )
            }
            .map_err(|e| {
                UiError::WindowInitFailed(format!("failed to create detail view window: {e}"))
            })?;

            // Re-sync size if Windows assigned a different monitor DPI to the newly created HWND.
            // SAFETY: `detail_hwnd` was just created on this UI thread.
            let window_dpi = unsafe { GetDpiForWindow(detail_hwnd) };
            if window_dpi > 0 && window_dpi != final_dpi {
                let new_w = dip_to_px(DETAIL_WINDOW_WIDTH_DIP, window_dpi).max(1);
                let new_h = dip_to_px(DETAIL_WINDOW_HEIGHT_DIP, window_dpi).max(1);
                let center_x = final_rect.x + final_rect.width / 2;
                let center_y = final_rect.y + final_rect.height / 2;
                final_rect = PixelRect {
                    x: center_x - new_w / 2,
                    y: center_y - new_h / 2,
                    width: new_w,
                    height: new_h,
                };
                final_dpi = window_dpi;
                // SAFETY: Re-syncing hidden window rect with actual monitor DPI before first render.
                let _ = unsafe {
                    SetWindowPos(
                        detail_hwnd,
                        None,
                        final_rect.x,
                        final_rect.y,
                        final_rect.width,
                        final_rect.height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }

            let trampoline = self.active_trampoline.get();
            if !trampoline.is_null() {
                // SAFETY: `trampoline` is live for the duration of `run_event_loop` and cleared
                // on both `destroy_detail_window` and `DispatchTrampolineGuard::drop`.
                unsafe {
                    SetWindowLongPtrW(detail_hwnd, GWLP_USERDATA, trampoline as isize);
                }
            }

            self.detail_hwnd = detail_hwnd;
            self.detail_rect = final_rect;
            self.detail_dpi = final_dpi;
            self.detail_hwnd_tracker.set(detail_hwnd);
            Ok((detail_hwnd, final_rect, final_dpi))
        }

        /// Shows (or restores if minimized) and issues a single `SetForegroundWindow` call on the
        /// open **Detail View** window without using `AttachThreadInput`.
        pub(crate) fn focus_detail_window(&self) {
            if self.detail_hwnd.0.is_null() {
                return;
            }
            // SAFETY: `detail_hwnd` belongs to this UI thread.
            unsafe {
                if !IsWindow(self.detail_hwnd).as_bool() {
                    return;
                }
                let cmd = if IsIconic(self.detail_hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                };
                let _ = ShowWindow(self.detail_hwnd, cmd);
                let _ = SetForegroundWindow(self.detail_hwnd);
            }
        }

        /// Applies a `WM_DPICHANGED` rectangle and DPI to the open **Detail View** window.
        pub(crate) fn apply_detail_placement(
            &mut self,
            rect: PixelRect,
            dpi: u32,
        ) -> (u32, u32, u32) {
            let clamped = PixelRect {
                x: rect.x,
                y: rect.y,
                width: rect.width.max(1),
                height: rect.height.max(1),
            };
            let effective_dpi = dpi.max(96);
            self.detail_dpi = effective_dpi;
            if clamped != self.detail_rect {
                self.detail_rect = clamped;
                if !self.detail_hwnd.0.is_null() {
                    // SAFETY: `detail_hwnd` belongs to this UI thread.
                    let _ = unsafe {
                        SetWindowPos(
                            self.detail_hwnd,
                            None,
                            clamped.x,
                            clamped.y,
                            clamped.width,
                            clamped.height,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
            }
            (clamped.width as u32, clamped.height as u32, effective_dpi)
        }

        /// Immediately destroys the **Detail View** `HWND` if currently open.
        pub(crate) fn destroy_detail_window(&mut self) {
            self.detail_hwnd_tracker.set(HWND(ptr::null_mut()));
            destroy_hwnd_if_valid(&mut self.detail_hwnd);
        }

        pub(crate) fn host_hwnd(&self) -> HWND {
            self.host_hwnd
        }

        pub(crate) fn compact_hwnd(&self) -> HWND {
            self.compact_hwnd
        }

        pub(crate) fn placement(&self) -> PixelRect {
            self.placement
        }

        pub(crate) fn dpi(&self) -> u32 {
            self.dpi
        }

        pub(crate) fn show_compact_no_activate(&self) {
            if !self.compact_hwnd.0.is_null() {
                // SAFETY: `compact_hwnd` belongs to this UI thread; SW_SHOWNOACTIVATE never steals focus.
                let _ = unsafe { ShowWindow(self.compact_hwnd, SW_SHOWNOACTIVATE) };
            }
        }

        pub(crate) fn hide_compact(&self) {
            if !self.compact_hwnd.0.is_null() {
                // SAFETY: `compact_hwnd` belongs to this UI thread.
                let _ = unsafe { ShowWindow(self.compact_hwnd, SW_HIDE) };
            }
        }

        pub(crate) fn start_timer(&self, timer_id: usize, interval_ms: u32) {
            if !self.host_hwnd.0.is_null() {
                // SAFETY: `host_hwnd` belongs to this UI thread; `SetTimer` replaces an existing timer with the same ID.
                let _ = unsafe { SetTimer(self.host_hwnd, timer_id, interval_ms, None) };
            }
        }

        pub(crate) fn stop_timer(&self, timer_id: usize) {
            if !self.host_hwnd.0.is_null() {
                // SAFETY: `host_hwnd` belongs to this UI thread.
                let _ = unsafe { KillTimer(self.host_hwnd, timer_id) };
            }
        }

        /// Resizes the **Compact View** window to match updated logical DIP dimensions, keeping
        /// the current top-left anchor intact. Returns the resulting `(width_px, height_px, dpi)`.
        pub(crate) fn resize_compact(
            &mut self,
            width_dip: f32,
            height_dip: f32,
        ) -> (u32, u32, u32) {
            let new_w = dip_to_px(width_dip, self.dpi).max(1);
            let new_h = dip_to_px(height_dip, self.dpi).max(1);
            if new_w != self.placement.width || new_h != self.placement.height {
                self.placement.width = new_w;
                self.placement.height = new_h;
                if !self.compact_hwnd.0.is_null() {
                    // SAFETY: `compact_hwnd` belongs to this UI thread.
                    let _ = unsafe {
                        SetWindowPos(
                            self.compact_hwnd,
                            None,
                            0,
                            0,
                            new_w,
                            new_h,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
            }
            (
                self.placement.width as u32,
                self.placement.height as u32,
                self.dpi,
            )
        }

        /// Moves and resizes the **Compact View** window to an exact physical pixel rectangle and DPI
        /// without activating it or changing its Z-order.
        pub(crate) fn apply_placement(&mut self, rect: PixelRect, dpi: u32) -> (u32, u32, u32) {
            let clamped_rect = PixelRect {
                x: rect.x,
                y: rect.y,
                width: rect.width.max(1),
                height: rect.height.max(1),
            };
            self.dpi = dpi.max(96);
            if clamped_rect != self.placement {
                self.placement = clamped_rect;
                if !self.compact_hwnd.0.is_null() {
                    // SAFETY: `compact_hwnd` belongs to this UI thread.
                    let _ = unsafe {
                        SetWindowPos(
                            self.compact_hwnd,
                            None,
                            clamped_rect.x,
                            clamped_rect.y,
                            clamped_rect.width,
                            clamped_rect.height,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
            }
            (
                self.placement.width as u32,
                self.placement.height as u32,
                self.dpi,
            )
        }

        /// Synchronizes tracked placement after Win32 itself moved the window (e.g. during dragging).
        pub(crate) fn sync_observed_rect(&mut self, rect: PixelRect) {
            self.placement = rect;
        }

        /// Attaches a scoped dispatch trampoline pointer to `host_hwnd`, `compact_hwnd`, and any
        /// dynamically opened **Detail View** window for the duration of the message loop.
        ///
        /// Takes raw `Copy` window handles and tracker cells rather than `&self` so callers can
        /// move `&mut HostWindows` into the loop context without aliasing references.
        ///
        /// # Safety
        /// `trampoline` must remain valid until the returned guard is dropped.
        pub(crate) unsafe fn attach_dispatch_trampoline_for_hwnds(
            host_hwnd: HWND,
            compact_hwnd: HWND,
            detail_hwnd_tracker: Rc<Cell<HWND>>,
            active_trampoline: Rc<Cell<*const HostDispatchTrampoline>>,
            trampoline: *const HostDispatchTrampoline,
        ) -> DispatchTrampolineGuard {
            active_trampoline.set(trampoline);
            // SAFETY: Both HWNDs are valid on this UI thread.
            unsafe {
                SetWindowLongPtrW(host_hwnd, GWLP_USERDATA, trampoline as isize);
                SetWindowLongPtrW(compact_hwnd, GWLP_USERDATA, trampoline as isize);
                let detail_hwnd = detail_hwnd_tracker.get();
                if !detail_hwnd.0.is_null() && IsWindow(detail_hwnd).as_bool() {
                    SetWindowLongPtrW(detail_hwnd, GWLP_USERDATA, trampoline as isize);
                }
            }
            DispatchTrampolineGuard {
                host_hwnd,
                compact_hwnd,
                detail_hwnd_tracker,
                active_trampoline,
            }
        }

        pub(crate) fn destroy(&mut self) {
            self.destroy_detail_window();
            if let Some(handle) = self.power_notify.take() {
                // SAFETY: `handle` was returned by `RegisterPowerSettingNotification` for `host_hwnd`.
                let _ = unsafe { UnregisterPowerSettingNotification(handle) };
            }
            if self.wts_registered {
                self.wts_registered = false;
                if !self.host_hwnd.0.is_null() {
                    // SAFETY: Unregister WTS notification while `host_hwnd` is still valid.
                    unsafe {
                        if IsWindow(self.host_hwnd).as_bool() {
                            let _ = WTSUnRegisterSessionNotification(self.host_hwnd);
                        }
                    }
                }
            }
            destroy_hwnd_if_valid(&mut self.compact_hwnd);
            destroy_hwnd_if_valid(&mut self.host_hwnd);
        }
    }

    impl Drop for HostWindows {
        fn drop(&mut self) {
            self.destroy();
        }
    }

    pub(crate) struct DispatchTrampolineGuard {
        host_hwnd: HWND,
        compact_hwnd: HWND,
        detail_hwnd_tracker: Rc<Cell<HWND>>,
        active_trampoline: Rc<Cell<*const HostDispatchTrampoline>>,
    }

    impl Drop for DispatchTrampolineGuard {
        fn drop(&mut self) {
            self.active_trampoline.set(ptr::null());
            let detail_hwnd = self.detail_hwnd_tracker.get();
            for hwnd in [detail_hwnd, self.compact_hwnd, self.host_hwnd] {
                if !hwnd.0.is_null() {
                    // SAFETY: Clears `GWLP_USERDATA` before the stack trampoline goes out of scope.
                    unsafe {
                        if IsWindow(hwnd).as_bool() {
                            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        }
                    }
                }
            }
        }
    }

    fn destroy_hwnd_if_valid(slot: &mut HWND) {
        let hwnd = *slot;
        *slot = HWND(ptr::null_mut());
        if hwnd.0.is_null() {
            return;
        }
        // SAFETY: Called on the owning UI thread; clear userdata first so WM_DESTROY/WM_NCDESTROY
        // cannot dereference freed pointers.
        unsafe {
            if IsWindow(hwnd).as_bool() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    fn enable_per_monitor_dpi_awareness() {
        // SAFETY: Safe process-level DPI awareness call; returns E_ACCESSDENIED if already set.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }

    fn register_taskbar_created_message() -> u32 {
        let cached = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
        if cached != 0 {
            return cached;
        }
        // SAFETY: Static NUL-terminated literal.
        let registered = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        if registered != 0 {
            TASKBAR_CREATED_MSG.store(registered, Ordering::Release);
        }
        registered
    }

    fn current_hinstance() -> Result<HINSTANCE, UiError> {
        // SAFETY: Passing `None` retrieves the current executable module handle.
        let hmodule = unsafe { GetModuleHandleW(None) }
            .map_err(|e| UiError::WindowInitFailed(format!("GetModuleHandleW failed: {e}")))?;
        Ok(hmodule.into())
    }

    fn register_window_class(
        hinstance: HINSTANCE,
        class_name: PCWSTR,
        wnd_proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
    ) -> Result<(), UiError> {
        // SAFETY: Loading standard system arrow cursor.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: wnd_proc,
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: class_name,
            ..Default::default()
        };

        // SAFETY: `wc` is fully initialized with valid static `class_name` and `wnd_proc`.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            // SAFETY: Immediately reading thread-local last Win32 error after RegisterClassExW failure.
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(UiError::WindowInitFailed(format!(
                    "RegisterClassExW failed with error {err:?}"
                )));
            }
        }
        Ok(())
    }

    fn query_window_rect(hwnd: HWND) -> PixelRect {
        let mut rect = RECT::default();
        // SAFETY: Standard read-only Win32 window rect query on this UI thread.
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            PixelRect::from_ltrb(rect.left, rect.top, rect.right, rect.bottom)
        } else {
            PixelRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }
        }
    }

    fn cursor_screen_pos() -> (i32, i32) {
        let mut pt = POINT::default();
        // SAFETY: Standard read-only Win32 cursor query.
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            (pt.x, pt.y)
        } else {
            (0, 0)
        }
    }

    unsafe fn dispatch_trampoline(hwnd: HWND, event: Win32WindowEvent) -> Option<LRESULT> {
        // SAFETY: `GWLP_USERDATA` is either 0 or points to a live `HostDispatchTrampoline`
        // on the UI thread stack guarded by `DispatchTrampolineGuard`.
        let ptr =
            unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const HostDispatchTrampoline;
        if ptr.is_null() {
            return None;
        }
        unsafe {
            let trampoline = &*ptr;
            (trampoline.on_event)(trampoline.ctx, event)
        }
    }

    pub(crate) fn wakeup_to_win32_msg(msg_kind: WakeupMessage) -> u32 {
        match msg_kind {
            WakeupMessage::Snapshot => msg::WM_WAKEUP_SNAPSHOT,
            WakeupMessage::Inventory => msg::WM_WAKEUP_INVENTORY,
            WakeupMessage::Autostart => msg::WM_WAKEUP_AUTOSTART,
            WakeupMessage::TrayNotice => msg::WM_WAKEUP_TRAY_NOTICE,
            WakeupMessage::Reveal => msg::WM_WAKEUP_REVEAL,
            WakeupMessage::Exit => msg::WM_WAKEUP_EXIT,
        }
    }

    fn win32_msg_to_wakeup(message: u32) -> Option<WakeupMessage> {
        match message {
            msg::WM_WAKEUP_SNAPSHOT => Some(WakeupMessage::Snapshot),
            msg::WM_WAKEUP_INVENTORY => Some(WakeupMessage::Inventory),
            msg::WM_WAKEUP_AUTOSTART => Some(WakeupMessage::Autostart),
            msg::WM_WAKEUP_TRAY_NOTICE => Some(WakeupMessage::TrayNotice),
            msg::WM_WAKEUP_REVEAL => Some(WakeupMessage::Reveal),
            msg::WM_WAKEUP_EXIT => Some(WakeupMessage::Exit),
            _ => None,
        }
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if let Some(wakeup) = win32_msg_to_wakeup(message) {
            unsafe {
                let _ = dispatch_trampoline(hwnd, Win32WindowEvent::Wakeup(wakeup));
            }
            return LRESULT(0);
        }

        let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
        if taskbar_msg != 0 && message == taskbar_msg {
            unsafe {
                let _ = dispatch_trampoline(hwnd, Win32WindowEvent::TaskbarCreated);
            }
            return LRESULT(0);
        }

        match message {
            msg::WM_TRAY_CALLBACK => {
                let tray_msg = (lparam.0 as u32) & 0xFFFF;
                match tray_msg {
                    WM_LBUTTONUP => unsafe {
                        let _ = dispatch_trampoline(hwnd, Win32WindowEvent::TrayLeftClick);
                    },
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        let (screen_x, screen_y) = cursor_screen_pos();
                        unsafe {
                            let _ = dispatch_trampoline(
                                hwnd,
                                Win32WindowEvent::TrayContextMenu { screen_x, screen_y },
                            );
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                unsafe {
                    let _ =
                        dispatch_trampoline(hwnd, Win32WindowEvent::Timer { timer_id: wparam.0 });
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::DisplayChange);
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let event = match classify_setting_change(wparam.0) {
                    SettingChangeKind::WorkArea => Win32WindowEvent::WorkAreaChange,
                    SettingChangeKind::ThemeOrOther => Win32WindowEvent::SettingChange,
                };
                unsafe {
                    let _ = dispatch_trampoline(hwnd, event);
                }
                LRESULT(0)
            }
            WM_ENDSESSION => {
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::EndSession {
                            ending: wparam.0 != 0,
                        },
                    );
                }
                LRESULT(0)
            }
            WM_WTSSESSION_CHANGE => {
                let locked = match wparam.0 as u32 {
                    WTS_SESSION_LOCK => Some(true),
                    WTS_SESSION_UNLOCK => Some(false),
                    _ => None,
                };
                if let Some(locked) = locked {
                    unsafe {
                        let _ = dispatch_trampoline(
                            hwnd,
                            Win32WindowEvent::SessionLockChanged { locked },
                        );
                    }
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                match wparam.0 as u32 {
                    PBT_APMSUSPEND => unsafe {
                        let _ = dispatch_trampoline(
                            hwnd,
                            Win32WindowEvent::PowerSuspendChanged { suspended: true },
                        );
                    },
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => unsafe {
                        let _ = dispatch_trampoline(
                            hwnd,
                            Win32WindowEvent::PowerSuspendChanged { suspended: false },
                        );
                    },
                    PBT_POWERSETTINGCHANGE => {
                        let setting_ptr = lparam.0 as *const POWERBROADCAST_SETTING;
                        if !setting_ptr.is_null() {
                            // SAFETY: Windows passes a valid `POWERBROADCAST_SETTING` buffer in
                            // `lparam` with `DataLength` trailing bytes starting at `Data`.
                            let (guid, data_len) = unsafe {
                                (
                                    (*setting_ptr).PowerSetting,
                                    (*setting_ptr).DataLength as usize,
                                )
                            };
                            if guid == GUID_CONSOLE_DISPLAY_STATE
                                && data_len >= std::mem::size_of::<u32>()
                            {
                                // SAFETY: `DataLength >= size_of::<u32>()`; reading unaligned u32
                                // avoids creating a slice past the `[u8; 1]` trailing array field.
                                let raw_state = unsafe {
                                    ptr::read_unaligned(
                                        ptr::addr_of!((*setting_ptr).Data) as *const u32
                                    )
                                };
                                if let Some(off) =
                                    crate::host_state::display_state_is_off(raw_state)
                                {
                                    unsafe {
                                        let _ = dispatch_trampoline(
                                            hwnd,
                                            Win32WindowEvent::DisplayPowerChanged { off },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                LRESULT(1)
            }
            WM_DEVICECHANGE => {
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::DeviceChange);
                }
                LRESULT(1)
            }
            // SAFETY: Standard Win32 default window procedure fallback.
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    unsafe extern "system" fn compact_wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_WINDOWPOSCHANGING => {
                let wp_ptr = lparam.0 as *mut WINDOWPOS;
                if !wp_ptr.is_null() {
                    // SAFETY: Windows passes a valid `*mut WINDOWPOS` in `lparam` for WM_WINDOWPOSCHANGING.
                    if unsafe {
                        crate::desktop_layer::win32::handle_window_pos_changing(hwnd, wp_ptr)
                    } {
                        return LRESULT(0);
                    }
                }
                // SAFETY: Standard Win32 default window procedure fallback.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_NCHITTEST => {
                let screen_x = (lparam.0 & 0xFFFF) as i16 as i32;
                let screen_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut pt = POINT {
                    x: screen_x,
                    y: screen_y,
                };
                // SAFETY: `hwnd` is a valid Compact View window on this UI thread.
                let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
                let x_dip = pt.x as f32 * 96.0 / dpi;
                let y_dip = pt.y as f32 * 96.0 / dpi;
                unsafe {
                    dispatch_trampoline(hwnd, Win32WindowEvent::CompactHitTest { x_dip, y_dip })
                        .unwrap_or(LRESULT(HTCLIENT as isize))
                }
            }
            // Prevent non-client double-click from maximizing the WS_POPUP card.
            WM_NCLBUTTONDBLCLK => LRESULT(0),
            // Swallow non-client right-button down so Win32 never opens the default system menu.
            WM_NCRBUTTONDOWN => LRESULT(0),
            WM_SYSCOMMAND => {
                let cmd = (wparam.0 as u32) & 0xFFF0;
                if cmd == SC_MOUSEMENU || cmd == SC_KEYMENU {
                    return LRESULT(0);
                }
                // SAFETY: Pass SC_MOVE and other system commands through so HTCAPTION drag works.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_ENTERSIZEMOVE => {
                let rect_px = query_window_rect(hwnd);
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::EnterSizeMove { rect_px });
                }
                LRESULT(0)
            }
            WM_MOVING => {
                let rect_ptr = lparam.0 as *mut RECT;
                if !rect_ptr.is_null() {
                    // SAFETY: Read-only key state query; high bit (< 0) means Alt is held.
                    let alt_pressed = unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } < 0;
                    if let Some(res) = unsafe {
                        dispatch_trampoline(
                            hwnd,
                            Win32WindowEvent::Moving {
                                rect_ptr,
                                alt_pressed,
                            },
                        )
                    } {
                        return res;
                    }
                }
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                let rect_px = query_window_rect(hwnd);
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::ExitSizeMove { rect_px });
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                let rect_ptr = lparam.0 as *const RECT;
                let suggested_rect_px = if !rect_ptr.is_null() {
                    // SAFETY: Windows provides a valid `*const RECT` in `lparam` for WM_DPICHANGED.
                    let r = unsafe { *rect_ptr };
                    PixelRect::from_ltrb(r.left, r.top, r.right, r.bottom)
                } else {
                    query_window_rect(hwnd)
                };
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::DpiChanged {
                            new_dpi,
                            suggested_rect_px,
                        },
                    );
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
                let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                // SAFETY: `hwnd` is a valid Compact View window on this UI thread.
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
                let x_dip = x_px * 96.0 / dpi;
                let y_dip = y_px * 96.0 / dpi;
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::CompactLeftClick { x_dip, y_dip },
                    );
                }
                LRESULT(0)
            }
            WM_RBUTTONUP | WM_NCRBUTTONUP => {
                let (screen_x, screen_y) = cursor_screen_pos();
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::CompactContextMenu { screen_x, screen_y },
                    );
                }
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                let raw_x = (lparam.0 & 0xFFFF) as i16 as i32;
                let raw_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let (screen_x, screen_y) = if raw_x == -1 && raw_y == -1 {
                    cursor_screen_pos()
                } else {
                    (raw_x, raw_y)
                };
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::CompactContextMenu { screen_x, screen_y },
                    );
                }
                LRESULT(0)
            }
            WM_ENDSESSION => {
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::EndSession {
                            ending: wparam.0 != 0,
                        },
                    );
                }
                LRESULT(0)
            }
            WM_PAINT => {
                // DirectComposition owns visual output; validate the update rect so Windows
                // does not continuously re-post WM_PAINT.
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: Valid HWND on the owning UI thread.
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            // SAFETY: Standard Win32 default window procedure fallback.
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    unsafe extern "system" fn detail_wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_ERASEBKGND => LRESULT(1),
            WM_NCHITTEST => {
                let screen_x = (lparam.0 & 0xFFFF) as i16 as i32;
                let screen_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut pt = POINT {
                    x: screen_x,
                    y: screen_y,
                };
                // SAFETY: `hwnd` is a valid Detail View window on this UI thread.
                let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
                let x_dip = pt.x as f32 * 96.0 / dpi;
                let y_dip = pt.y as f32 * 96.0 / dpi;
                unsafe {
                    dispatch_trampoline(hwnd, Win32WindowEvent::DetailHitTest { x_dip, y_dip })
                        .unwrap_or(LRESULT(HTCLIENT as isize))
                }
            }
            // Never maximize on header double-click or open the default non-client system menu.
            WM_NCLBUTTONDBLCLK => LRESULT(0),
            WM_NCRBUTTONDOWN => LRESULT(0),
            WM_SYSCOMMAND => {
                let cmd = (wparam.0 as u32) & 0xFFF0;
                if matches!(
                    cmd,
                    SC_MAXIMIZE | SC_MINIMIZE | SC_SIZE | SC_MOUSEMENU | SC_KEYMENU
                ) {
                    return LRESULT(0);
                }
                // SAFETY: Allow SC_MOVE (header drag) and SC_CLOSE (Alt+F4 / taskbar close -> WM_CLOSE).
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
            WM_CLOSE => {
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::DetailCloseRequested);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
                let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                // SAFETY: `hwnd` is a valid Detail View window on this UI thread.
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
                let x_dip = x_px * 96.0 / dpi;
                let y_dip = y_px * 96.0 / dpi;
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::DetailLeftClick { x_dip, y_dip },
                    );
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vkey = wparam.0 as u16;
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::DetailKeyDown { vkey });
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                unsafe {
                    let _ = dispatch_trampoline(hwnd, Win32WindowEvent::DetailMouseWheel { delta });
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = (wparam.0 & 0xFFFF) as u32;
                let rect_ptr = lparam.0 as *const RECT;
                let suggested_rect = if !rect_ptr.is_null() {
                    // SAFETY: Windows provides a valid `*const RECT` in `lparam` for WM_DPICHANGED.
                    let r = unsafe { *rect_ptr };
                    PixelRect::from_ltrb(r.left, r.top, r.right, r.bottom)
                } else {
                    query_window_rect(hwnd)
                };
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::DetailDpiChanged {
                            dpi,
                            suggested_rect,
                        },
                    );
                }
                LRESULT(0)
            }
            WM_ENDSESSION => {
                unsafe {
                    let _ = dispatch_trampoline(
                        hwnd,
                        Win32WindowEvent::EndSession {
                            ending: wparam.0 != 0,
                        },
                    );
                }
                LRESULT(0)
            }
            WM_PAINT => {
                // DirectComposition owns visual output; validate the update rect so Windows
                // does not continuously re-post WM_PAINT.
                let mut ps = PAINTSTRUCT::default();
                // SAFETY: Valid HWND on the owning UI thread.
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            // SAFETY: Standard Win32 default window procedure fallback.
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }
}
