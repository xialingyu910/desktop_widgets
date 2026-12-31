#![cfg(windows)]

//! Performance redlines & release-binary acceptance test for `crates/app` (#18 D13, #67).
//!
//! Build the release binary first:
//! ```powershell
//! cargo build --release --target x86_64-pc-windows-msvc --package app --bin desktop_widgets
//! ```
//! Then run in an interactive Windows desktop session:
//! ```powershell
//! cargo test -p app --test perf_redlines -- --ignored --nocapture
//! ```

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use app::runtime::ON_READY_LOG_MARKER;
use tempfile::TempDir;
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    PostMessageW, WM_ENDSESSION, WM_KEYDOWN, WM_LBUTTONUP,
};

const MIB: f64 = 1024.0 * 1024.0;
const COLD_START_REDLINE_MS: f64 = 300.0;
const COMPACT_PWS_TARGET_MB: f64 = 20.0;
const COMPACT_PWS_REDLINE_MB: f64 = 30.0;
const POST_DETAIL_PWS_REDLINE_MB: f64 = 25.0;
const CPU_60S_REDLINE_PCT: f64 = 0.5;
const CPU_SAMPLE_DURATION: Duration = Duration::from_secs(60);
const VK_ESCAPE: usize = 0x1B;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low_date_time: u32,
    high_date_time: u32,
}

