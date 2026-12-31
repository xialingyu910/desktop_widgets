/// Fixed logical width of the **Compact View** card in DIPs.
pub const COMPACT_CARD_WIDTH_DIP: f32 = 288.0;

/// Initial empty-card height in DIPs used by placement helpers when no layout is computed yet.
#[allow(dead_code)]
pub const COMPACT_CARD_DEFAULT_HEIGHT_DIP: f32 = 160.0;

/// Outer rounded corner radius of the **Compact View** card in DIPs.
pub const COMPACT_CARD_CORNER_RADIUS_DIP: f32 = 12.0;

/// Outer border stroke thickness of the **Compact View** card in DIPs.
pub const COMPACT_CARD_BORDER_WIDTH_DIP: f32 = 1.0;

/// Inset from the primary monitor work-area top-right corner for **Fallback Placement** in DIPs.
pub const FALLBACK_INSET_DIP: f32 = 16.0;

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

/// Converts logical DIPs to physical pixels at the given monitor DPI (`96` = 100%).
pub fn dip_to_px(dip: f32, dpi: u32) -> i32 {
    let effective_dpi = dpi.max(1) as f32;
    (dip * effective_dpi / 96.0).round() as i32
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

    let x = (work_area.right - inset - width).max(work_area.left);
    let max_y = (work_area.bottom - height).max(work_area.top);
    let y = (work_area.top + inset).min(max_y);

    PixelRect {
        x,
        y,
        width,
        height,
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use std::ptr;

    use windows::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
        MonitorFromPoint, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
        MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
        IDC_ARROW, IsWindow, LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SW_SHOWNOACTIVATE,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE,
        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{PixelRect, WorkAreaRect, dip_to_px, fallback_placement_rect, msg};
    use crate::UiError;
    use crate::host::WakeupMessage;

    pub(crate) const HOST_WINDOW_CLASS: PCWSTR = w!("DesktopWidgetsHostWindow");
    pub(crate) const COMPACT_WINDOW_CLASS: PCWSTR = w!("DesktopWidgetsCompactWindow");

    /// Type-erased callback trampoline stored in `host_hwnd` and `compact_hwnd`'s `GWLP_USERDATA`
    /// for the duration of the Win32 message loop.
    pub(crate) struct HostDispatchTrampoline {
        pub(crate) on_wakeup: unsafe fn(*const (), WakeupMessage),
        pub(crate) on_compact_click: unsafe fn(*const (), f32, f32),
        pub(crate) ctx: *const (),
    }

    /// Owns the hidden top-level host `HWND` and the **Compact View** top-level `HWND`.
    pub(crate) struct HostWindows {
        host_hwnd: HWND,
        compact_hwnd: HWND,
        placement: PixelRect,
        dpi: u32,
    }

    impl HostWindows {
        pub(crate) fn create(card_width_dip: f32, card_height_dip: f32) -> Result<Self, UiError> {
            enable_per_monitor_dpi_awareness();

            let hinstance = current_hinstance()?;
            register_window_class(hinstance, HOST_WINDOW_CLASS, Some(host_wnd_proc))?;
            register_window_class(hinstance, COMPACT_WINDOW_CLASS, Some(compact_wnd_proc))?;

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

            let (work_area, primary_dpi) = query_primary_work_area_and_dpi();
            let placement =
                fallback_placement_rect(work_area, card_width_dip, card_height_dip, primary_dpi);

            // Compact View top-level window: WS_POPUP (no WS_MINIMIZEBOX), tool window, no-activate,
            // no GDI redirection bitmap (DirectComposition owns presentation).
            // SAFETY: Class is registered above; coordinates come from primary work area.
            let compact_hwnd = match unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                    COMPACT_WINDOW_CLASS,
                    w!("DesktopWidgetsCompact"),
                    WS_POPUP,
                    placement.x,
                    placement.y,
                    placement.width,
                    placement.height,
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
            let (effective_dpi, placement) = if window_dpi > 0 && window_dpi != primary_dpi {
                let adjusted =
                    fallback_placement_rect(work_area, card_width_dip, card_height_dip, window_dpi);
                // SAFETY: Re-syncing window size with the actual window DPI before first present.
                let _ = unsafe {
                    SetWindowPos(
                        compact_hwnd,
                        None,
                        adjusted.x,
                        adjusted.y,
                        adjusted.width,
                        adjusted.height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                (window_dpi, adjusted)
            } else {
                let dpi = if window_dpi > 0 {
                    window_dpi
                } else {
                    primary_dpi
                };
                (dpi, placement)
            };

            Ok(Self {
                host_hwnd,
                compact_hwnd,
                placement,
                dpi: effective_dpi,
            })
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

        /// Resizes the **Compact View** window to match updated logical DIP dimensions, keeping
        /// the current top-left anchor intact. Returns the resulting `(width_px, height_px, dpi)`.
        pub(crate) fn resize_compact(&mut self, width_dip: f32, height_dip: f32) -> (u32, u32, u32) {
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
            (self.placement.width as u32, self.placement.height as u32, self.dpi)
        }

        /// Attaches a scoped dispatch trampoline pointer to `host_hwnd` and `compact_hwnd`.
        ///
        /// # Safety
        /// `trampoline` must remain valid until the returned guard is dropped.
        pub(crate) unsafe fn attach_dispatch_trampoline(
            &self,
            trampoline: *const HostDispatchTrampoline,
        ) -> DispatchTrampolineGuard {
            // SAFETY: Both HWNDs are valid on this UI thread.
            unsafe {
                SetWindowLongPtrW(self.host_hwnd, GWLP_USERDATA, trampoline as isize);
                SetWindowLongPtrW(self.compact_hwnd, GWLP_USERDATA, trampoline as isize);
            }
            DispatchTrampolineGuard {
                host_hwnd: self.host_hwnd,
                compact_hwnd: self.compact_hwnd,
            }
        }

        pub(crate) fn destroy(&mut self) {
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
    }

    impl Drop for DispatchTrampolineGuard {
        fn drop(&mut self) {
            for hwnd in [self.compact_hwnd, self.host_hwnd] {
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
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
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

    fn query_primary_work_area_and_dpi() -> (WorkAreaRect, u32) {
        // SAFETY: Standard read-only primary monitor geometry & DPI queries.
        unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work_area = if GetMonitorInfoW(hmon, &mut info).as_bool() {
                WorkAreaRect {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                }
            } else {
                WorkAreaRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                }
            };

            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                && dpi_x > 0
            {
                dpi_x
            } else {
                96
            };

            (work_area, dpi)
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
            // SAFETY: `GWLP_USERDATA` is either 0 or points to a live `HostDispatchTrampoline`
            // on the UI thread stack guarded by `DispatchTrampolineGuard`.
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const HostDispatchTrampoline;
            if !ptr.is_null() {
                unsafe {
                    let trampoline = &*ptr;
                    (trampoline.on_wakeup)(trampoline.ctx, wakeup);
                }
            }
            return LRESULT(0);
        }

        // SAFETY: Standard Win32 default window procedure fallback.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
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
            WM_LBUTTONUP => {
                // SAFETY: `GWLP_USERDATA` is either 0 or points to a live `HostDispatchTrampoline`
                // on the UI thread stack guarded by `DispatchTrampolineGuard`.
                let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
                    as *const HostDispatchTrampoline;
                if !ptr.is_null() {
                    let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
                    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
                    let x_dip = x_px * 96.0 / dpi;
                    let y_dip = y_px * 96.0 / dpi;
                    unsafe {
                        let trampoline = &*ptr;
                        (trampoline.on_compact_click)(trampoline.ctx, x_dip, y_dip);
                    }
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
