//! Live Windows desktop-session smoke tests for `desktop_ui`.
//!
//! Run explicitly in an interactive desktop session with:
//! `cargo test -p desktop_ui --test desktop_smoke -- --ignored --test-threads=1`

#![cfg(windows)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, DiskMetrics, GpuMetrics, InventoryState, MemoryMetrics,
    MetricSnapshot, MetricValue, NetworkMetrics, UiEvent, WindowLayer,
};
use desktop_ui::{DesktopUiHost, StateReadSlot, UiWakeupHandle};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowRect, HTCAPTION, HTCLIENT, HWND_BOTTOM, HWND_TOP, IsWindow, IsWindowVisible,
    PostMessageW, RegisterWindowMessageW, SC_KEYMENU, SC_MOUSEMENU, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SendMessageW, SetWindowPos, WINDOWPOS, WM_DISPLAYCHANGE, WM_ENDSESSION,
    WM_LBUTTONUP, WM_NCHITTEST, WM_SETTINGCHANGE, WM_SYSCOMMAND, WM_WINDOWPOSCHANGING,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_MINIMIZEBOX, WS_POPUP, WindowFromPoint,
};
use windows::core::w;

struct CountingSlot<T> {
    value: Mutex<T>,
    reads: AtomicUsize,
}

impl<T: Clone> CountingSlot<T> {
    fn new(initial: T) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(initial),
            reads: AtomicUsize::new(0),
        })
    }

    fn set(&self, next: T) {
        *self.value.lock().unwrap() = next;
    }

    fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for CountingSlot<T> {
    fn read_latest(&self) -> T {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.value.lock().unwrap().clone()
    }
}