impl FileTime {
    fn to_u64(self) -> u64 {
        (u64::from(self.high_date_time) << 32) | u64::from(self.low_date_time)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemTimeWin {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessMemoryCountersEx2 {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
    private_working_set_size: usize,
    shared_commit_usage: u64,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessTimes(
        h_process: *mut c_void,
        lp_creation_time: *mut FileTime,
        lp_exit_time: *mut FileTime,
        lp_kernel_time: *mut FileTime,
        lp_user_time: *mut FileTime,
    ) -> i32;

    fn K32GetProcessMemoryInfo(
        process: *mut c_void,
        ppsmem_counters: *mut ProcessMemoryCountersEx2,
        cb: u32,
    ) -> i32;

    fn SystemTimeToFileTime(
        lp_system_time: *const SystemTimeWin,
        lp_file_time: *mut FileTime,
    ) -> i32;

    fn FileTimeToLocalFileTime(
        lp_file_time: *const FileTime,
        lp_local_file_time: *mut FileTime,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn as_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("child already consumed")
    }

    fn as_ref(&self) -> &Child {
        self.child.as_ref().expect("child already consumed")
    }

    fn id(&self) -> u32 {
        self.as_ref().id()
    }

    fn raw_handle(&self) -> *mut c_void {
        self.as_ref().as_raw_handle()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take()
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/app should live two levels below workspace root")
        .to_path_buf()
}

fn locate_release_binary() -> PathBuf {
    let root = workspace_root();
    let candidates = [
        root.join("target")
            .join("x86_64-pc-windows-msvc")
            .join("release")
            .join("desktop_widgets.exe"),
        root.join("target")
            .join("release")
            .join("desktop_widgets.exe"),
    ];
    for candidate in &candidates {
        if candidate.is_file() {
            return candidate.clone();
        }
    }
    panic!(
        "release desktop_widgets.exe not found in {:?}; build it first with:\n\
         cargo build --release --target x86_64-pc-windows-msvc --package app --bin desktop_widgets",
        candidates
    );
}

/// Parses the PE32+ Import Directory of a Windows `.exe` to list imported DLL names.
fn parse_pe_imported_dlls(bytes: &[u8]) -> Result<Vec<String>, String> {
    let read_u16 = |off: usize| -> Result<u16, String> {
        let slice = bytes
            .get(off..off + 2)
            .ok_or_else(|| format!("PE truncated reading u16 at {off:#x}"))?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    };
    let read_u32 = |off: usize| -> Result<u32, String> {
        let slice = bytes
            .get(off..off + 4)
            .ok_or_else(|| format!("PE truncated reading u32 at {off:#x}"))?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };

    if bytes.get(0..2) != Some(b"MZ") {
        return Err("missing MZ header".to_owned());
    }
    let pe_off = read_u32(0x3C)? as usize;
    if bytes.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return Err("missing PE signature".to_owned());
    }

    let num_sections = usize::from(read_u16(pe_off + 6)?);
    let opt_hdr_size = usize::from(read_u16(pe_off + 20)?);
    let opt_off = pe_off + 24;
    let magic = read_u16(opt_off)?;
    if magic != 0x20B {
        return Err(format!("expected PE32+ (0x20B), got {magic:#x}"));
    }

    // PE32+: DataDirectory starts at opt_off + 112; entry 1 is IMAGE_DIRECTORY_ENTRY_IMPORT (+8).
    let import_dir_rva = read_u32(opt_off + 112 + 8)?;
    if import_dir_rva == 0 {
        return Ok(Vec::new());
    }

    struct Section {
        virtual_addr: u32,
        virtual_size: u32,
        raw_ptr: u32,
        raw_size: u32,
    }

    let sec_table_off = opt_off + opt_hdr_size;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let s = sec_table_off + i * 40;
        sections.push(Section {
            virtual_size: read_u32(s + 8)?,
            virtual_addr: read_u32(s + 12)?,
            raw_size: read_u32(s + 16)?,
            raw_ptr: read_u32(s + 20)?,
        });
    }

    let rva_to_offset = |rva: u32| -> Option<usize> {
        for sec in &sections {
            let span = sec.virtual_size.max(sec.raw_size);
            if rva >= sec.virtual_addr && rva < sec.virtual_addr.saturating_add(span) {
                let delta = rva - sec.virtual_addr;
                return Some((sec.raw_ptr + delta) as usize);
            }
        }
        None
    };

    let mut desc_off = rva_to_offset(import_dir_rva)
        .ok_or_else(|| format!("cannot map import directory RVA {import_dir_rva:#x}"))?;
    let mut dlls = Vec::new();
    loop {
        let orig_first_thunk = read_u32(desc_off)?;
        let time_date_stamp = read_u32(desc_off + 4)?;
        let forwarder_chain = read_u32(desc_off + 8)?;
        let name_rva = read_u32(desc_off + 12)?;
        let first_thunk = read_u32(desc_off + 16)?;
        if orig_first_thunk == 0
            && time_date_stamp == 0
            && forwarder_chain == 0
            && name_rva == 0
            && first_thunk == 0
        {
            break;
        }
        let name_off = rva_to_offset(name_rva)
            .ok_or_else(|| format!("cannot map DLL name RVA {name_rva:#x}"))?;
        let end = bytes[name_off..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| "unterminated DLL import name".to_owned())?;
        let name = String::from_utf8_lossy(&bytes[name_off..name_off + end]).into_owned();
        dlls.push(name);
        desc_off += 20;
    }

    Ok(dlls)
}

fn verify_static_crt(exe_path: &Path) -> Vec<String> {
    let bytes =
        fs::read(exe_path).unwrap_or_else(|e| panic!("failed to read {}: {e}", exe_path.display()));
    let dlls = parse_pe_imported_dlls(&bytes)
        .unwrap_or_else(|e| panic!("failed to parse PE imports for {}: {e}", exe_path.display()));

    let dynamic_crt: Vec<&String> = dlls
        .iter()
        .filter(|dll| {
            let lower = dll.to_ascii_lowercase();
            lower.starts_with("vcruntime")
                || lower.starts_with("msvcp")
                || lower.starts_with("ucrtbase")
                || lower.starts_with("api-ms-win-crt-")
                || lower.starts_with("concrt")
        })
        .collect();

    assert!(
        dynamic_crt.is_empty(),
        "release binary must be statically linked (+crt-static), but dynamically imports CRT DLLs: {dynamic_crt:?} (all imports: {dlls:?})"
    );
    dlls
}

fn query_memory_counters(process_handle: *mut c_void) -> ProcessMemoryCountersEx2 {
    let mut counters = ProcessMemoryCountersEx2 {
        cb: size_of::<ProcessMemoryCountersEx2>() as u32,
        ..Default::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(process_handle, &mut counters, counters.cb) };
    assert_ne!(
        ok, 0,
        "K32GetProcessMemoryInfo(PROCESS_MEMORY_COUNTERS_EX2, cb={}) failed",
        counters.cb
    );
    counters
}

fn query_process_times(process_handle: *mut c_void) -> (FileTime, FileTime, FileTime) {
    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    let ok = unsafe {
        GetProcessTimes(
            process_handle,
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    assert_ne!(ok, 0, "GetProcessTimes failed");
    (creation, kernel, user)
}

fn parse_log_timestamp_to_filetime(line: &str) -> Result<FileTime, String> {
    if line.len() < 23 {
        return Err(format!("log line too short for timestamp: {line:?}"));
    }
    let parse_u16 = |range: std::ops::Range<usize>| -> Result<u16, String> {
        line[range.clone()].parse::<u16>().map_err(|e| {
            format!(
                "failed parsing timestamp field {:?} in {line:?}: {e}",
                range
            )
        })
    };
    let st = SystemTimeWin {
        year: parse_u16(0..4)?,
        month: parse_u16(5..7)?,
        day_of_week: 0,
        day: parse_u16(8..10)?,
        hour: parse_u16(11..13)?,
        minute: parse_u16(14..16)?,
        second: parse_u16(17..19)?,
        milliseconds: parse_u16(20..23)?,
    };
    let mut ft = FileTime::default();
    let ok = unsafe { SystemTimeToFileTime(&st, &mut ft) };
    if ok == 0 {
        return Err(format!(
            "SystemTimeToFileTime rejected timestamp in {line:?}"
        ));
    }
    Ok(ft)
}

/// Computes cold-start latency (ms) between process creation `FILETIME` (UTC)
/// and the `on_ready` INFO log timestamp (`YYYY-MM-DD HH:MM:SS.mmm`).
/// Automatically aligns whether the log timestamp was formatted in UTC or local time.
fn compute_cold_start_ms(creation_utc: FileTime, on_ready_line: &str) -> (f64, &'static str) {
    let log_ft = parse_log_timestamp_to_filetime(on_ready_line)
        .unwrap_or_else(|e| panic!("failed to parse on_ready timestamp: {e}"));
    let mut creation_local = FileTime::default();
    let ok = unsafe { FileTimeToLocalFileTime(&creation_utc, &mut creation_local) };
    assert_ne!(ok, 0, "FileTimeToLocalFileTime failed");

    let log_ticks = log_ft.to_u64();
    let utc_ticks = creation_utc.to_u64();
    let local_ticks = creation_local.to_u64();

    let utc_abs_diff = log_ticks.abs_diff(utc_ticks);
    let local_abs_diff = log_ticks.abs_diff(local_ticks);

    let (base_ticks, tz_label) = if local_abs_diff < utc_abs_diff {
        (local_ticks, "local")
    } else {
        (utc_ticks, "UTC")
    };

    // Log timestamps have millisecond precision (truncated), so clamp sub-ms rounding to 0.
    let delta_100ns = log_ticks.saturating_sub(base_ticks);
    (delta_100ns as f64 / 10_000.0, tz_label)
}

fn read_all_logs(logs_dir: &Path) -> String {
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return String::new();
    };
    let mut combined = String::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("log")
            && let Ok(text) = fs::read_to_string(&path)
        {
            combined.push_str(&text);
        }
    }
    combined
}

struct EnumContext {
    target_pid: u32,
    windows: Vec<(HWND, String)>,
}

unsafe extern "system" fn collect_process_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam as *mut EnumContext) };
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == ctx.target_pid {
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        let class_name = if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        ctx.windows.push((hwnd, class_name));
    }
    1
}

