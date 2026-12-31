use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use contracts::{AppConfig, ConfigWarning, LogLevel, SCHEMA_VERSION, StorageMode};
use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::ConfigError;
use crate::storage::{StorageLocation, retry_on_sharing_violation};

const LOG_FILE_NAME: &str = "desktop-widgets.log";
const ARCHIVE_1_NAME: &str = "desktop-widgets.log.1";
const ARCHIVE_2_NAME: &str = "desktop-widgets.log.2";
const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const ROTATION_RETRY_COOLDOWN: Duration = Duration::from_secs(5);
const LOG_TARGET: &str = "config";

/// Guard handle that flushes rolling file logs on drop (`C-03@v1`).
pub struct LogHandle {
    sink: Option<Arc<LogSink>>,
}

impl Drop for LogHandle {
    fn drop(&mut self) {
        if let Some(sink) = self.sink.take() {
            sink.close_permanently();
            let _state = INIT_STATE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if DISPATCHER.detach_sink(&sink) {
                log::set_max_level(LevelFilter::Off);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum LevelSource {
    Cli,
    Config,
    Default,
}

impl LevelSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Config => "config",
            Self::Default => "default",
        }
    }
}

fn resolve_level(cli_override: Option<LogLevel>, config: &AppConfig) -> (LogLevel, LevelSource) {
    if let Some(level) = cli_override {
        (level, LevelSource::Cli)
    } else if let Some(level) = config.log_level {
        (level, LevelSource::Config)
    } else {
        (LogLevel::Warn, LevelSource::Default)
    }
}

const fn to_level_filter(level: LogLevel) -> LevelFilter {
    match level {
        LogLevel::Error => LevelFilter::Error,
        LogLevel::Warn => LevelFilter::Warn,
        LogLevel::Info => LevelFilter::Info,
        LogLevel::Debug => LevelFilter::Debug,
        LogLevel::Trace => LevelFilter::Trace,
    }
}

const fn level_name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "ERROR",
        LogLevel::Warn => "WARN",
        LogLevel::Info => "INFO",
        LogLevel::Debug => "DEBUG",
        LogLevel::Trace => "TRACE",
    }
}

struct FileWriterState {
    logs_dir: PathBuf,
    file: Option<File>,
    current_size: u64,
    closed: bool,
    rotation_backoff_until: Option<Instant>,
}

impl FileWriterState {
    fn open_new(logs_dir: PathBuf) -> Result<Self, ConfigError> {
        fs::create_dir_all(&logs_dir).map_err(|err| {
            ConfigError::Io(format!(
                "failed to create logs directory {}: {err}",
                logs_dir.display()
            ))
        })?;
        let active_path = logs_dir.join(LOG_FILE_NAME);
        let file = retry_on_sharing_violation(false, || {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&active_path)
        })
        .map_err(|err| {
            ConfigError::Io(format!(
                "failed to open log file {}: {err}",
                active_path.display()
            ))
        })?;
        let current_size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        Ok(Self {
            logs_dir,
            file: Some(file),
            current_size,
            closed: false,
            rotation_backoff_until: None,
        })
    }

    fn ensure_open(&mut self) -> Option<&mut File> {
        if self.closed {
            return None;
        }
        if self.file.is_none() && self.logs_dir.is_dir() {
            let active_path = self.logs_dir.join(LOG_FILE_NAME);
            if let Ok(file) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(active_path)
            {
                self.current_size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                self.file = Some(file);
            }
        }
        self.file.as_mut()
    }

    fn open_truncated_active(&mut self, active: &PathBuf) {
        match retry_on_sharing_violation(true, || {
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(active)
        }) {
            Ok(file) => {
                self.file = Some(file);
                self.current_size = 0;
                self.rotation_backoff_until = None;
            }
            Err(_) => {
                self.file = None;
                self.current_size = 0;
                self.rotation_backoff_until = Some(Instant::now() + ROTATION_RETRY_COOLDOWN);
            }
        }
    }

    fn rotate(&mut self) {
        // Close active handle before renaming on Windows.
        self.flush_and_close();

        let active = self.logs_dir.join(LOG_FILE_NAME);
        let arch1 = self.logs_dir.join(ARCHIVE_1_NAME);
        let arch2 = self.logs_dir.join(ARCHIVE_2_NAME);

        if !active.exists() {
            self.open_truncated_active(&active);
            return;
        }

        if arch1.exists() {
            let _ = retry_on_sharing_violation(true, || fs::rename(&arch1, &arch2));
        }

        match retry_on_sharing_violation(true, || fs::rename(&active, &arch1)) {
            Ok(()) => {
                self.open_truncated_active(&active);
                return;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                self.open_truncated_active(&active);
                return;
            }
            Err(_) => {}
        }

        // Fallback when active cannot be renamed (e.g., held open without FILE_SHARE_DELETE):
        // preserve active contents in `.1` via copy before truncating active.
        if retry_on_sharing_violation(true, || fs::copy(&active, &arch1)).is_ok() {
            self.open_truncated_active(&active);
            return;
        }

        // Archiving failed completely: do NOT truncate active (would lose unarchived logs),
        // and back off rotation retries so subsequent writes do not spin-rotate.
        self.rotation_backoff_until = Some(Instant::now() + ROTATION_RETRY_COOLDOWN);
        match OpenOptions::new().create(true).append(true).open(&active) {
            Ok(file) => {
                self.current_size = file
                    .metadata()
                    .map(|meta| meta.len())
                    .unwrap_or(self.current_size);
                self.file = Some(file);
            }
            Err(_) => {
                self.file = None;
                self.current_size = 0;
            }
        }
    }

    fn write_line(&mut self, line: &str) {
        if self.closed {
            return;
        }
        let mut redacted = redact_line(line);
        cap_line_to_max_bytes(&mut redacted, MAX_LOG_FILE_BYTES as usize);
        let line_len = redacted.len() as u64;

        if self.file.is_none() {
            let _ = self.ensure_open();
        }
        let can_rotate = self
            .rotation_backoff_until
            .is_none_or(|until| Instant::now() >= until);
        if can_rotate
            && self.current_size > 0
            && self.current_size.saturating_add(line_len) > MAX_LOG_FILE_BYTES
        {
            self.rotate();
        }

        let wrote = if let Some(file) = self.ensure_open() {
            let ok = file.write_all(redacted.as_bytes()).is_ok();
            if ok {
                let _ = file.flush();
            }
            ok
        } else {
            false
        };
        if wrote {
            self.current_size = self.current_size.saturating_add(line_len);
        }
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
    }

    fn flush_and_close(&mut self) {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
    }

    fn close_permanently(&mut self) {
        self.closed = true;
        self.flush_and_close();
    }
}

