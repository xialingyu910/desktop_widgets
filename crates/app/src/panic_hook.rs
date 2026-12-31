use std::any::Any;
use std::panic::PanicHookInfo;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use desktop_ui::UiWakeupHandle;

/// Exit code used whenever any thread panics under the global panic hook.
pub const PANIC_EXIT_CODE: i32 = 101;

const CONCURRENT_PANIC_FALLBACK_WAIT: Duration = Duration::from_millis(500);
const REDACTED_GUID: &str = "[REDACTED-GUID]";
const REDACTED_MAC: &str = "[REDACTED-MAC]";
const NON_STRING_PAYLOAD: &str = "<non-string panic payload>";
const UNNAMED_THREAD: &str = "<unnamed>";
const UNKNOWN_LOCATION: &str = "<unknown>";

static TRAY_CLEANUP_HANDLE: OnceLock<UiWakeupHandle> = OnceLock::new();
static PANIC_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Registers the live [`UiWakeupHandle`] once `on_ready` fires so a later panic
/// on any thread can remove the tray icon on a best-effort basis before exit.
pub fn register_tray_cleanup_handle(handle: UiWakeupHandle) {
    let _ = TRAY_CLEANUP_HANDLE.set(handle);
}

/// Reports whether a [`UiWakeupHandle`] has been registered for best-effort
/// tray cleanup on panic.
pub fn has_tray_cleanup_handle() -> bool {
    TRAY_CLEANUP_HANDLE.get().is_some()
}

/// Installs the process-wide fatal panic hook.
///
/// Any panic on any thread logs redacted context (thread name, location, and
/// message), flushes the active logger, removes the tray icon on a best-effort
/// basis if `on_ready` has registered a [`UiWakeupHandle`], and terminates the
/// entire process silently with [`PANIC_EXIT_CODE`] (`101`).
pub fn install() {
    std::panic::set_hook(Box::new(on_panic));
}

fn on_panic(info: &PanicHookInfo<'_>) {
    if PANIC_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // Another thread is already flushing the primary panic log and cleaning up the tray.
        // Wait briefly so we don't truncate its log write, then force silent exit if it stalls.
        thread::sleep(CONCURRENT_PANIC_FALLBACK_WAIT);
        std::process::exit(PANIC_EXIT_CODE);
    }

    let current_thread = thread::current();
    let location = info
        .location()
        .map(|loc| (loc.file(), loc.line(), loc.column()));
    let raw_message = extract_panic_payload(info.payload());
    let report = build_panic_report(current_thread.name(), location, raw_message);

    handle_panic_report(
        &report,
        |line| {
            log::error!(target: "app::panic", "{line}");
            log::logger().flush();
        },
        TRAY_CLEANUP_HANDLE
            .get()
            .map(|handle| move || handle.cleanup_tray_best_effort()),
        |code| std::process::exit(code),
    );
}

/// Redacted, log-ready summary of a fatal panic event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanicReport {
    pub thread_name: String,
    pub location: String,
    pub message: String,
}

/// Extracts a human-readable message from a panic payload (`&str` or `String`),
/// falling back to a fixed placeholder for non-string payloads.
pub fn extract_panic_payload(payload: &(dyn Any + Send)) -> &str {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        msg
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.as_str()
    } else {
        NON_STRING_PAYLOAD
    }
}

/// Builds a redacted [`PanicReport`] from raw thread name, source location, and
/// panic message.
pub fn build_panic_report(
    thread_name: Option<&str>,
    location: Option<(&str, u32, u32)>,
    raw_message: &str,
) -> PanicReport {
    let redacted_thread = match thread_name {
        Some(name) if !name.is_empty() => redact_sensitive_text(name),
        _ => UNNAMED_THREAD.to_owned(),
    };

    let redacted_location = match location {
        Some((file, line, column)) => {
            format!("{}:{line}:{column}", redact_sensitive_text(file))
        }
        None => UNKNOWN_LOCATION.to_owned(),
    };

    PanicReport {
        thread_name: redacted_thread,
        location: redacted_location,
        message: redact_sensitive_text(raw_message),
    }
}

/// Formats a redacted [`PanicReport`] into a single log message.
pub fn format_panic_log_line(report: &PanicReport) -> String {
    format!(
        "fatal panic on thread '{}' at {}: {}",
        report.thread_name, report.location, report.message
    )
}

/// Executes the ordered fatal panic sequence:
/// 1. Log and flush the redacted panic summary.
/// 2. If `tray_cleanup` is present (post-`on_ready`), run best-effort tray removal.
/// 3. Terminate the process with [`PANIC_EXIT_CODE`] (`101`).
pub fn handle_panic_report<LogFn, CleanupFn, ExitFn>(
    report: &PanicReport,
    log_and_flush: LogFn,
    tray_cleanup: Option<CleanupFn>,
    exit: ExitFn,
) where
    LogFn: FnOnce(&str),
    CleanupFn: FnOnce(),
    ExitFn: FnOnce(i32),
{
    let line = format_panic_log_line(report);
    log_and_flush(&line);
    if let Some(cleanup) = tray_cleanup {
        cleanup();
    }
    exit(PANIC_EXIT_CODE);
}

/// Redacts Windows user-profile paths (`<drive>:\Users\<name>\` -> `%USERPROFILE%\`),
/// GUIDs (`[REDACTED-GUID]`), and MAC addresses (`[REDACTED-MAC]`) before logging.
pub fn redact_sensitive_text(input: &str) -> String {
    let pass1 = redact_fixed_width(input, 36, REDACTED_GUID, is_guid_at);
    let pass2 = redact_fixed_width(&pass1, 17, REDACTED_MAC, is_mac_at);
    redact_user_profile_paths(&pass2)
}