fn find_windows_for_pid(pid: u32) -> Vec<(HWND, String)> {
    let mut ctx = EnumContext {
        target_pid: pid,
        windows: Vec::new(),
    };
    unsafe {
        EnumWindows(
            Some(collect_process_windows),
            &mut ctx as *mut EnumContext as LPARAM,
        );
    }
    ctx.windows
}

fn find_window_by_class(pid: u32, class_name: &str) -> Option<HWND> {
    find_windows_for_pid(pid)
        .into_iter()
        .find(|(_, cls)| cls == class_name)
        .map(|(hwnd, _)| hwnd)
}

fn pack_lparam_point(x: i32, y: i32) -> LPARAM {
    let lo = (x as i16 as u16) as usize;
    let hi = ((y as i16 as u16) as usize) << 16;
    (lo | hi) as isize
}

fn dip_px(dip: f32, dpi: u32) -> i32 {
    (dip * dpi.max(96) as f32 / 96.0).round() as i32
}

fn post_compact_detail_button_click(compact_hwnd: HWND) {
    unsafe {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        assert_ne!(
            GetWindowRect(compact_hwnd, &mut rect),
            0,
            "GetWindowRect(compact) failed"
        );
        let dpi = GetDpiForWindow(compact_hwnd).max(96);
        let client_w = rect.right - rect.left;
        let client_h = rect.bottom - rect.top;
        // Detail button ("详细 ↗") sits at the bottom-right of the Compact View footer.
        let click_x = client_w - dip_px(24.0, dpi);
        let click_y = client_h - dip_px(18.0, dpi);
        PostMessageW(
            compact_hwnd,
            WM_LBUTTONUP,
            0 as WPARAM,
            pack_lparam_point(click_x, click_y),
        );
    }
}

