//! Pure unit tests and live Windows desktop-session feasibility probes for
//! **Click-Through** (`DComp + WS_EX_LAYERED | WS_EX_TRANSPARENT`, ticket #41).
//!
//! Run pure tests:
//! `cargo test -p desktop_ui --features test-support --test click_through_probe`
//!
//! Run live Windows desktop-session probes:
//! `cargo test -p desktop_ui --features test-support --test click_through_probe -- --ignored --test-threads=1`

#![cfg(feature = "test-support")]

use desktop_ui::UiError;
use desktop_ui::test_support::{
    CLICK_THROUGH_EX_STYLE_MASK, ClickThroughBackend, ClickThroughController, ClickThroughStrategy,
    EX_STYLE_LAYERED, EX_STYLE_TRANSPARENT, compute_click_through_ex_style,
    is_click_through_ex_style,
};

// Known Win32 extended window style constants from Microsoft docs (independent source of truth).
const WS_EX_TOPMOST_BITS: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW_BITS: u32 = 0x0000_0080;
const WS_EX_NOREDIRECTIONBITMAP_BITS: u32 = 0x0020_0000;
const WS_EX_NOACTIVATE_BITS: u32 = 0x0800_0000;

struct RecordingBackend {
    ex_style: u32,
    calls: Vec<bool>,
    fail_next: Option<String>,
}

impl RecordingBackend {
    fn new(initial_ex_style: u32) -> Self {
        Self {
            ex_style: initial_ex_style,
            calls: Vec::new(),
            fail_next: None,
        }
    }
}

impl ClickThroughBackend for RecordingBackend {
    fn apply(&mut self, enabled: bool) -> Result<(), UiError> {
        self.calls.push(enabled);
        if let Some(msg) = self.fail_next.take() {
            return Err(UiError::WindowInitFailed(msg));
        }
        self.ex_style = compute_click_through_ex_style(self.ex_style, enabled);
        Ok(())
    }
}

#[test]
fn compute_ex_style_toggles_layered_and_transparent_while_preserving_other_flags() {
    let base = WS_EX_TOOLWINDOW_BITS | WS_EX_NOACTIVATE_BITS | WS_EX_NOREDIRECTIONBITMAP_BITS;
    assert!(!is_click_through_ex_style(base));

    let enabled = compute_click_through_ex_style(base, true);
    assert_eq!(enabled, base | EX_STYLE_LAYERED | EX_STYLE_TRANSPARENT);
    assert!(is_click_through_ex_style(enabled));

    // Only one of the two bits does NOT count as cross-thread Click-Through.
    assert!(!is_click_through_ex_style(base | EX_STYLE_TRANSPARENT));
    assert!(!is_click_through_ex_style(base | EX_STYLE_LAYERED));

    // Preserves WS_EX_TOPMOST too when disabling.
    let topmost_enabled = enabled | WS_EX_TOPMOST_BITS;
    let disabled = compute_click_through_ex_style(topmost_enabled, false);
    assert_eq!(disabled, base | WS_EX_TOPMOST_BITS);
    assert_eq!(disabled & CLICK_THROUGH_EX_STYLE_MASK, 0);
    assert!(!is_click_through_ex_style(disabled));
}