fn redact_fixed_width(
    input: &str,
    width: usize,
    replacement: &str,
    matches_at: fn(&[u8], usize) -> bool,
) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i + width <= bytes.len() {
        if matches_at(bytes, i) {
            out.push_str(&input[last..i]);
            out.push_str(replacement);
            i += width;
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&input[last..]);
    out
}

fn is_guid_at(bytes: &[u8], i: usize) -> bool {
    const GUID_LEN: usize = 36;
    if i + GUID_LEN > bytes.len() {
        return false;
    }
    if i > 0 && bytes[i - 1].is_ascii_hexdigit() {
        return false;
    }
    if i + GUID_LEN < bytes.len() && bytes[i + GUID_LEN].is_ascii_hexdigit() {
        return false;
    }
    let slice = &bytes[i..i + GUID_LEN];
    for (idx, &b) in slice.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_mac_at(bytes: &[u8], i: usize) -> bool {
    const MAC_LEN: usize = 17;
    if i + MAC_LEN > bytes.len() {
        return false;
    }
    let delim = bytes[i + 2];
    if delim != b':' && delim != b'-' {
        return false;
    }
    if i > 0 && bytes[i - 1].is_ascii_hexdigit() {
        return false;
    }
    if i >= 2 && bytes[i - 1] == delim && bytes[i - 2].is_ascii_hexdigit() {
        return false;
    }
    if i + MAC_LEN < bytes.len() {
        let next = bytes[i + MAC_LEN];
        if next.is_ascii_hexdigit() {
            return false;
        }
        if next == delim
            && i + MAC_LEN + 1 < bytes.len()
            && bytes[i + MAC_LEN + 1].is_ascii_hexdigit()
        {
            return false;
        }
    }
    let slice = &bytes[i..i + MAC_LEN];
    for (idx, &b) in slice.iter().enumerate() {
        if idx % 3 == 2 {
            if b != delim {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn match_path_sep(bytes: &[u8], pos: usize) -> Option<&'static [u8]> {
    if bytes.get(pos..pos + 2) == Some(br"\\") {
        Some(br"\\")
    } else if bytes.get(pos) == Some(&b'\\') {
        Some(br"\")
    } else if bytes.get(pos) == Some(&b'/') {
        Some(b"/")
    } else {
        None
    }
}

fn is_invalid_ntfs_name_byte(b: u8) -> bool {
    b < 0x20 || matches!(b, b'"' | b'<' | b'>' | b'|' | b'?' | b'*' | b':')
}

fn is_fallback_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || is_invalid_ntfs_name_byte(b)
        || matches!(
            b,
            b'\'' | b';' | b',' | b'(' | b')' | b'[' | b']' | b'{' | b'}'
        )
}

fn match_user_profile_at(input: &str, start: usize) -> Option<(usize, &'static str)> {
    let bytes = input.as_bytes();
    let mut pos = start;

    // Optionally consume extended-length prefix `\\?\` when followed by `<drive>:\Users\...`.
    if bytes.get(pos..pos + 4) == Some(br"\\?\") {
        pos += 4;
    } else if pos > 0 && bytes[pos - 1].is_ascii_alphanumeric() {
        return None;
    }

    // Match `<drive>:`
    if pos + 2 > bytes.len() || !bytes[pos].is_ascii_alphabetic() || bytes[pos + 1] != b':' {
        return None;
    }
    pos += 2;

    let sep1 = match_path_sep(bytes, pos)?;
    pos += sep1.len();

    let users_slice = bytes.get(pos..pos + 5)?;
    if !users_slice.eq_ignore_ascii_case(b"users") {
        return None;
    }
    pos += 5;

    let sep2 = match_path_sep(bytes, pos)?;
    pos += sep2.len();

    let name_start = pos;
    let mut scan = name_start;
    let mut closing_sep: Option<(usize, &'static [u8])> = None;
    while scan < bytes.len() {
        if let Some(sep3) = match_path_sep(bytes, scan) {
            closing_sep = Some((scan, sep3));
            break;
        }
        if is_invalid_ntfs_name_byte(bytes[scan]) {
            break;
        }
        scan += 1;
    }

    if let Some((end_of_name, sep3)) = closing_sep {
        let candidate = &input[name_start..end_of_name];
        let valid_name = !candidate.is_empty()
            && candidate.chars().count() <= 64
            && !candidate.starts_with(' ')
            && !candidate.ends_with(' ')
            && candidate.split_whitespace().count() <= 3;
        if valid_name {
            let replacement = if sep3 == br"\\" {
                r"%USERPROFILE%\\"
            } else if sep3 == b"/" {
                "%USERPROFILE%/"
            } else {
                r"%USERPROFILE%\"
            };
            return Some((end_of_name + sep3.len(), replacement));
        }
    }

    // Fallback when path terminates at `<drive>:\Users\<name>` without a trailing separator.
    let mut tok_end = name_start;
    while tok_end < bytes.len() {
        let b = bytes[tok_end];
        if b == b'\\' || b == b'/' || is_fallback_delimiter(b) {
            break;
        }
        tok_end += 1;
    }
    if tok_end > name_start {
        return Some((tok_end, "%USERPROFILE%"));
    }

    None
}

fn redact_user_profile_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if (bytes[i] == b'\\' || bytes[i].is_ascii_alphabetic())
            && let Some((end, replacement)) = match_user_profile_at(input, i)
        {
            out.push_str(&input[last..i]);
            out.push_str(replacement);
            i = end;
            last = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&input[last..]);
    out
}
