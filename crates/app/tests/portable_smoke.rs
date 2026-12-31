#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use app::runtime::ON_READY_LOG_MARKER;
use tempfile::TempDir;
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_ENDSESSION,
};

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

    fn id(&self) -> u32 {
        self.child.as_ref().expect("child already consumed").id()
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
    hwnds: Vec<HWND>,
}

unsafe extern "system" fn collect_process_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam as *mut EnumContext) };
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == ctx.target_pid {
        ctx.hwnds.push(hwnd);
    }
    1
}

fn find_windows_for_pid(pid: u32) -> Vec<HWND> {
    let mut ctx = EnumContext {
        target_pid: pid,
        hwnds: Vec::new(),
    };
    unsafe {
        EnumWindows(
            Some(collect_process_windows),
            &mut ctx as *mut EnumContext as LPARAM,
        );
    }
    ctx.hwnds
}

#[test]
#[ignore = "requires interactive Windows desktop session"]
fn portable_real_binary_starts_renders_and_exits_cleanly() {
    let temp_dir = TempDir::new().expect("create portable temp dir");
    fs::write(temp_dir.path().join("portable"), b"").expect("create portable marker");

    let exe_src = Path::new(env!("CARGO_BIN_EXE_desktop_widgets"));
    let exe_dst = temp_dir.path().join("desktop_widgets.exe");
    fs::copy(exe_src, &exe_dst).expect("copy desktop_widgets.exe into portable temp dir");

    let child = Command::new(&exe_dst)
        .arg("--log-level")
        .arg("info")
        .current_dir(temp_dir.path())
        .spawn()
        .expect("spawn desktop_widgets.exe");
    let mut guard = ChildGuard::new(child);

    let logs_dir = temp_dir.path().join("logs");
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut ready_seen = false;
    while Instant::now() < ready_deadline {
        if let Some(status) = guard.as_mut().try_wait().expect("poll child") {
            let logs = read_all_logs(&logs_dir);
            panic!("desktop_widgets.exe exited prematurely with {status}; logs:\n{logs}");
        }
        if read_all_logs(&logs_dir).contains(ON_READY_LOG_MARKER) {
            ready_seen = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        ready_seen,
        "timed out waiting for '{ON_READY_LOG_MARKER}' in portable logs:\n{}",
        read_all_logs(&logs_dir)
    );

    assert!(
        temp_dir.path().join("config.toml").exists(),
        "portable config.toml should be initialized"
    );

    // Allow metrics worker to take an initial sample and verify process stays alive.
    thread::sleep(Duration::from_millis(250));
    assert!(
        guard.as_mut().try_wait().expect("poll child").is_none(),
        "desktop_widgets.exe should remain running after startup"
    );

    let hwnds = find_windows_for_pid(guard.id());
    assert!(
        !hwnds.is_empty(),
        "expected at least one top-level window for desktop_widgets.exe"
    );
    for hwnd in hwnds {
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
}