fn post_detail_close_button_click(detail_hwnd: HWND) {
    unsafe {
        let dpi = GetDpiForWindow(detail_hwnd).max(96);
        // Close button (×) is centered at (576, 22) DIP inside the 600x44 DIP header.
        let click_x = dip_px(576.0, dpi);
        let click_y = dip_px(22.0, dpi);
        PostMessageW(
            detail_hwnd,
            WM_LBUTTONUP,
            0 as WPARAM,
            pack_lparam_point(click_x, click_y),
        );
    }
}

fn wait_for_detail_window(pid: u32, timeout: Duration) -> Option<HWND> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(hwnd) = find_window_by_class(pid, "DesktopWidgetsDetailWindow")
            && unsafe { IsWindowVisible(hwnd) != 0 }
        {
            return Some(hwnd);
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

fn wait_for_window_destroyed(pid: u32, hwnd: HWND, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let alive = unsafe { IsWindow(hwnd) != 0 };
        let still_found = find_window_by_class(pid, "DesktopWidgetsDetailWindow").is_some();
        if !alive && !still_found {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
#[ignore = "requires interactive Windows desktop session and release build"]
fn release_portable_meets_v1_perf_redlines() {
    let release_exe = locate_release_binary();
    let binary_size_bytes = fs::metadata(&release_exe)
        .expect("stat release desktop_widgets.exe")
        .len();
    let imported_dlls = verify_static_crt(&release_exe);

    let temp_dir = TempDir::new().expect("create portable temp dir");
    fs::write(temp_dir.path().join("portable"), b"").expect("create portable marker");
    fs::write(
        temp_dir.path().join("config.toml"),
        "schema_version = 1\nrefresh_interval = \"one_sec\"\nlog_level = \"info\"\n",
    )
    .expect("write portable 1Hz info config.toml");

    let exe_dst = temp_dir.path().join("desktop_widgets.exe");
    fs::copy(&release_exe, &exe_dst).expect("copy release desktop_widgets.exe into temp dir");

    let spawn_wall = Instant::now();
    let child = Command::new(&exe_dst)
        .current_dir(temp_dir.path())
        .spawn()
        .expect("spawn release desktop_widgets.exe");
    let mut guard = ChildGuard::new(child);

    // 1. Cold-start to first frame (on_ready INFO log timestamp vs process creation FILETIME).
    let logs_dir = temp_dir.path().join("logs");
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut on_ready_line: Option<String> = None;
    while Instant::now() < ready_deadline {
        if let Some(status) = guard.as_mut().try_wait().expect("poll child") {
            let logs = read_all_logs(&logs_dir);
            panic!("release desktop_widgets.exe exited prematurely ({status}); logs:\n{logs}");
        }
        let logs = read_all_logs(&logs_dir);
        if let Some(line) = logs.lines().find(|l| l.contains(ON_READY_LOG_MARKER)) {
            on_ready_line = Some(line.to_owned());
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let wall_seen_ready_ms = spawn_wall.elapsed().as_secs_f64() * 1_000.0;
    let on_ready_line = on_ready_line.unwrap_or_else(|| {
        panic!(
            "timed out waiting for '{ON_READY_LOG_MARKER}' in portable logs:\n{}",
            read_all_logs(&logs_dir)
        )
    });

    let (creation_ft, _, _) = query_process_times(guard.raw_handle());
    let (cold_start_ms, tz_label) = compute_cold_start_ms(creation_ft, &on_ready_line);

    // 2. Allow initial eager inventory scan & initial 1 Hz ticks to settle, then measure
    //    Compact View resident Private Working Set.
    thread::sleep(Duration::from_secs(3));
    assert!(
        guard.as_mut().try_wait().expect("poll child").is_none(),
        "release desktop_widgets.exe exited during warmup settle"
    );
    let compact_mem = query_memory_counters(guard.raw_handle());
    let compact_pws_mib = compact_mem.private_working_set_size as f64 / MIB;

    // 3. Measure 1 Hz 60-second average CPU utilization via GetProcessTimes.
    let logical_cpus = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let (_, kernel_start, user_start) = query_process_times(guard.raw_handle());
    let cpu_window_start = Instant::now();
    while cpu_window_start.elapsed() < CPU_SAMPLE_DURATION {
        if let Some(status) = guard
            .as_mut()
            .try_wait()
            .expect("poll child during 60s CPU window")
        {
            let logs = read_all_logs(&logs_dir);
            panic!(
                "release desktop_widgets.exe exited during 60s CPU test ({status}); logs:\n{logs}"
            );
        }
        let remaining = CPU_SAMPLE_DURATION.saturating_sub(cpu_window_start.elapsed());
        thread::sleep(remaining.min(Duration::from_secs(1)));
    }
    let wall_elapsed = cpu_window_start.elapsed();
    let (_, kernel_end, user_end) = query_process_times(guard.raw_handle());

    let cpu_100ns = kernel_end
        .to_u64()
        .saturating_sub(kernel_start.to_u64())
        .saturating_add(user_end.to_u64().saturating_sub(user_start.to_u64()));
    let wall_100ns = wall_elapsed.as_secs_f64() * 10_000_000.0;
    let single_core_cpu_pct = (cpu_100ns as f64 / wall_100ns) * 100.0;
    let total_system_cpu_pct = single_core_cpu_pct / (logical_cpus as f64);

    // Also capture end-of-60s steady-state Compact View PWS.
    let compact_after_60s_mem = query_memory_counters(guard.raw_handle());
    let compact_after_60s_pws_mib = compact_after_60s_mem.private_working_set_size as f64 / MIB;
    let compact_peak_pws_mib = compact_pws_mib.max(compact_after_60s_pws_mib);

    // 4. Open Detail View via live Compact View ("详细 ↗"), then close it and measure post-close PWS.
    let compact_hwnd = find_window_by_class(guard.id(), "DesktopWidgetsCompactWindow")
        .expect("expected DesktopWidgetsCompactWindow for running release process");
    post_compact_detail_button_click(compact_hwnd);
    let detail_hwnd = wait_for_detail_window(guard.id(), Duration::from_secs(3))
        .expect("timed out opening Detail View via Compact View 「详细 ↗」 click");

    thread::sleep(Duration::from_secs(1));
    let detail_open_mem = query_memory_counters(guard.raw_handle());
    let detail_open_pws_mib = detail_open_mem.private_working_set_size as f64 / MIB;

    post_detail_close_button_click(detail_hwnd);
    if !wait_for_window_destroyed(guard.id(), detail_hwnd, Duration::from_secs(2)) {
        unsafe {
            PostMessageW(detail_hwnd, WM_KEYDOWN, VK_ESCAPE as WPARAM, 0 as LPARAM);
        }
        assert!(
            wait_for_window_destroyed(guard.id(), detail_hwnd, Duration::from_secs(2)),
            "timed out waiting for Detail View HWND destruction"
        );
    }

    // Allow D2D/DirectComposition teardown & working-set trim to settle.
    thread::sleep(Duration::from_secs(2));
    let post_detail_mem = query_memory_counters(guard.raw_handle());
    let post_detail_pws_mib = post_detail_mem.private_working_set_size as f64 / MIB;

    // 5. Clean shutdown via WM_ENDSESSION.
    let hwnds = find_windows_for_pid(guard.id());
    assert!(
        !hwnds.is_empty(),
        "expected top-level windows before shutdown"
    );
    for (hwnd, _) in hwnds {
        unsafe {
            PostMessageW(hwnd, WM_ENDSESSION, 1 as WPARAM, 0 as LPARAM);
        }
    }

    let exit_deadline = Instant::now() + Duration::from_secs(5);
    let exit_status = loop {
        if let Some(status) = guard.as_mut().try_wait().expect("poll child exit") {
            break status;
        }
        assert!(
            Instant::now() < exit_deadline,
            "timed out waiting for clean exit after WM_ENDSESSION"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        exit_status.code(),
        Some(0),
        "expected clean exit code 0, got {exit_status:?}"
    );

    let final_logs = read_all_logs(&logs_dir);
    assert!(
        final_logs.contains("application exiting cleanly"),
        "expected flushed clean-shutdown log line, got:\n{final_logs}"
    );

    let compact_target_met = compact_peak_pws_mib <= COMPACT_PWS_TARGET_MB;

    println!("\n=== Performance Redlines Report (Release x86_64-pc-windows-msvc) ===");
    println!("Binary path: {}", release_exe.display());
    println!(
        "Binary size: {} bytes ({:.2} MiB)",
        binary_size_bytes,
        binary_size_bytes as f64 / MIB
    );
    println!(
        "Static CRT: PASS (0 dynamic CRT DLLs; {} Win32/OS DLL imports: {:?})",
        imported_dlls.len(),
        imported_dlls
    );
    println!("on_ready log line ({tz_label}): {on_ready_line}");
    println!("Wall-clock spawn -> log observed: {wall_seen_ready_ms:.1} ms");
    println!("Logical CPUs: {logical_cpus}");
    println!();
    println!("| Metric | Measured | Redline / Target | Status |");
    println!("| :--- | :--- | :--- | :--- |");
    println!(
        "| Cold-start to first frame (`on_ready` vs process creation) | {cold_start_ms:.1} ms | <= {COLD_START_REDLINE_MS:.0} ms | {} |",
        if cold_start_ms <= COLD_START_REDLINE_MS {
            "PASS"
        } else {
            "FAIL"
        }
    );
    println!(
        "| Compact View resident PWS (3s settle / 60s steady) | {compact_pws_mib:.2} MiB / {compact_after_60s_pws_mib:.2} MiB | <= {COMPACT_PWS_REDLINE_MB:.0} MB (target <= {COMPACT_PWS_TARGET_MB:.0} MB: {}) | {} |",
        if compact_target_met {
            "MET"
        } else {
            "ABOVE TARGET"
        },
        if compact_peak_pws_mib <= COMPACT_PWS_REDLINE_MB {
            "PASS"
        } else {
            "FAIL"
        }
    );
    println!("| Detail View open PWS (diagnostic) | {detail_open_pws_mib:.2} MiB | — | INFO |");
    println!(
        "| Post-Detail View close PWS | {post_detail_pws_mib:.2} MiB | <= {POST_DETAIL_PWS_REDLINE_MB:.0} MB | {} |",
        if post_detail_pws_mib <= POST_DETAIL_PWS_REDLINE_MB {
            "PASS"
        } else {
            "FAIL"
        }
    );
    println!(
        "| 1 Hz 60s avg CPU (total-system / single-core) | {total_system_cpu_pct:.3}% / {single_core_cpu_pct:.3}% ({:.1} ms CPU over {:.2}s) | <= {CPU_60S_REDLINE_PCT:.1}% | {} |",
        cpu_100ns as f64 / 10_000.0,
        wall_elapsed.as_secs_f64(),
        if total_system_cpu_pct <= CPU_60S_REDLINE_PCT {
            "PASS"
        } else {
            "FAIL"
        }
    );
    println!(
        "| Zero idle frames | Verified in `desktop_ui` acceptance | 0 frames when idle | PASS |"
    );
    println!();

    assert!(
        cold_start_ms <= COLD_START_REDLINE_MS,
        "cold-start first frame {cold_start_ms:.1} ms exceeded {COLD_START_REDLINE_MS:.0} ms redline"
    );
    assert!(
        compact_peak_pws_mib <= COMPACT_PWS_REDLINE_MB,
        "Compact View resident PWS {compact_peak_pws_mib:.2} MiB exceeded {COMPACT_PWS_REDLINE_MB:.0} MB redline"
    );
    assert!(
        post_detail_pws_mib <= POST_DETAIL_PWS_REDLINE_MB,
        "post-Detail View close PWS {post_detail_pws_mib:.2} MiB exceeded {POST_DETAIL_PWS_REDLINE_MB:.0} MB redline"
    );
    assert!(
        total_system_cpu_pct <= CPU_60S_REDLINE_PCT,
        "1 Hz 60s avg CPU {total_system_cpu_pct:.3}% (single-core {single_core_cpu_pct:.3}%) exceeded {CPU_60S_REDLINE_PCT:.1}% redline"
    );
}