fn cap_line_to_max_bytes(line: &mut String, max_bytes: usize) {
    if line.len() <= max_bytes {
        return;
    }
    let keep = max_bytes.saturating_sub(1);
    let mut cut = keep.min(line.len());
    while cut > 0 && !line.is_char_boundary(cut) {
        cut -= 1;
    }
    line.truncate(cut);
    if max_bytes > 0 {
        line.push('\n');
    }
}

struct LogSink {
    max_level: LevelFilter,
    writer: Option<Mutex<FileWriterState>>,
}

impl LogSink {
    fn noop() -> Self {
        Self {
            max_level: LevelFilter::Off,
            writer: None,
        }
    }

    fn file(max_level: LevelFilter, writer: FileWriterState) -> Self {
        Self {
            max_level,
            writer: Some(Mutex::new(writer)),
        }
    }

    fn write_unconditional(&self, level: Level, target: &str, message: &str) {
        let Some(writer_mutex) = &self.writer else {
            return;
        };
        let line = format_log_line(level, target, message);
        let mut writer = writer_mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        writer.write_line(&line);
    }

    fn flush(&self) {
        if let Some(writer_mutex) = &self.writer {
            let mut writer = writer_mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            writer.flush();
        }
    }

    fn close_permanently(&self) {
        if let Some(writer_mutex) = &self.writer {
            let mut writer = writer_mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            writer.close_permanently();
        }
    }
}

struct LogDispatcher {
    active_sink: RwLock<Option<Arc<LogSink>>>,
}

impl LogDispatcher {
    const fn new() -> Self {
        Self {
            active_sink: RwLock::new(None),
        }
    }

    fn swap_sink(&self, sink: Arc<LogSink>) {
        let mut guard = self
            .active_sink
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(sink);
    }

    fn detach_sink(&self, sink: &Arc<LogSink>) -> bool {
        let mut guard = self
            .active_sink
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, sink))
        {
            *guard = None;
            true
        } else {
            false
        }
    }
}

impl Log for LogDispatcher {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let guard = self
            .active_sink
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .is_some_and(|sink| metadata.level() <= sink.max_level)
    }

    fn log(&self, record: &Record<'_>) {
        let sink = {
            let guard = self
                .active_sink
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.as_ref().map(Arc::clone)
        };
        let Some(sink) = sink else {
            return;
        };
        if record.level() > sink.max_level {
            return;
        }
        let message = format!("{}", record.args());
        sink.write_unconditional(record.level(), record.target(), &message);
    }

    fn flush(&self) {
        let sink = {
            let guard = self
                .active_sink
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.as_ref().map(Arc::clone)
        };
        if let Some(sink) = sink {
            sink.flush();
        }
    }
}

struct DispatcherInitState {
    dispatcher_installed: bool,
    public_initialized: bool,
}