#[test]
fn controller_transitions_are_idempotent_and_preserve_state_on_error() {
    let base = WS_EX_TOOLWINDOW_BITS | WS_EX_NOACTIVATE_BITS | WS_EX_NOREDIRECTIONBITMAP_BITS;
    let mut ctrl = ClickThroughController::new(RecordingBackend::new(base));

    assert_eq!(
        ctrl.strategy(),
        ClickThroughStrategy::DCompLayeredTransparent
    );
    assert!(!ctrl.is_enabled());

    // Setting false when already false is a no-op (zero backend calls).
    assert!(!ctrl.set_enabled(false).unwrap());
    assert!(ctrl.backend().calls.is_empty());

    // Enable -> applies once.
    assert!(ctrl.set_enabled(true).unwrap());
    assert!(ctrl.is_enabled());
    assert_eq!(ctrl.backend().calls, vec![true]);
    assert!(is_click_through_ex_style(ctrl.backend().ex_style));

    // Redundant enable -> no-op.
    assert!(!ctrl.set_enabled(true).unwrap());
    assert_eq!(ctrl.backend().calls, vec![true]);

    // Backend failure on disable must leave cached state unchanged (still enabled).
    ctrl.backend_mut().fail_next = Some("simulated Win32 error".into());
    assert!(ctrl.set_enabled(false).is_err());
    assert!(ctrl.is_enabled());
    assert!(is_click_through_ex_style(ctrl.backend().ex_style));

    // Subsequent disable succeeds.
    assert!(ctrl.set_enabled(false).unwrap());
    assert!(!ctrl.is_enabled());
    assert_eq!(ctrl.backend().ex_style, base);
}

#[test]
fn controller_supports_repeated_toggles_and_forced_sync() {
    let base = WS_EX_TOOLWINDOW_BITS | WS_EX_NOACTIVATE_BITS | WS_EX_NOREDIRECTIONBITMAP_BITS;
    let mut ctrl = ClickThroughController::new(RecordingBackend::new(base));

    // sync_enabled always calls backend even when matching initial false.
    ctrl.sync_enabled(false).unwrap();
    assert_eq!(ctrl.backend().calls, vec![false]);

    for _ in 0..25 {
        assert!(ctrl.set_enabled(true).unwrap());
        assert!(ctrl.is_enabled());
        assert!(ctrl.set_enabled(false).unwrap());
        assert!(!ctrl.is_enabled());
    }
    assert_eq!(ctrl.backend().calls.len(), 51);
    assert_eq!(ctrl.backend().ex_style, base);
}

#[cfg(windows)]
mod win32_probes {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use contracts::OpacityPreset;
    use desktop_ui::UiError;
    use desktop_ui::test_support::{
        COMPACT_CARD_DEFAULT_HEIGHT_DIP, COMPACT_CARD_WIDTH_DIP, CompactScene,
        DCompClickThroughProbe, ResolvedTheme, apply_click_through, dip_to_px,
        read_click_through_active,
    };
    use windows::Win32::Foundation::{
        COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
        POINT, RECT, S_FALSE, S_OK, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleDC,
        CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
        FillRect, GetDC, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        PAINTSTRUCT, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetCurrentProcessId, GetGuiResources,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
        MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GetMessageW,
        GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOPMOST, IDC_ARROW, LoadCursorW,
        MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
        RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE,
        WM_PAINT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
    };
    use windows::core::{PCWSTR, w};

    const PROBE_COMPACT_CLASS: PCWSTR = w!("DesktopWidgetsClickThroughProbeCompact");
    const PROBE_UNDERLYING_CLASS: PCWSTR = w!("DesktopWidgetsClickThroughProbeUnderlying");

    // Bright magenta (R=255, G=0, B=255) for high-contrast compositing verification.
    const UNDERLYING_COLORREF: COLORREF = COLORREF(0x00FF_00FF);