fn sample_snapshot() -> MetricSnapshot {
    MetricSnapshot {
        cpu: MetricValue::Unsupported,
        memory: MetricValue::Unsupported,
        gpu: MetricValue::Unsupported,
        disk: MetricValue::Unsupported,
        network: MetricValue::Unsupported,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    }
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_host_lifecycle_focus_coalescing_and_clean_exit() {
    let ui_thread_id = thread::current().id();
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let snap_slot_bg = Arc::clone(&snap_slot);
    let mut observed_compact_hwnd = HWND(std::ptr::null_mut());
    let mut observed_host_hwnd = HWND(std::ptr::null_mut());
    let mut saved_handle: Option<UiWakeupHandle> = None;
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let result = DesktopUiHost::run_message_loop(
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        Arc::clone(&inv_slot) as Arc<dyn StateReadSlot<InventoryState>>,
        |handle| {
            assert_eq!(
                thread::current().id(),
                ui_thread_id,
                "on_ready must execute on the UI thread"
            );

            // Inspect the real Win32 windows created by DesktopUiHost.
            // SAFETY: Read-only Win32 window queries for the classes created on this thread.
            unsafe {
                observed_host_hwnd = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                    .expect("host window must exist when on_ready runs");
                observed_compact_hwnd = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                    .expect("compact view window must exist when on_ready runs");

                let style = GetWindowLongPtrW(observed_compact_hwnd, GWL_STYLE) as u32;
                let ex_style = GetWindowLongPtrW(observed_compact_hwnd, GWL_EXSTYLE) as u32;

                assert_ne!(style & WS_POPUP.0, 0, "compact view must use WS_POPUP");
                assert_eq!(
                    style & WS_MINIMIZEBOX.0,
                    0,
                    "compact view must NOT have WS_MINIMIZEBOX"
                );
                assert_ne!(
                    ex_style & WS_EX_TOOLWINDOW.0,
                    0,
                    "compact view must have WS_EX_TOOLWINDOW"
                );
                assert_ne!(
                    ex_style & WS_EX_NOACTIVATE.0,
                    0,
                    "compact view must have WS_EX_NOACTIVATE"
                );
                assert_ne!(
                    ex_style & WS_EX_NOREDIRECTIONBITMAP.0,
                    0,
                    "compact view must have WS_EX_NOREDIRECTIONBITMAP"
                );

                // Must never steal foreground focus on initial show.
                let fg = GetForegroundWindow();
                assert_ne!(
                    fg, observed_compact_hwnd,
                    "compact view must not steal foreground focus"
                );

                // Width must match 288 DIP at the window's effective DPI.
                let dpi = GetDpiForWindow(observed_compact_hwnd).max(96);
                let expected_width = (288.0_f32 * dpi as f32 / 96.0).round() as i32;
                let mut rect = RECT::default();
                GetWindowRect(observed_compact_hwnd, &mut rect)
                    .expect("GetWindowRect must succeed");
                assert_eq!(
                    rect.right - rect.left,
                    expected_width,
                    "compact card width must equal 288 DIP scaled to {dpi} DPI"
                );
            }

            saved_handle = Some(handle.clone());
            let bg_handle = handle.clone();
            worker = Some(thread::spawn(move || {
                // Burst 8 snapshot notifications from a background thread to verify coalescing.
                snap_slot_bg.set(Some(sample_snapshot()));
                for _ in 0..8 {
                    bg_handle.notify_snapshot();
                }
                bg_handle.notify_inventory();
                bg_handle.notify_autostart(AutostartStatus::Enabled);
                bg_handle.show_tray_notice("Desktop Widgets", "Smoke notice");
                bg_handle.reveal_compact_view();

                thread::sleep(Duration::from_millis(120));
                bg_handle.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(join) = worker {
        join.join().expect("background worker thread panicked");
    }

    assert!(result.is_ok(), "run_message_loop failed: {result:?}");

    // Both HWNDs must be destroyed before run_message_loop returns.
    // SAFETY: `IsWindow` safely returns false for destroyed handles.
    unsafe {
        assert!(
            !IsWindow(observed_compact_hwnd).as_bool(),
            "compact view HWND was leaked after exit"
        );
        assert!(
            !IsWindow(observed_host_hwnd).as_bool(),
            "host HWND was leaked after exit"
        );
    }

    // Initial read (1) + coalesced background burst (>=1, < 1 + 8).
    let reads = snap_slot.read_count();
    assert!(
        (2..9).contains(&reads),
        "expected coalesced snapshot reads in 2..9, observed {reads}"
    );

    // Late handle calls after teardown must remain safe no-ops.
    let handle = saved_handle.expect("on_ready should have run");
    handle.notify_snapshot();
    handle.cleanup_tray_best_effort();
    handle.request_exit();
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_sync_request_exit_inside_on_ready() {
    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);

    let start = Instant::now();
    let result = DesktopUiHost::run_message_loop(
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            handle.request_exit();
        },
        |_| {},
    );

    assert!(result.is_ok(), "sync exit failed: {result:?}");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "sync request_exit inside on_ready took too long"
    );
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_renders_live_metrics_and_resizes_swap_chain() {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let snap_bg = Arc::clone(&snap_slot);
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let result = DesktopUiHost::run_message_loop(
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Full live metrics (triggers resize from skeleton height + arcs + DWrite tnum).
                snap_bg.set(Some(MetricSnapshot {
                    cpu: MetricValue::Available(CpuMetrics {
                        usage_percent: 42.0,
                        frequency_ghz: MetricValue::Available(4.2),
                    }),
                    memory: MetricValue::Available(MemoryMetrics {
                        usage_percent: 100.0,
                        used_bytes: 16 * GIB,
                        total_bytes: 32 * GIB,
                    }),
                    gpu: MetricValue::Available(GpuMetrics {
                        active_gpu_id: Some("gpu-0".into()),
                        active_gpu_name: Some("RTX".into()),
                        usage_percent: MetricValue::Available(0.0),
                        vram_used_bytes: MetricValue::Available(4 * GIB),
                        vram_total_bytes: MetricValue::Available(12 * GIB),
                        temperature_celsius: MetricValue::Available(62.0),
                    }),
                    disk: MetricValue::Available(DiskMetrics {
                        read_bytes_per_sec: 18 * MIB,
                        write_bytes_per_sec: 3_565_158,
                    }),
                    network: MetricValue::Available(NetworkMetrics {
                        download_bytes_per_sec: 1250 * MIB,
                        upload_bytes_per_sec: 512 * 1024,
                    }),
                    available_gpus: Vec::new(),
                    available_nics: Vec::new(),
                }));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(80));
                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(join) = worker {
        join.join().expect("worker panicked");
    }
    assert!(result.is_ok(), "live metric render smoke failed: {result:?}");
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_tray_lifecycle_left_click_toggle_cleanup_best_effort_and_endsession() {
    const WM_TRAY_CALLBACK: u32 = 0x8000 + 20;

    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let emitted_cb = Arc::clone(&emitted);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let mut observed_host = HWND(std::ptr::null_mut());
    let mut observed_compact = HWND(std::ptr::null_mut());

    let result = DesktopUiHost::run_message_loop(
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            // SAFETY: Read-only lookup of the windows just created on this UI thread.
            unsafe {
                observed_host = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                    .expect("host window must exist");
                observed_compact = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                    .expect("compact window must exist");
                assert!(
                    IsWindowVisible(observed_compact).as_bool(),
                    "compact view must start visible"
                );
            }

            let host_raw = observed_host.0 as usize;
            let compact_raw = observed_compact.0 as usize;
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                let host_hwnd = HWND(host_raw as *mut std::ffi::c_void);
                let compact_hwnd = HWND(compact_raw as *mut std::ffi::c_void);

                // 1. Simulate tray left-click -> hides Compact View.
                // SAFETY: Posting tray callback message to our live host window.
                unsafe {
                    let _ = PostMessageW(
                        host_hwnd,
                        WM_TRAY_CALLBACK,
                        WPARAM(1),
                        LPARAM(WM_LBUTTONUP as isize),
                    );
                }
                thread::sleep(Duration::from_millis(80));
                assert!(
                    !unsafe { IsWindowVisible(compact_hwnd).as_bool() },
                    "tray left-click must hide compact view"
                );

                // 2. Simulate second tray left-click -> re-shows Compact View without activating.
                unsafe {
                    let _ = PostMessageW(
                        host_hwnd,
                        WM_TRAY_CALLBACK,
                        WPARAM(1),
                        LPARAM(WM_LBUTTONUP as isize),
                    );
                }
                thread::sleep(Duration::from_millis(80));
                unsafe {
                    assert!(
                        IsWindowVisible(compact_hwnd).as_bool(),
                        "second tray left-click must re-show compact view"
                    );
                    assert_ne!(
                        GetForegroundWindow(),
                        compact_hwnd,
                        "re-showing compact view must not steal foreground focus"
                    );
                }

                // 3. Deliver a balloon notice and run synchronous off-thread cleanup_tray_best_effort.
                h.show_tray_notice("Desktop Widgets", "Smoke tray lifecycle");
                thread::sleep(Duration::from_millis(60));
                h.cleanup_tray_best_effort();
                // Calling cleanup_tray_best_effort a second time must remain a safe no-op.
                h.cleanup_tray_best_effort();

                // 4. Simulate TaskbarCreated broadcast -> rebuilds tray icon cleanly.
                let taskbar_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
                if taskbar_msg != 0 {
                    unsafe {
                        let _ = PostMessageW(host_hwnd, taskbar_msg, WPARAM(0), LPARAM(0));
                    }
                    thread::sleep(Duration::from_millis(80));
                }

                // 5. Simulate WM_ENDSESSION(wparam=1) -> emits ExitRequested and tears down immediately.
                unsafe {
                    let _ = PostMessageW(host_hwnd, WM_ENDSESSION, WPARAM(1), LPARAM(0));
                }

                // Safety fallback so a regression cannot hang the test runner.
                thread::sleep(Duration::from_millis(500));
                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(join) = worker {
        join.join().expect("worker panicked");
    }

    assert!(result.is_ok(), "tray lifecycle smoke failed: {result:?}");
    assert_eq!(
        *emitted.lock().unwrap(),
        vec![UiEvent::ExitRequested],
        "WM_ENDSESSION must emit UiEvent::ExitRequested"
    );

    unsafe {
        assert!(!IsWindow(observed_compact).as_bool());
        assert!(!IsWindow(observed_host).as_bool());
    }
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_nchittest_lock_syscommand_suppression_and_display_change() {
    fn pack_screen_point(x: i32, y: i32) -> LPARAM {
        let lo = (x as i16 as u16) as usize;
        let hi = ((y as i16 as u16) as usize) << 16;
        LPARAM((lo | hi) as isize)
    }

    // 1. Unlocked window: body -> HTCAPTION, bottom-right detail button -> HTCLIENT,
    //    and SC_MOUSEMENU / SC_KEYMENU are intercepted (return 0 without blocking).
    for locked in [false, true] {
        let snap_slot = CountingSlot::new(None);
        let inv_slot = CountingSlot::new(InventoryState::Loading);
        let mut worker: Option<thread::JoinHandle<()>> = None;

        let config = AppConfig {
            locked,
            ..AppConfig::default()
        };

        let result = DesktopUiHost::run_message_loop(
            config,
            AutostartStatus::Disabled,
            snap_slot,
            inv_slot,
            |handle| {
                let (host_raw, compact_raw, rect, dpi) = unsafe {
                    let host = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                        .expect("host window must exist");
                    let compact = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                        .expect("compact window must exist");
                    let mut r = RECT::default();
                    GetWindowRect(compact, &mut r).expect("GetWindowRect must succeed");
                    let dpi = GetDpiForWindow(compact).max(96);
                    (host.0 as usize, compact.0 as usize, r, dpi)
                };

                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    let host_hwnd = HWND(host_raw as *mut std::ffi::c_void);
                    let compact_hwnd = HWND(compact_raw as *mut std::ffi::c_void);

                    let dip = |v: f32| (v * dpi as f32 / 96.0).round() as i32;
                    let body_x = rect.left + dip(24.0);
                    let body_y = rect.top + dip(24.0);
                    let detail_x = rect.right - dip(24.0);
                    let detail_y = rect.bottom - dip(18.0);

                    let body_ht = unsafe {
                        SendMessageW(
                            compact_hwnd,
                            WM_NCHITTEST,
                            WPARAM(0),
                            pack_screen_point(body_x, body_y),
                        )
                        .0 as u32
                    };
                    let detail_ht = unsafe {
                        SendMessageW(
                            compact_hwnd,
                            WM_NCHITTEST,
                            WPARAM(0),
                            pack_screen_point(detail_x, detail_y),
                        )
                        .0 as u32
                    };

                    if locked {
                        assert_eq!(body_ht, HTCLIENT, "locked card body must return HTCLIENT");
                        assert_eq!(detail_ht, HTCLIENT, "locked detail button must return HTCLIENT");
                    } else {
                        assert_eq!(
                            body_ht, HTCAPTION,
                            "unlocked card body must return HTCAPTION"
                        );
                        assert_eq!(
                            detail_ht, HTCLIENT,
                            "unlocked detail button must return HTCLIENT"
                        );
                    }

                    // System menu commands must be intercepted cleanly (returns 0 without opening system menu).
                    let mouse_menu = unsafe {
                        SendMessageW(
                            compact_hwnd,
                            WM_SYSCOMMAND,
                            WPARAM(SC_MOUSEMENU as usize),
                            LPARAM(0),
                        )
                        .0
                    };
                    let key_menu = unsafe {
                        SendMessageW(
                            compact_hwnd,
                            WM_SYSCOMMAND,
                            WPARAM(SC_KEYMENU as usize),
                            LPARAM(0),
                        )
                        .0
                    };
                    assert_eq!(mouse_menu, 0);
                    assert_eq!(key_menu, 0);

                    // WM_DISPLAYCHANGE and WM_SETTINGCHANGE on host window execute cleanly.
                    unsafe {
                        let _ = PostMessageW(host_hwnd, WM_DISPLAYCHANGE, WPARAM(32), LPARAM(0));
                        let _ = PostMessageW(host_hwnd, WM_SETTINGCHANGE, WPARAM(0), LPARAM(0));
                    }
                    thread::sleep(Duration::from_millis(40));
                    h.request_exit();
                }));
            },
            |_| {},
        );

        if let Some(join) = worker {
            join.join().expect("worker panicked");
        }
        assert!(
            result.is_ok(),
            "placement smoke (locked={locked}) failed: {result:?}"
        );
    }
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_desktop_layer_pinning_always_on_top_reveal_and_taskbar_recheck() {
    const WM_TRAY_CALLBACK: u32 = 0x8000 + 20;

    // 1. Verify live Windows desktop shell discovery finds either Progman (Win11 24H2+)
    //    or WorkerW (Win10 / Win11 <24H2) hosting SHELLDLL_DefView.
    let found_desktop_host = unsafe {
        let mut found = false;
        if let Ok(progman) = FindWindowW(w!("Progman"), None)
            && !progman.0.is_null()
            && FindWindowExW(progman, None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|h| !h.0.is_null())
        {
            found = true;
        }
        if !found {
            let mut prev = HWND(std::ptr::null_mut());
            for _ in 0..256 {
                match FindWindowExW(None, prev, w!("WorkerW"), None) {
                    Ok(worker) if !worker.0.is_null() => {
                        if FindWindowExW(worker, None, w!("SHELLDLL_DefView"), None)
                            .ok()
                            .is_some_and(|h| !h.0.is_null())
                        {
                            found = true;
                            break;
                        }
                        prev = worker;
                    }
                    _ => break,
                }
            }
        }
        found
    };
    assert!(
        found_desktop_host,
        "interactive Windows session should expose Progman or WorkerW owning SHELLDLL_DefView"
    );

    // 2. Desktop layer startup: non-topmost, helper anchor exists (hidden, toolwindow, no-activate),
    //    WM_WINDOWPOSCHANGING forces HWND_BOTTOM, TaskbarCreated recheck preserves Desktop layer,
    //    reveal_compact_view shows without activating and completes 2-flash blink without mutating layer.
    {
        let snap_slot = CountingSlot::new(None);
        let inv_slot = CountingSlot::new(InventoryState::Loading);
        let mut worker: Option<thread::JoinHandle<()>> = None;
        let mut observed_host = HWND(std::ptr::null_mut());
        let mut observed_compact = HWND(std::ptr::null_mut());
        let mut observed_anchor = HWND(std::ptr::null_mut());

        let result = DesktopUiHost::run_message_loop(
            AppConfig {
                window_layer: WindowLayer::Desktop,
                ..AppConfig::default()
            },
            AutostartStatus::Disabled,
            snap_slot,
            inv_slot,
            |handle| {
                unsafe {
                    observed_host = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                        .expect("host window must exist");
                    observed_compact = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                        .expect("compact window must exist");
                    observed_anchor = FindWindowW(w!("DesktopWidgetsDesktopAnchor"), None)
                        .expect("helper desktop anchor window must exist");

                    let compact_ex = GetWindowLongPtrW(observed_compact, GWL_EXSTYLE) as u32;
                    assert_eq!(
                        compact_ex & WS_EX_TOPMOST.0,
                        0,
                        "Desktop layer compact view must NOT have WS_EX_TOPMOST"
                    );
                    assert_ne!(
                        GetForegroundWindow(),
                        observed_compact,
                        "Desktop layer compact view must never steal foreground focus"
                    );

                    assert!(
                        !IsWindowVisible(observed_anchor).as_bool(),
                        "helper desktop anchor window must remain hidden"
                    );
                    let anchor_ex = GetWindowLongPtrW(observed_anchor, GWL_EXSTYLE) as u32;
                    assert_ne!(anchor_ex & WS_EX_TOOLWINDOW.0, 0);
                    assert_ne!(anchor_ex & WS_EX_NOACTIVATE.0, 0);
                }

                let host_raw = observed_host.0 as usize;
                let compact_raw = observed_compact.0 as usize;
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    let host_hwnd = HWND(host_raw as *mut std::ffi::c_void);
                    let compact_hwnd = HWND(compact_raw as *mut std::ffi::c_void);

                    // Verify WM_WINDOWPOSCHANGING forces hwndInsertAfter = HWND_BOTTOM in Desktop layer.
                    let mut wp = WINDOWPOS {
                        hwnd: compact_hwnd,
                        hwndInsertAfter: HWND_TOP,
                        ..Default::default()
                    };
                    unsafe {
                        let _ = SendMessageW(
                            compact_hwnd,
                            WM_WINDOWPOSCHANGING,
                            WPARAM(0),
                            LPARAM((&mut wp as *mut WINDOWPOS) as isize),
                        );
                    }
                    assert_eq!(
                        wp.hwndInsertAfter, HWND_BOTTOM,
                        "WM_WINDOWPOSCHANGING must enforce HWND_BOTTOM in WindowLayer::Desktop"
                    );

                    // External attempt to raise to HWND_TOP must not promote to WS_EX_TOPMOST or steal focus.
                    unsafe {
                        let _ = SetWindowPos(
                            compact_hwnd,
                            HWND_TOP,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        let ex = GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32;
                        assert_eq!(ex & WS_EX_TOPMOST.0, 0);
                        assert_ne!(GetForegroundWindow(), compact_hwnd);
                    }

                    // TaskbarCreated broadcast must recheck desktop layer cleanly without activating.
                    let taskbar_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
                    if taskbar_msg != 0 {
                        unsafe {
                            let _ = PostMessageW(host_hwnd, taskbar_msg, WPARAM(0), LPARAM(0));
                        }
                        thread::sleep(Duration::from_millis(80));
                        unsafe {
                            let ex = GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32;
                            assert_eq!(ex & WS_EX_TOPMOST.0, 0);
                            assert_ne!(GetForegroundWindow(), compact_hwnd);
                        }
                    }

                    // Hide via tray left-click, then reveal_compact_view() -> unhides without activating,
                    // flashes highlight border twice (~600ms), and leaves Desktop layer unchanged.
                    unsafe {
                        let _ = PostMessageW(
                            host_hwnd,
                            WM_TRAY_CALLBACK,
                            WPARAM(1),
                            LPARAM(WM_LBUTTONUP as isize),
                        );
                    }
                    thread::sleep(Duration::from_millis(80));
                    assert!(!unsafe { IsWindowVisible(compact_hwnd).as_bool() });

                    h.reveal_compact_view();
                    thread::sleep(Duration::from_millis(620));
                    unsafe {
                        assert!(
                            IsWindowVisible(compact_hwnd).as_bool(),
                            "reveal_compact_view must re-show hidden compact view"
                        );
                        assert_ne!(
                            GetForegroundWindow(),
                            compact_hwnd,
                            "reveal_compact_view must not steal foreground focus"
                        );
                        let ex = GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32;
                        assert_eq!(
                            ex & WS_EX_TOPMOST.0,
                            0,
                            "reveal_compact_view must not alter WindowLayer::Desktop"
                        );
                    }

                    h.request_exit();
                }));
            },
            |_| {},
        );

        if let Some(join) = worker {
            join.join().expect("worker panicked");
        }
        assert!(result.is_ok(), "Desktop layer smoke failed: {result:?}");

        unsafe {
            assert!(!IsWindow(observed_compact).as_bool());
            assert!(!IsWindow(observed_host).as_bool());
            assert!(
                !IsWindow(observed_anchor).as_bool(),
                "helper desktop anchor HWND was leaked after exit"
            );
        }
    }

    // 3. AlwaysOnTop startup: WS_EX_TOPMOST set without stealing focus, WM_WINDOWPOSCHANGING
    //    does NOT force HWND_BOTTOM, TaskbarCreated and reveal_compact_view preserve AlwaysOnTop.
    {
        let snap_slot = CountingSlot::new(None);
        let inv_slot = CountingSlot::new(InventoryState::Loading);
        let mut worker: Option<thread::JoinHandle<()>> = None;
        let mut observed_host = HWND(std::ptr::null_mut());
        let mut observed_compact = HWND(std::ptr::null_mut());
        let mut observed_anchor = HWND(std::ptr::null_mut());

        let result = DesktopUiHost::run_message_loop(
            AppConfig {
                window_layer: WindowLayer::AlwaysOnTop,
                ..AppConfig::default()
            },
            AutostartStatus::Disabled,
            snap_slot,
            inv_slot,
            |handle| {
                unsafe {
                    observed_host = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                        .expect("host window must exist");
                    observed_compact = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                        .expect("compact window must exist");
                    observed_anchor = FindWindowW(w!("DesktopWidgetsDesktopAnchor"), None)
                        .expect("helper desktop anchor window must exist");

                    let compact_ex = GetWindowLongPtrW(observed_compact, GWL_EXSTYLE) as u32;
                    assert_ne!(
                        compact_ex & WS_EX_TOPMOST.0,
                        0,
                        "AlwaysOnTop compact view must have WS_EX_TOPMOST"
                    );
                    assert_ne!(
                        GetForegroundWindow(),
                        observed_compact,
                        "AlwaysOnTop compact view must still never steal foreground focus"
                    );
                }

                let host_raw = observed_host.0 as usize;
                let compact_raw = observed_compact.0 as usize;
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    let host_hwnd = HWND(host_raw as *mut std::ffi::c_void);
                    let compact_hwnd = HWND(compact_raw as *mut std::ffi::c_void);

                    // WM_WINDOWPOSCHANGING must NOT override hwndInsertAfter in AlwaysOnTop mode.
                    let mut wp = WINDOWPOS {
                        hwnd: compact_hwnd,
                        hwndInsertAfter: HWND_TOP,
                        ..Default::default()
                    };
                    unsafe {
                        let _ = SendMessageW(
                            compact_hwnd,
                            WM_WINDOWPOSCHANGING,
                            WPARAM(0),
                            LPARAM((&mut wp as *mut WINDOWPOS) as isize),
                        );
                    }
                    assert_eq!(
                        wp.hwndInsertAfter, HWND_TOP,
                        "AlwaysOnTop must not force HWND_BOTTOM in WM_WINDOWPOSCHANGING"
                    );

                    // TaskbarCreated must preserve AlwaysOnTop.
                    let taskbar_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
                    if taskbar_msg != 0 {
                        unsafe {
                            let _ = PostMessageW(host_hwnd, taskbar_msg, WPARAM(0), LPARAM(0));
                        }
                        thread::sleep(Duration::from_millis(80));
                    }

                    h.reveal_compact_view();
                    thread::sleep(Duration::from_millis(120));
                    unsafe {
                        let ex = GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32;
                        assert_ne!(
                            ex & WS_EX_TOPMOST.0,
                            0,
                            "AlwaysOnTop must remain active after TaskbarCreated and reveal"
                        );
                        assert_ne!(GetForegroundWindow(), compact_hwnd);
                    }

                    h.request_exit();
                }));
            },
            |_| {},
        );

        if let Some(join) = worker {
            join.join().expect("worker panicked");
        }
        assert!(result.is_ok(), "AlwaysOnTop smoke failed: {result:?}");

        unsafe {
            assert!(!IsWindow(observed_compact).as_bool());
            assert!(!IsWindow(observed_host).as_bool());
            assert!(!IsWindow(observed_anchor).as_bool());
        }
    }
}

#[cfg(feature = "test-support")]
#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_desktop_layer_controller_live_switch_and_win_d_recovery() {
    use desktop_ui::test_support::{
        DesktopLayerController, DesktopShellTopology, discover_desktop_shell_topology,
    };
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SW_SHOWNOACTIVATE,
        ShowWindow, WNDCLASSEXW,
    };

    unsafe extern "system" fn dummy_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let topology = discover_desktop_shell_topology();
    assert_ne!(
        topology,
        DesktopShellTopology::Unavailable,
        "live desktop session must discover Progman or WorkerW topology"
    );
    let desktop_shell_hwnd = HWND(
        topology
            .host_hwnd()
            .expect("available topology must have host_hwnd") as *mut std::ffi::c_void,
    );

    let hinstance: windows::Win32::Foundation::HINSTANCE =
        unsafe { GetModuleHandleW(None).unwrap().into() };
    let class = w!("DesktopWidgetsLayerSmokeDummy");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(dummy_wnd_proc),
        hInstance: hinstance,
        lpszClassName: class,
        ..Default::default()
    };
    let _ = unsafe { RegisterClassExW(&wc) };

    let host_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("SmokeHost"),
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
        .unwrap()
    };
    let compact_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("SmokeCompact"),
            WS_POPUP,
            100,
            100,
            120,
            80,
            None,
            None,
            hinstance,
            None,
        )
        .unwrap()
    };
    unsafe {
        let _ = ShowWindow(compact_hwnd, SW_SHOWNOACTIVATE);
    }

    let mut ctrl = DesktopLayerController::new(host_hwnd, compact_hwnd, WindowLayer::Desktop)
        .expect("DesktopLayerController::new must succeed");
    assert!(ctrl.is_hook_installed());

    // Initially Desktop -> WS_EX_TOPMOST == 0.
    assert_eq!(
        unsafe { GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32 } & WS_EX_TOPMOST.0,
        0
    );

    // Switch to AlwaysOnTop -> WS_EX_TOPMOST != 0 without stealing focus.
    ctrl.apply_layer(WindowLayer::AlwaysOnTop);
    assert_ne!(
        unsafe { GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32 } & WS_EX_TOPMOST.0,
        0
    );
    assert_ne!(unsafe { GetForegroundWindow() }, compact_hwnd);

    // Switch back to Desktop -> WS_EX_TOPMOST cleanly cleared!
    ctrl.apply_layer(WindowLayer::Desktop);
    assert_eq!(
        unsafe { GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32 } & WS_EX_TOPMOST.0,
        0,
        "switching AlwaysOnTop -> Desktop must clear WS_EX_TOPMOST"
    );

    // Simulate Win+D foreground desktop shell event -> raises above desktop shell without
    // setting WS_EX_TOPMOST or stealing focus; then recheck after TaskbarCreated.
    ctrl.handle_foreground_hwnd(desktop_shell_hwnd);
    assert_eq!(
        unsafe { GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32 } & WS_EX_TOPMOST.0,
        0
    );
    assert_ne!(unsafe { GetForegroundWindow() }, compact_hwnd);

    ctrl.recheck_after_taskbar_created();
    assert_ne!(ctrl.topology(), DesktopShellTopology::Unavailable);

    let anchor = ctrl.helper_hwnd();
    drop(ctrl);
    unsafe {
        assert!(!IsWindow(anchor).as_bool());
        let _ = DestroyWindow(compact_hwnd);
        let _ = DestroyWindow(host_hwnd);
    }
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_render_pause_wts_power_and_device_change_forwarding() {
    use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
    use windows::Win32::UI::WindowsAndMessaging::{
        PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, WM_DEVICECHANGE,
        WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };

    #[repr(C)]
    struct ConsoleDisplaySetting {
        power_setting: windows::core::GUID,
        data_length: u32,
        state: u32,
    }

    let snap_slot = CountingSlot::new(None);
    let inv_slot = CountingSlot::new(InventoryState::Loading);
    let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));

    let snap_bg = Arc::clone(&snap_slot);
    let emitted_cb = Arc::clone(&emitted);
    let mut observed_host = HWND(std::ptr::null_mut());
    let mut observed_compact = HWND(std::ptr::null_mut());
    let mut worker: Option<thread::JoinHandle<()>> = None;

    let result = DesktopUiHost::run_message_loop(
        AppConfig::default(),
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            unsafe {
                observed_host = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                    .expect("host window must exist");
                observed_compact = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                    .expect("compact window must exist");
            }

            let host_raw = observed_host.0 as usize;
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                struct ExitOnDrop(UiWakeupHandle);
                impl Drop for ExitOnDrop {
                    fn drop(&mut self) {
                        self.0.request_exit();
                    }
                }
                let _exit_guard = ExitOnDrop(h.clone());

                let host_hwnd = HWND(host_raw as *mut std::ffi::c_void);
                // Let any initial OS-delivered PBT_POWERSETTINGCHANGE (display on) settle first.
                thread::sleep(Duration::from_millis(40));
                let reads_before_pause = snap_bg.read_count();

                // 1. Initial display-on notification produces zero events.
                let display_on = ConsoleDisplaySetting {
                    power_setting: GUID_CONSOLE_DISPLAY_STATE,
                    data_length: 4,
                    state: 1,
                };
                unsafe {
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_POWERBROADCAST,
                        WPARAM(PBT_POWERSETTINGCHANGE as usize),
                        LPARAM((&display_on as *const ConsoleDisplaySetting) as isize),
                    );
                }

                // 2. Session lock enters Render Pause -> single PowerPauseChanged { paused: true }.
                //    Overlapping suspend + display-off + duplicate lock emit zero extra events.
                let display_off = ConsoleDisplaySetting {
                    power_setting: GUID_CONSOLE_DISPLAY_STATE,
                    data_length: 4,
                    state: 0,
                };
                unsafe {
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_WTSSESSION_CHANGE,
                        WPARAM(WTS_SESSION_LOCK as usize),
                        LPARAM(0),
                    );
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_WTSSESSION_CHANGE,
                        WPARAM(WTS_SESSION_LOCK as usize),
                        LPARAM(0),
                    );
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_POWERBROADCAST,
                        WPARAM(PBT_APMSUSPEND as usize),
                        LPARAM(0),
                    );
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_POWERBROADCAST,
                        WPARAM(PBT_POWERSETTINGCHANGE as usize),
                        LPARAM((&display_off as *const ConsoleDisplaySetting) as isize),
                    );
                }

                // 3. Snapshot wakeup during Render Pause is ignored (slot not polled).
                let mut updated = sample_snapshot();
                updated.cpu = MetricValue::Available(CpuMetrics {
                    usage_percent: 65.0,
                    frequency_ghz: MetricValue::Unsupported,
                });
                snap_bg.set(Some(updated));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(60));
                assert_eq!(
                    snap_bg.read_count(),
                    reads_before_pause,
                    "snapshot wakeups must be ignored while Render Pause is active"
                );

                // 4. Three rapid WM_DEVICECHANGE messages forward verbatim with zero debouncing.
                unsafe {
                    for _ in 0..3 {
                        let _ = SendMessageW(host_hwnd, WM_DEVICECHANGE, WPARAM(7), LPARAM(0));
                    }
                }

                // 5. Partial unpauses stay paused; final unlock exits Render Pause, polls latest
                //    snapshot once, and emits PowerPauseChanged { paused: false }.
                unsafe {
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_POWERBROADCAST,
                        WPARAM(PBT_APMRESUMEAUTOMATIC as usize),
                        LPARAM(0),
                    );
                    let _ = SendMessageW(
                        host_hwnd,
                        WM_POWERBROADCAST,
                        WPARAM(PBT_POWERSETTINGCHANGE as usize),
                        LPARAM((&display_on as *const ConsoleDisplaySetting) as isize),
                    );
                    assert_eq!(snap_bg.read_count(), reads_before_pause);

                    let _ = SendMessageW(
                        host_hwnd,
                        WM_WTSSESSION_CHANGE,
                        WPARAM(WTS_SESSION_UNLOCK as usize),
                        LPARAM(0),
                    );
                }
                assert_eq!(
                    snap_bg.read_count(),
                    reads_before_pause + 1,
                    "exiting Render Pause must poll latest snapshot and render once"
                );

                h.request_exit();
            }));
        },
        move |ev| {
            emitted_cb.lock().unwrap().push(ev);
        },
    );

    if let Some(join) = worker {
        join.join().expect("worker panicked");
    }
    assert!(
        result.is_ok(),
        "render pause / WTS / power / device change smoke failed: {result:?}"
    );
    assert_eq!(
        *emitted.lock().unwrap(),
        vec![
            UiEvent::PowerPauseChanged { paused: true },
            UiEvent::DeviceTopologyChanged,
            UiEvent::DeviceTopologyChanged,
            UiEvent::DeviceTopologyChanged,
            UiEvent::PowerPauseChanged { paused: false },
        ]
    );

    // Confirm WTS/power registrations and both HWNDs tore down cleanly.
    unsafe {
        assert!(!IsWindow(observed_compact).as_bool());
        assert!(!IsWindow(observed_host).as_bool());
    }
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn smoke_click_through_startup_passthrough_and_reveal_invariance() {
    const WM_TRAY_CALLBACK: u32 = 0x8000 + 20;
    const CLICK_THROUGH_MASK: u32 = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;

    // Verify both AlwaysOnTop (proves WindowFromPoint really passes through a topmost Compact View)
    // and Desktop (default layer) when starting directly with click_through = true.
    for window_layer in [WindowLayer::AlwaysOnTop, WindowLayer::Desktop] {
        let snap_slot = CountingSlot::new(None);
        let inv_slot = CountingSlot::new(InventoryState::Loading);
        let emitted = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
        let emitted_cb = Arc::clone(&emitted);

        let mut observed_host = HWND(std::ptr::null_mut());
        let mut observed_compact = HWND(std::ptr::null_mut());
        let mut worker: Option<thread::JoinHandle<()>> = None;

        let result = DesktopUiHost::run_message_loop(
            AppConfig {
                click_through: true,
                window_layer,
                ..AppConfig::default()
            },
            AutostartStatus::Disabled,
            snap_slot,
            inv_slot,
            |handle| {
                // Immediately at startup (before entering event loop):
                // WS_EX_LAYERED | WS_EX_TRANSPARENT must already be applied on compact_hwnd.
                unsafe {
                    observed_host = FindWindowW(w!("DesktopWidgetsHostWindow"), None)
                        .expect("host window must exist");
                    observed_compact = FindWindowW(w!("DesktopWidgetsCompactWindow"), None)
                        .expect("compact window must exist");

                    assert!(
                        IsWindowVisible(observed_compact).as_bool(),
                        "compact view must start visible"
                    );
                    let ex = GetWindowLongPtrW(observed_compact, GWL_EXSTYLE) as u32;
                    assert_eq!(
                        ex & CLICK_THROUGH_MASK,
                        CLICK_THROUGH_MASK,
                        "startup click_through=true must apply WS_EX_LAYERED | WS_EX_TRANSPARENT before on_ready ({window_layer:?})"
                    );
                    assert_ne!(
                        ex & WS_EX_NOREDIRECTIONBITMAP.0,
                        0,
                        "WS_EX_NOREDIRECTIONBITMAP must remain intact"
                    );
                    assert_ne!(
                        GetForegroundWindow(),
                        observed_compact,
                        "click-through startup must never steal foreground focus"
                    );
                }

                let host_raw = observed_host.0 as usize;
                let compact_raw = observed_compact.0 as usize;
                let h = handle.clone();
                worker = Some(thread::spawn(move || {
                    struct ExitOnDrop(UiWakeupHandle);
                    impl Drop for ExitOnDrop {
                        fn drop(&mut self) {
                            self.0.request_exit();
                        }
                    }
                    let _exit_guard = ExitOnDrop(h.clone());

                    let host_hwnd = HWND(host_raw as *mut std::ffi::c_void);
                    let compact_hwnd = HWND(compact_raw as *mut std::ffi::c_void);

                    let mut rect = RECT::default();
                    unsafe {
                        GetWindowRect(compact_hwnd, &mut rect)
                            .expect("GetWindowRect must succeed");
                    }
                    let center = POINT {
                        x: (rect.left + rect.right) / 2,
                        y: (rect.top + rect.bottom) / 2,
                    };

                    // 1. Pointer hit-testing passes through compact_hwnd immediately after startup.
                    thread::sleep(Duration::from_millis(60));
                    let hit_startup = unsafe { WindowFromPoint(center) };
                    assert_ne!(
                        hit_startup, compact_hwnd,
                        "pointer hit-testing must pass through compact_hwnd at startup ({window_layer:?})"
                    );

                    // 2. reveal_compact_view() while visible preserves WS_EX_LAYERED | WS_EX_TRANSPARENT
                    //    and pointer passthrough.
                    h.reveal_compact_view();
                    thread::sleep(Duration::from_millis(180));
                    unsafe {
                        let ex = GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32;
                        assert_eq!(
                            ex & CLICK_THROUGH_MASK,
                            CLICK_THROUGH_MASK,
                            "reveal_compact_view while visible must not clear click-through ({window_layer:?})"
                        );
                        assert_ne!(
                            WindowFromPoint(center),
                            compact_hwnd,
                            "pointer passthrough must remain intact after visible reveal ({window_layer:?})"
                        );
                    }

                    // 3. Hide via tray left-click, then reveal_compact_view() to wake from hidden:
                    //    must re-show without activating and preserve WS_EX_LAYERED | WS_EX_TRANSPARENT.
                    unsafe {
                        let _ = PostMessageW(
                            host_hwnd,
                            WM_TRAY_CALLBACK,
                            WPARAM(1),
                            LPARAM(WM_LBUTTONUP as isize),
                        );
                    }
                    thread::sleep(Duration::from_millis(80));
                    assert!(!unsafe { IsWindowVisible(compact_hwnd).as_bool() });

                    h.reveal_compact_view();
                    thread::sleep(Duration::from_millis(180));
                    unsafe {
                        assert!(
                            IsWindowVisible(compact_hwnd).as_bool(),
                            "reveal_compact_view must unhide compact view ({window_layer:?})"
                        );
                        let ex = GetWindowLongPtrW(compact_hwnd, GWL_EXSTYLE) as u32;
                        assert_eq!(
                            ex & CLICK_THROUGH_MASK,
                            CLICK_THROUGH_MASK,
                            "reveal_compact_view from hidden must preserve WS_EX_LAYERED | WS_EX_TRANSPARENT ({window_layer:?})"
                        );
                        assert_ne!(
                            WindowFromPoint(center),
                            compact_hwnd,
                            "pointer passthrough must survive reveal from hidden ({window_layer:?})"
                        );
                        assert_ne!(
                            GetForegroundWindow(),
                            compact_hwnd,
                            "reveal_compact_view must not steal focus ({window_layer:?})"
                        );
                    }

                    h.request_exit();
                }));
            },
            move |ev| emitted_cb.lock().unwrap().push(ev),
        );

        if let Some(join) = worker {
            join.join().expect("worker panicked");
        }
        assert!(
            result.is_ok(),
            "click-through smoke ({window_layer:?}) failed: {result:?}"
        );
        assert!(
            emitted.lock().unwrap().is_empty(),
            "startup and reveal_compact_view must emit zero UiEvents"
        );

        unsafe {
            assert!(!IsWindow(observed_compact).as_bool());
            assert!(!IsWindow(observed_host).as_bool());
        }
    }
}