static DISPATCHER: LogDispatcher = LogDispatcher::new();
static INIT_STATE: Mutex<DispatcherInitState> = Mutex::new(DispatcherInitState {
    dispatcher_installed: false,
    public_initialized: false,
});

pub(crate) fn init_logging<F>(
    location: &StorageLocation,
    cli_override: Option<LogLevel>,
    config: &AppConfig,
    allow_reinit: bool,
    take_suppressed_warnings: F,
) -> Result<LogHandle, ConfigError>
where
    F: FnOnce() -> Vec<ConfigWarning>,
{
    let mut state = INIT_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if !allow_reinit && state.public_initialized {
        return Err(ConfigError::Io(
            "logging has already been initialized".into(),
        ));
    }

    let (effective_level, source) = resolve_level(cli_override, config);
    let level_filter = to_level_filter(effective_level);

    let sink = if location.is_read_only_portable() {
        Arc::new(LogSink::noop())
    } else {
        let writer = FileWriterState::open_new(location.logs_dir())?;
        Arc::new(LogSink::file(level_filter, writer))
    };

    if !state.dispatcher_installed {
        log::set_logger(&DISPATCHER).map_err(|err| {
            ConfigError::Io(format!("failed to install global log dispatcher: {err}"))
        })?;
        state.dispatcher_installed = true;
    }

    // Write startup header and replay suppressed warnings BEFORE publishing the sink
    // to the global dispatcher so concurrent `log::*!` calls can never precede them.
    let suppressed_warnings = take_suppressed_warnings();
    if !location.is_read_only_portable() {
        let header = format_startup_header(location.mode, effective_level, source);
        sink.write_unconditional(Level::Info, LOG_TARGET, &header);
        for warning in suppressed_warnings {
            let msg = format_suppressed_warning(&warning);
            sink.write_unconditional(Level::Warn, LOG_TARGET, &msg);
        }
    }

    DISPATCHER.swap_sink(Arc::clone(&sink));
    if location.is_read_only_portable() {
        log::set_max_level(LevelFilter::Off);
    } else {
        log::set_max_level(level_filter);
    }

    if !allow_reinit {
        state.public_initialized = true;
    }

    Ok(LogHandle { sink: Some(sink) })
}

fn format_startup_header(
    mode: StorageMode,
    effective_level: LogLevel,
    source: LevelSource,
) -> String {
    format!(
        "desktop-widgets v{} started (storage_mode={mode:?}, log_level={}, source={})",
        env!("CARGO_PKG_VERSION"),
        level_name(effective_level),
        source.as_str()
    )
}

fn format_suppressed_warning(warning: &ConfigWarning) -> String {
    match warning {
        ConfigWarning::PortableReadOnly => {
            "suppressed config warning: portable storage directory is read-only".to_string()
        }
        ConfigWarning::SchemaTooNew { found_version } => format!(
            "suppressed config warning: config schema version {found_version} is newer than supported (v{SCHEMA_VERSION}); using defaults"
        ),
        ConfigWarning::CorruptBackedUp { backup_path } if backup_path.is_empty() => {
            "suppressed config warning: config.toml was corrupt (no backup created in read-only mode); using defaults".to_string()
        }
        ConfigWarning::CorruptBackedUp { backup_path } => format!(
            "suppressed config warning: config.toml was corrupt and backed up to {backup_path}; using defaults"
        ),
    }
}

fn format_log_line(level: Level, target: &str, message: &str) -> String {
    let mut out = String::with_capacity(64 + target.len() + message.len());
    write_local_timestamp(&mut out);
    let _ = writeln!(out, " {} {}: {}", level.as_str(), target, message);
    out
}

fn redact_line(input: &str) -> String {
    let pass1 = redact_fixed_width(input, 36, "[REDACTED-GUID]", is_guid_at);
    let pass2 = redact_fixed_width(&pass1, 17, "[REDACTED-MAC]", is_mac_at);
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

    // Match independent separators after `<drive>:` and after `Users` (`\\`, `\`, or `/`).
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
            && candidate.len() <= 64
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

#[cfg(windows)]
fn write_local_timestamp(out: &mut String) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: `st` is a valid mutable pointer to a `SYSTEMTIME` struct.
    unsafe {
        GetLocalTime(&mut st);
    }
    let _ = write!(
        out,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    );
}

#[cfg(not(windows))]
fn write_local_timestamp(out: &mut String) {
    use std::time::{SystemTime, UNIX_EPOCH};

    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let secs_of_day = total_secs % 86_400;
    let days = (total_secs / 86_400) as i64;

    // Howard Hinnant's civil-from-days algorithm (UTC fallback for non-Windows builds).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let _ = write!(
        out,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        year, month, day, hour, minute, second, millis
    );
}