    struct StaComGuard(bool);
    impl StaComGuard {
        fn init() -> Self {
            // SAFETY: Single-threaded STA init for DirectComposition on the probe UI thread.
            let hr = unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            };
            Self(hr == S_OK || hr == S_FALSE)
        }
    }
    impl Drop for StaComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ScopedHwnd(HWND);
    impl Drop for ScopedHwnd {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: Owned by this thread.
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    struct UnderlyingWindowThread {
        hwnd: HWND,
        join: Option<thread::JoinHandle<()>>,
    }

    impl UnderlyingWindowThread {
        fn spawn(x: i32, y: i32, width: i32, height: i32) -> Self {
            let (tx, rx) = mpsc::channel::<isize>();
            let join = thread::spawn(move || {
                // SAFETY: Separate OS thread with its own input queue and message loop.
                unsafe {
                    let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
                    register_class(hinstance, PROBE_UNDERLYING_CLASS, Some(underlying_wnd_proc));

                    let hwnd = CreateWindowExW(
                        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        PROBE_UNDERLYING_CLASS,
                        w!("ClickThroughUnderlyingTarget"),
                        WS_POPUP,
                        x,
                        y,
                        width,
                        height,
                        None,
                        None,
                        hinstance,
                        None,
                    )
                    .expect("failed to create underlying target window");

                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    tx.send(hwnd.0 as isize).unwrap();

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let raw_hwnd = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("underlying window thread did not report HWND");
            Self {
                hwnd: HWND(raw_hwnd as *mut c_void),
                join: Some(join),
            }
        }

        fn hwnd(&self) -> HWND {
            self.hwnd
        }

        fn hide(&self) {
            // SAFETY: ShowWindow is safe across threads (posts async show-state change).
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }

        fn show(&self) {
            // SAFETY: ShowWindow is safe across threads.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    impl Drop for UnderlyingWindowThread {
        fn drop(&mut self) {
            if !self.hwnd.0.is_null() {
                // SAFETY: Request clean close on the owning thread's message loop.
                unsafe {
                    let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn register_class(
        hinstance: HINSTANCE,
        class_name: PCWSTR,
        wnd_proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
    ) {
        // SAFETY: Standard window class registration for probe test windows.
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: wnd_proc,
                hInstance: hinstance,
                hCursor: cursor,
                lpszClassName: class_name,
                ..Default::default()
            };
            let atom = RegisterClassExW(&wc);
            if atom == 0 {
                let err = GetLastError();
                assert_eq!(
                    err, ERROR_CLASS_ALREADY_EXISTS,
                    "RegisterClassExW failed: {err:?}"
                );
            }
        }
    }

    unsafe extern "system" fn compact_probe_wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    unsafe extern "system" fn underlying_wnd_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let brush = CreateSolidBrush(UNDERLYING_COLORREF);
                    let _ = FillRect(hdc, &ps.rcPaint, brush);
                    let _ = DeleteObject(brush);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    fn pump_current_thread_messages() {
        let mut msg = MSG::default();
        // SAFETY: Non-blocking pump of the current thread's message queue.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn settle_dwm() {
        pump_current_thread_messages();
        thread::sleep(Duration::from_millis(120));
        pump_current_thread_messages();
    }

    fn primary_probe_rect() -> (i32, i32, i32, i32, u32) {
        // SAFETY: Read-only monitor geometry and DPI query.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if GetMonitorInfoW(hmon, &mut info).as_bool() {
                info.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1040,
                }
            };
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                && dpi_x > 0
            {
                dpi_x
            } else {
                96
            };
            let width = dip_to_px(COMPACT_CARD_WIDTH_DIP, dpi).max(1);
            let height = dip_to_px(COMPACT_CARD_DEFAULT_HEIGHT_DIP, dpi).max(1);
            (work.left + 80, work.top + 80, width, height, dpi)
        }
    }

    /// Captures a screen rectangle from the desktop compositor into top-down BGRA pixels
    /// and returns `(r, g, b)` at `(local_x, local_y)`.
    fn capture_screen_region_bgra(x: i32, y: i32, width: i32, height: i32) -> Vec<u8> {
        // SAFETY: All GDI objects (screen DC, memory DC, DIB section) are cleanly released.
        unsafe {
            let screen_dc = GetDC(None);
            assert!(!screen_dc.is_invalid(), "GetDC(None) failed");
            let mem_dc = CreateCompatibleDC(screen_dc);
            assert!(!mem_dc.is_invalid(), "CreateCompatibleDC failed");

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits_ptr: *mut c_void = ptr::null_mut();
            let dib = CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                None,
                0,
            )
            .expect("CreateDIBSection failed");
            assert!(!bits_ptr.is_null(), "DIB section bits pointer was null");

            let prev = SelectObject(mem_dc, dib);
            BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                screen_dc,
                x,
                y,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            )
            .expect("BitBlt from desktop screen DC failed");

            let byte_len = (width * height * 4) as usize;
            let pixels = std::slice::from_raw_parts(bits_ptr.cast::<u8>(), byte_len).to_vec();

            let _ = SelectObject(mem_dc, prev);
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            pixels
        }
    }

    fn pixel_rgb(buf: &[u8], width: i32, px: i32, py: i32) -> (u8, u8, u8) {
        let idx = ((py * width + px) * 4) as usize;
        // BGRA layout in 32-bit DIB section.
        (buf[idx + 2], buf[idx + 1], buf[idx])
    }

    fn is_near_rgb(actual: (u8, u8, u8), expected: (u8, u8, u8), tolerance: u8) -> bool {
        actual.0.abs_diff(expected.0) <= tolerance
            && actual.1.abs_diff(expected.1) <= tolerance
            && actual.2.abs_diff(expected.2) <= tolerance
    }

    fn create_compact_probe_hwnd(x: i32, y: i32, width: i32, height: i32) -> ScopedHwnd {
        // SAFETY: Standard top-level WS_POPUP creation matching Compact View extended styles
        // plus WS_EX_TOPMOST for deterministic test z-ordering above the underlying probe window.
        unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            register_class(hinstance, PROBE_COMPACT_CLASS, Some(compact_probe_wnd_proc));

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                PROBE_COMPACT_CLASS,
                w!("ClickThroughCompactProbe"),
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                hinstance,
                None,
            )
            .expect("failed to create compact probe window");

            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .expect("SetWindowPos(HWND_TOPMOST) failed");

            ScopedHwnd(hwnd)
        }
    }

    #[test]
    fn apply_click_through_rejects_null_hwnd() {
        let err = apply_click_through(HWND(ptr::null_mut()), true).unwrap_err();
        assert!(matches!(err, UiError::WindowInitFailed(_)));
        assert!(!read_click_through_active(HWND(ptr::null_mut())));
    }

    #[test]
    #[ignore = "requires interactive Windows desktop session"]
    fn probe_dcomp_click_through_rendering_and_cross_thread_click_through() {
        let _com = StaComGuard::init();
        let (x, y, width, height, fallback_dpi) = primary_probe_rect();
        let center = POINT {
            x: x + width / 2,
            y: y + height / 2,
        };

        // 1. Spawn underlying magenta window on a SEPARATE OS thread.
        let underlying = UnderlyingWindowThread::spawn(x, y, width, height);
        thread::sleep(Duration::from_millis(80));

        // 2. Create DComp Compact View window directly on top of the underlying window.
        let compact = create_compact_probe_hwnd(x, y, width, height);
        let dpi = unsafe { GetDpiForWindow(compact.0) }.max(fallback_dpi).max(96);

        let mut probe =
            DCompClickThroughProbe::new(compact.0, width as u32, height as u32, dpi)
                .expect("DCompClickThroughProbe init failed");
        eprintln!(
            "[probe] renderer backend={:?}, rect=({x},{y},{width}x{height}), dpi={dpi}",
            probe.backend_kind()
        );

        let scene_p70 = CompactScene::empty_card(ResolvedTheme::Dark, OpacityPreset::Alpha70);
        probe.render(&scene_p70).expect("initial DComp render failed");
        settle_dwm();

        // Expected blended dark card (#181A20 = (24,26,32)) over magenta (255,0,255):
        // 70%: (24*0.7 + 255*0.3 = 93, 26*0.7 = 18, 32*0.7 + 255*0.3 = 99)
        // 50%: (24*0.5 + 255*0.5 = 140, 26*0.5 = 13, 32*0.5 + 255*0.5 = 144)
        // 85%: (24*0.85 + 255*0.15 = 59, 26*0.85 = 22, 32*0.85 + 255*0.15 = 65)
        let expected_magenta = (255, 0, 255);
        let expected_p70 = (93, 18, 99);
        let expected_p50 = (140, 13, 144);
        let expected_p85 = (59, 22, 65);

        // --- Phase 1: Baseline (Click-Through OFF) ---
        assert!(!read_click_through_active(compact.0));
        let hit_baseline = unsafe { WindowFromPoint(center) };
        eprintln!(
            "[probe] baseline hit={:?} compact={:?} underlying={:?}",
            hit_baseline, compact.0, underlying.hwnd()
        );
        assert_eq!(
            hit_baseline, compact.0,
            "baseline hit-test should hit compact window"
        );

        let fb_baseline = capture_screen_region_bgra(x, y, width, height);
        let corner_baseline = pixel_rgb(&fb_baseline, width, 1, 1);
        let center_baseline = pixel_rgb(&fb_baseline, width, width / 2, height / 2);
        eprintln!(
            "[probe] baseline pixels: corner={corner_baseline:?} center={center_baseline:?}"
        );
        assert!(
            is_near_rgb(corner_baseline, expected_magenta, 12),
            "baseline rounded corner (1,1) should show underlying magenta, got {corner_baseline:?}"
        );
        assert!(
            is_near_rgb(center_baseline, expected_p70, 18),
            "baseline center should show 70% dark blended over magenta (~{expected_p70:?}), got {center_baseline:?}"
        );

        // --- Control check: WS_EX_TRANSPARENT alone (without WS_EX_LAYERED) ---
        unsafe {
            let ex = GetWindowLongPtrW(compact.0, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(
                compact.0,
                GWL_EXSTYLE,
                (ex | WS_EX_TRANSPARENT.0) as isize,
            );
            let _ = SetWindowPos(
                compact.0,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let hit_transparent_only = WindowFromPoint(center);
            eprintln!(
                "[probe] control (WS_EX_TRANSPARENT without WS_EX_LAYERED) hit={hit_transparent_only:?} (equals compact={})",
                hit_transparent_only == compact.0
            );
            assert_eq!(
                hit_transparent_only, compact.0,
                "WS_EX_TRANSPARENT alone without WS_EX_LAYERED must NOT pass through across threads"
            );
            // Restore before testing our primitive.
            SetWindowLongPtrW(compact.0, GWL_EXSTYLE, ex as isize);
            let _ = SetWindowPos(
                compact.0,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }

        // --- Phase 2: Enable Click-Through (WS_EX_LAYERED | WS_EX_TRANSPARENT) ---
        assert!(
            probe
                .set_click_through(true)
                .expect("enabling click-through failed")
        );
        assert!(probe.is_click_through_enabled());
        assert!(read_click_through_active(compact.0));

        let ex_on = unsafe { GetWindowLongPtrW(compact.0, GWL_EXSTYLE) } as u32;
        assert_ne!(
            ex_on & WS_EX_NOREDIRECTIONBITMAP.0,
            0,
            "WS_EX_NOREDIRECTIONBITMAP must remain set"
        );
        assert_ne!(ex_on & WS_EX_LAYERED.0, 0, "WS_EX_LAYERED must be set");
        assert_ne!(
            ex_on & WS_EX_TRANSPARENT.0,
            0,
            "WS_EX_TRANSPARENT must be set"
        );

        settle_dwm();

        // Cross-thread hit-test MUST pass through to underlying window on separate thread.
        let hit_on = unsafe { WindowFromPoint(center) };
        eprintln!(
            "[probe] click-through ON hit={hit_on:?} (matches underlying={})",
            hit_on == underlying.hwnd()
        );
        assert_eq!(
            hit_on,
            underlying.hwnd(),
            "click-through ON must pass hit-test through to separate-thread underlying window"
        );

        // Verify DComp visual is STILL rendered with premultiplied alpha & rounded corners!
        let fb_on_p70 = capture_screen_region_bgra(x, y, width, height);
        let corner_on = pixel_rgb(&fb_on_p70, width, 1, 1);
        let center_on_p70 = pixel_rgb(&fb_on_p70, width, width / 2, height / 2);
        eprintln!(
            "[probe] click-through ON (P70) pixels: corner={corner_on:?} center={center_on_p70:?}"
        );
        assert!(
            is_near_rgb(corner_on, expected_magenta, 12),
            "click-through ON corner (1,1) should stay transparent showing magenta, got {corner_on:?}"
        );
        assert!(
            is_near_rgb(center_on_p70, expected_p70, 18),
            "click-through ON center must keep DComp premultiplied alpha visual (~{expected_p70:?}), got {center_on_p70:?}"
        );

        // Verify LIVE rendering updates continue working while Click-Through is ON (P70 -> P50).
        let scene_p50 = CompactScene::empty_card(ResolvedTheme::Dark, OpacityPreset::Alpha50);
        probe
            .render(&scene_p50)
            .expect("DComp render while click-through ON failed");
        settle_dwm();

        let fb_on_p50 = capture_screen_region_bgra(x, y, width, height);
        let center_on_p50 = pixel_rgb(&fb_on_p50, width, width / 2, height / 2);
        eprintln!("[probe] click-through ON (P50) center pixel={center_on_p50:?}");
        assert!(
            is_near_rgb(center_on_p50, expected_p50, 18),
            "live DComp update while click-through ON should reflect P50 (~{expected_p50:?}), got {center_on_p50:?}"
        );

        // Cross-process click-through check: hide our underlying window so WindowFromPoint hits
        // the desktop / another process's window underneath.
        underlying.hide();
        settle_dwm();
        let hit_cross_proc = unsafe { WindowFromPoint(center) };
        let mut hit_pid = 0u32;
        unsafe {
            let _ = GetWindowThreadProcessId(hit_cross_proc, Some(&mut hit_pid));
        }
        let my_pid = unsafe { GetCurrentProcessId() };
        eprintln!(
            "[probe] click-through ON cross-process hit={hit_cross_proc:?} hit_pid={hit_pid} my_pid={my_pid}"
        );
        assert_ne!(
            hit_cross_proc, compact.0,
            "click-through ON must not hit compact window over desktop"
        );
        assert_ne!(
            hit_pid, my_pid,
            "click-through ON must pass through to another process's window (desktop/shell/app)"
        );

        // Restore underlying window for Phase 3.
        underlying.show();
        settle_dwm();

        // --- Phase 3: Disable Click-Through ---
        assert!(
            probe
                .set_click_through(false)
                .expect("disabling click-through failed")
        );
        assert!(!probe.is_click_through_enabled());
        assert!(!read_click_through_active(compact.0));

        let scene_p85 = CompactScene::empty_card(ResolvedTheme::Dark, OpacityPreset::Alpha85);
        probe
            .render(&scene_p85)
            .expect("DComp render after disabling click-through failed");
        settle_dwm();

        let hit_off = unsafe { WindowFromPoint(center) };
        eprintln!(
            "[probe] click-through OFF hit={hit_off:?} (matches compact={})",
            hit_off == compact.0
        );
        assert_eq!(
            hit_off, compact.0,
            "disabling click-through must restore normal hit-testing on compact window"
        );

        let fb_off = capture_screen_region_bgra(x, y, width, height);
        let corner_off = pixel_rgb(&fb_off, width, 1, 1);
        let center_off = pixel_rgb(&fb_off, width, width / 2, height / 2);
        eprintln!(
            "[probe] click-through OFF (P85) pixels: corner={corner_off:?} center={center_off:?}"
        );
        assert!(
            is_near_rgb(corner_off, expected_magenta, 12),
            "click-through OFF corner should remain transparent showing magenta, got {corner_off:?}"
        );
        assert!(
            is_near_rgb(center_off, expected_p85, 18),
            "click-through OFF center should show P85 visual (~{expected_p85:?}), got {center_off:?}"
        );
    }

    #[test]
    #[ignore = "requires interactive Windows desktop session"]
    fn probe_dcomp_click_through_25_cycles_no_leak_no_device_lost() {
        let _com = StaComGuard::init();
        let (x, y, width, height, fallback_dpi) = primary_probe_rect();
        let center = POINT {
            x: x + width / 2,
            y: y + height / 2,
        };

        let underlying = UnderlyingWindowThread::spawn(x, y, width, height);
        thread::sleep(Duration::from_millis(80));

        let compact = create_compact_probe_hwnd(x, y, width, height);
        let dpi = unsafe { GetDpiForWindow(compact.0) }.max(fallback_dpi).max(96);

        let mut probe =
            DCompClickThroughProbe::new(compact.0, width as u32, height as u32, dpi)
                .expect("DCompClickThroughProbe init failed");

        let scenes = [
            CompactScene::empty_card(ResolvedTheme::Dark, OpacityPreset::Alpha70),
            CompactScene::empty_card(ResolvedTheme::Dark, OpacityPreset::Alpha50),
            CompactScene::empty_card(ResolvedTheme::Light, OpacityPreset::Alpha85),
            CompactScene::empty_card(ResolvedTheme::Light, OpacityPreset::Alpha30),
        ];

        // Warm up 2 toggle cycles + hit-test so any one-time OS/DWM caches stabilize before
        // measuring GUI handle counts.
        for i in 0..2 {
            probe.set_click_through(true).unwrap();
            probe.render(&scenes[i % scenes.len()]).unwrap();
            pump_current_thread_messages();
            let _ = unsafe { WindowFromPoint(center) };
            probe.set_click_through(false).unwrap();
            probe.render(&scenes[(i + 1) % scenes.len()]).unwrap();
            pump_current_thread_messages();
            let _ = unsafe { WindowFromPoint(center) };
        }

        let proc_handle = unsafe { GetCurrentProcess() };
        let gdi_before = unsafe { GetGuiResources(proc_handle, GR_GDIOBJECTS) };
        let user_before = unsafe { GetGuiResources(proc_handle, GR_USEROBJECTS) };

        // 25 full ON/OFF cycles (= 50 transitions, >= 20 required by ticket #41).
        for cycle in 0..25 {
            assert!(
                probe
                    .set_click_through(true)
                    .expect("toggle ON failed during stress loop")
            );
            probe
                .render(&scenes[cycle % scenes.len()])
                .expect("DComp render failed while click-through ON during stress loop");
            pump_current_thread_messages();
            let hit_on = unsafe { WindowFromPoint(center) };
            assert_eq!(
                hit_on,
                underlying.hwnd(),
                "cycle {cycle}: click-through ON must pass hit-test through"
            );

            assert!(
                probe
                    .set_click_through(false)
                    .expect("toggle OFF failed during stress loop")
            );
            probe
                .render(&scenes[(cycle + 1) % scenes.len()])
                .expect("DComp render failed while click-through OFF during stress loop");
            pump_current_thread_messages();
            let hit_off = unsafe { WindowFromPoint(center) };
            assert_eq!(
                hit_off, compact.0,
                "cycle {cycle}: click-through OFF must restore hit-test to compact window"
            );
        }

        let gdi_after = unsafe { GetGuiResources(proc_handle, GR_GDIOBJECTS) };
        let user_after = unsafe { GetGuiResources(proc_handle, GR_USEROBJECTS) };
        eprintln!(
            "[probe] 25 cycles (50 transitions): GDI {gdi_before} -> {gdi_after}, USER {user_before} -> {user_after}"
        );

        assert!(
            gdi_after <= gdi_before + 2,
            "possible GDI object leak after 25 toggle cycles: {gdi_before} -> {gdi_after}"
        );
        assert!(
            user_after <= user_before + 2,
            "possible USER object leak after 25 toggle cycles: {user_before} -> {user_after}"
        );

        // Final visual check after 25 cycles: render P70 Dark and verify composited pixels.
        probe
            .render(&CompactScene::empty_card(
                ResolvedTheme::Dark,
                OpacityPreset::Alpha70,
            ))
            .expect("final DComp render failed");
        settle_dwm();
        let fb_final = capture_screen_region_bgra(x, y, width, height);
        let corner_final = pixel_rgb(&fb_final, width, 1, 1);
        let center_final = pixel_rgb(&fb_final, width, width / 2, height / 2);
        eprintln!(
            "[probe] final pixels after 25 cycles: corner={corner_final:?} center={center_final:?}"
        );
        assert!(
            is_near_rgb(corner_final, (255, 0, 255), 12),
            "final corner pixel lost transparency: {corner_final:?}"
        );
        assert!(
            is_near_rgb(center_final, (93, 18, 99), 18),
            "final center pixel lost DComp rendering: {center_final:?}"
        );
    }

    #[test]
    #[ignore = "requires interactive Windows desktop session"]
    fn probe_dcomp_startup_directly_with_click_through_enabled() {
        let _com = StaComGuard::init();
        let (x, y, width, height, fallback_dpi) = primary_probe_rect();
        let center = POINT {
            x: x + width / 2,
            y: y + height / 2,
        };

        let underlying = UnderlyingWindowThread::spawn(x, y, width, height);
        thread::sleep(Duration::from_millis(80));

        // Create hidden compact window first, enable click-through BEFORE first render & show.
        let compact = unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            register_class(hinstance, PROBE_COMPACT_CLASS, Some(compact_probe_wnd_proc));
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                PROBE_COMPACT_CLASS,
                w!("ClickThroughCompactStartupProbe"),
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                hinstance,
                None,
            )
            .expect("failed to create startup compact probe window");
            ScopedHwnd(hwnd)
        };
        let dpi = unsafe { GetDpiForWindow(compact.0) }.max(fallback_dpi).max(96);

        let mut probe =
            DCompClickThroughProbe::new(compact.0, width as u32, height as u32, dpi)
                .expect("DCompClickThroughProbe init failed");
        probe
            .sync_click_through(true)
            .expect("startup sync_click_through(true) failed");
        probe
            .render(&CompactScene::empty_card(
                ResolvedTheme::Dark,
                OpacityPreset::Alpha70,
            ))
            .expect("startup DComp render failed");

        unsafe {
            SetWindowPos(
                compact.0,
                HWND_TOPMOST,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .expect("SetWindowPos(HWND_TOPMOST) failed");
        }
        settle_dwm();

        // Must immediately pass clicks through AND display premultiplied-alpha card on frame 1.
        let hit = unsafe { WindowFromPoint(center) };
        assert_eq!(
            hit,
            underlying.hwnd(),
            "startup click-through=true must pass hit-test through immediately"
        );
        let fb = capture_screen_region_bgra(x, y, width, height);
        let corner = pixel_rgb(&fb, width, 1, 1);
        let center_px = pixel_rgb(&fb, width, width / 2, height / 2);
        eprintln!("[probe] startup click-through=true pixels: corner={corner:?} center={center_px:?}");
        assert!(
            is_near_rgb(corner, (255, 0, 255), 12),
            "startup corner should show transparent rounded corner over magenta, got {corner:?}"
        );
        assert!(
            is_near_rgb(center_px, (93, 18, 99), 18),
            "startup center should show 70% dark blended card, got {center_px:?}"
        );
    }
}
