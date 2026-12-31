use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use config::{ConfigError, LogHandle};
use contracts::{
    AppConfig, AutostartStatus, ConfigLoadOutcome, HardwareInventory, InventoryState, LogLevel,
    MetricSnapshot, MetricsSelection, UiEvent,
};
use desktop_ui::{DesktopUiHost, StateReadSlot, UiError, UiWakeupHandle};
use inventory::{InventoryError, InventoryScanner};
use metrics::{MetricsInitError, MetricsSampler};

/// Monotonic clock seam for deterministic timing tests.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;

    /// Waits on `cvar` until notified or `deadline` is reached according to
    /// this clock. Production [`SystemClock`] delegates directly to
    /// [`Condvar::wait_timeout`]; manual-clock tests override this so timed
    /// worker waits advance only when the test clock advances.
    fn wait_until<'a, T>(
        &self,
        cvar: &Arc<Condvar>,
        guard: MutexGuard<'a, T>,
        deadline: Instant,
    ) -> MutexGuard<'a, T> {
        let remaining = deadline.saturating_duration_since(self.now());
        if remaining.is_zero() {
            return guard;
        }
        let (next_guard, _) = cvar
            .wait_timeout(guard, remaining)
            .unwrap_or_else(|err| err.into_inner());
        next_guard
    }
}

/// Real monotonic clock backed by [`Instant::now`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Result of a non-blocking control-channel poll.
#[derive(Debug, PartialEq, Eq)]
pub enum TryRecvOutcome<T> {
    Message(T),
    Empty,
    Disconnected,
}

/// Result of a timed control-channel wait.
#[derive(Debug, PartialEq, Eq)]
pub enum RecvOutcome<T> {
    Message(T),
    Timeout,
    Disconnected,
}

/// Receiving side of a worker control channel (`mpsc::Receiver` in production,
/// manual-clock scripted receiver in deterministic tests).
pub trait CommandReceiver<T>: Send {
    fn try_recv(&self) -> TryRecvOutcome<T>;
    fn recv(&self) -> Option<T>;
    fn recv_timeout(&self, timeout: Duration) -> RecvOutcome<T>;

    /// Waits until a message arrives, the channel disconnects, or `deadline`
    /// is reached.
    ///
    /// Clock-backed receivers override this to wait directly on the absolute
    /// `deadline` instead of re-reading the clock and adding a relative
    /// duration (which can overshoot if the clock advances in between).
    fn recv_deadline(&self, deadline: Instant, now: Instant) -> RecvOutcome<T> {
        self.recv_timeout(deadline.saturating_duration_since(now))
    }
}

/// Error returned by [`BoundedCommandSender::try_send`].
#[derive(Debug, PartialEq, Eq)]
pub enum BoundedSendError<T> {
    Full(T),
    Disconnected(T),
}

struct CommandQueue<T> {
    items: VecDeque<T>,
    capacity: usize,
    sender_disconnected: bool,
    receiver_disconnected: bool,
}

struct SharedCommandChannel<T> {
    queue: Mutex<CommandQueue<T>>,
    cvar: Arc<Condvar>,
}

/// Bounded non-blocking sender half of a clock-aware worker command channel.
pub struct BoundedCommandSender<T> {
    shared: Arc<SharedCommandChannel<T>>,
}

impl<T> BoundedCommandSender<T> {
    pub fn try_send(&self, item: T) -> Result<(), BoundedSendError<T>> {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.receiver_disconnected {
            return Err(BoundedSendError::Disconnected(item));
        }
        if guard.items.len() >= guard.capacity {
            return Err(BoundedSendError::Full(item));
        }
        guard.items.push_back(item);
        self.shared.cvar.notify_one();
        Ok(())
    }

    /// Enqueues `item` unless the back of the queue already holds an equal
    /// command, preventing bursts of idempotent notifications (such as
    /// `WM_DEVICECHANGE`) from saturating the bounded channel while preserving
    /// FIFO ordering relative to all other commands.
    pub fn try_send_coalescing_tail(&self, item: T) -> Result<(), BoundedSendError<T>>
    where
        T: PartialEq,
    {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.receiver_disconnected {
            return Err(BoundedSendError::Disconnected(item));
        }
        if guard.items.back() == Some(&item) {
            return Ok(());
        }
        if guard.items.len() >= guard.capacity {
            return Err(BoundedSendError::Full(item));
        }
        guard.items.push_back(item);
        self.shared.cvar.notify_one();
        Ok(())
    }
}

impl<T> Drop for BoundedCommandSender<T> {
    fn drop(&mut self) {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        guard.sender_disconnected = true;
        self.shared.cvar.notify_all();
    }
}

/// Receiving half of a bounded worker command channel, paired with a [`Clock`]
/// via [`BoundedCommandReceiver::with_clock`].
pub struct BoundedCommandReceiver<T> {
    shared: Option<Arc<SharedCommandChannel<T>>>,
}

impl<T> BoundedCommandReceiver<T> {
    pub fn with_clock<'a, C: Clock>(mut self, clock: &'a C) -> ClockCommandReceiver<'a, T, C> {
        let shared = self
            .shared
            .take()
            .expect("BoundedCommandReceiver shared channel already moved");
        ClockCommandReceiver { shared, clock }
    }
}

impl<T> Drop for BoundedCommandReceiver<T> {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            let mut guard = shared.queue.lock().unwrap_or_else(|err| err.into_inner());
            guard.receiver_disconnected = true;
            shared.cvar.notify_all();
        }
    }
}

/// Creates a bounded FIFO command channel whose timed waits delegate to a
/// [`Clock`].
pub fn bounded_command_channel<T>(
    capacity: usize,
) -> (BoundedCommandSender<T>, BoundedCommandReceiver<T>) {
    let shared = Arc::new(SharedCommandChannel {
        queue: Mutex::new(CommandQueue {
            items: VecDeque::with_capacity(capacity),
            capacity,
            sender_disconnected: false,
            receiver_disconnected: false,
        }),
        cvar: Arc::new(Condvar::new()),
    });
    (
        BoundedCommandSender {
            shared: Arc::clone(&shared),
        },
        BoundedCommandReceiver {
            shared: Some(shared),
        },
    )
}

/// Production [`CommandReceiver`] whose timed waits use an injected [`Clock`].
pub struct ClockCommandReceiver<'a, T, C: Clock> {
    shared: Arc<SharedCommandChannel<T>>,
    clock: &'a C,
}

impl<T, C: Clock> Drop for ClockCommandReceiver<'_, T, C> {
    fn drop(&mut self) {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        guard.receiver_disconnected = true;
        self.shared.cvar.notify_all();
    }
}

impl<T: Send, C: Clock> CommandReceiver<T> for ClockCommandReceiver<'_, T, C> {
    fn try_recv(&self) -> TryRecvOutcome<T> {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(msg) = guard.items.pop_front() {
            TryRecvOutcome::Message(msg)
        } else if guard.sender_disconnected {
            TryRecvOutcome::Disconnected
        } else {
            TryRecvOutcome::Empty
        }
    }

    fn recv(&self) -> Option<T> {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        loop {
            if let Some(msg) = guard.items.pop_front() {
                return Some(msg);
            }
            if guard.sender_disconnected {
                return None;
            }
            guard = self
                .shared
                .cvar
                .wait(guard)
                .unwrap_or_else(|err| err.into_inner());
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> RecvOutcome<T> {
        let now = self.clock.now();
        self.recv_deadline(now + timeout, now)
    }

    fn recv_deadline(&self, deadline: Instant, _now: Instant) -> RecvOutcome<T> {
        let mut guard = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        loop {
            if let Some(msg) = guard.items.pop_front() {
                return RecvOutcome::Message(msg);
            }
            if guard.sender_disconnected {
                return RecvOutcome::Disconnected;
            }
            if deadline
                .saturating_duration_since(self.clock.now())
                .is_zero()
            {
                return RecvOutcome::Timeout;
            }
            guard = self.clock.wait_until(&self.shared.cvar, guard, deadline);
        }
    }
}

/// Live **Metric Snapshot** sampling seam (`C-01@v1`).
pub trait MetricsSampling: Send + 'static {
    fn sample(&mut self, now: Instant) -> MetricSnapshot;
    fn reset_baseline(&mut self);
    fn update_selection(&mut self, selection: MetricsSelection);
    fn refresh_devices(&mut self);
}

impl MetricsSampling for MetricsSampler {
    fn sample(&mut self, now: Instant) -> MetricSnapshot {
        MetricsSampler::sample(self, now)
    }

    fn reset_baseline(&mut self) {
        MetricsSampler::reset_baseline(self);
    }

    fn update_selection(&mut self, selection: MetricsSelection) {
        MetricsSampler::update_selection(self, selection);
    }

    fn refresh_devices(&mut self) {
        MetricsSampler::refresh_devices(self);
    }
}

/// Factory seam creating a [`MetricsSampling`] provider on the metrics worker thread.
pub trait MetricsSamplerFactory: Send + 'static {
    type Sampler: MetricsSampling;

    fn create(&self, selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError>;
}

/// Production factory wired to [`MetricsSampler::new`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RealMetricsSamplerFactory;

impl MetricsSamplerFactory for RealMetricsSamplerFactory {
    type Sampler = MetricsSampler;

    fn create(&self, selection: MetricsSelection) -> Result<Self::Sampler, MetricsInitError> {
        MetricsSampler::new(selection)
    }
}

/// Thread-safe UI wakeup notification seam (`C-04@v1`).
pub trait UiNotifier: Clone + Send + Sync + 'static {
    fn notify_snapshot(&self);
    fn notify_inventory(&self);
    fn notify_autostart(&self, status: AutostartStatus);
    fn show_tray_notice(&self, title: &str, body: &str);
    fn reveal_compact_view(&self);
    fn request_exit(&self);
    fn cleanup_tray_best_effort(&self);

    /// Registers this handle with the global panic hook once `on_ready` runs
    /// so fatal panics can remove the tray icon on a best-effort basis.
    ///
    /// Test doubles inherit this no-op default so parallel unit tests never
    /// mutate process-wide panic-hook state.
    fn register_for_panic_tray_cleanup(&self) {}
}

impl UiNotifier for UiWakeupHandle {
    fn notify_snapshot(&self) {
        UiWakeupHandle::notify_snapshot(self);
    }

    fn notify_inventory(&self) {
        UiWakeupHandle::notify_inventory(self);
    }

    fn notify_autostart(&self, status: AutostartStatus) {
        UiWakeupHandle::notify_autostart(self, status);
    }

    fn show_tray_notice(&self, title: &str, body: &str) {
        UiWakeupHandle::show_tray_notice(self, title, body);
    }

    fn reveal_compact_view(&self) {
        UiWakeupHandle::reveal_compact_view(self);
    }

    fn request_exit(&self) {
        UiWakeupHandle::request_exit(self);
    }

    fn cleanup_tray_best_effort(&self) {
        UiWakeupHandle::cleanup_tray_best_effort(self);
    }

    fn register_for_panic_tray_cleanup(&self) {
        crate::panic_hook::register_tray_cleanup_handle(self.clone());
    }
}

/// UI message-loop host seam (`C-04@v1`).
pub trait UiHost {
    type Notifier: UiNotifier;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError>;
}

/// Production UI host backed by [`DesktopUiHost::run_message_loop`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RealDesktopUiHost;

impl UiHost for RealDesktopUiHost {
    type Notifier = UiWakeupHandle;

    fn run_message_loop(
        self,
        initial_config: AppConfig,
        initial_autostart: AutostartStatus,
        snapshot_slot: Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inventory_slot: Arc<dyn StateReadSlot<InventoryState>>,
        on_ready: impl FnOnce(Self::Notifier),
        on_event: impl FnMut(UiEvent) + 'static,
    ) -> Result<(), UiError> {
        DesktopUiHost::run_message_loop(
            initial_config,
            initial_autostart,
            snapshot_slot,
            inventory_slot,
            on_ready,
            on_event,
        )
    }
}

/// Persistent settings and autostart synchronization seam executed on the
/// dedicated settings worker thread (`C-03@v1`).
pub trait SettingsPort: Send + 'static {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError>;
    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError>;
    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError>;
}

/// Configuration, autostart, and logging bootstrap seam (`C-03@v1`).
pub trait ConfigPort: SettingsPort {
    type LogGuard: Send + 'static;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError>;
    fn init_logging(
        &self,
        cli_override: Option<LogLevel>,
        config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError>;
    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError>;
    fn logs_dir(&self) -> PathBuf;
}

/// Production config port backed by the `config` crate's public functions.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealConfigPort;

impl SettingsPort for RealConfigPort {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        config::save(config)
    }

    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError> {
        config::sync_autostart(enabled)
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        config::query_autostart()
    }
}

impl ConfigPort for RealConfigPort {
    type LogGuard = LogHandle;

    fn load_or_init(&self) -> Result<ConfigLoadOutcome, ConfigError> {
        config::load_or_init()
    }

    fn init_logging(
        &self,
        cli_override: Option<LogLevel>,
        config: &AppConfig,
    ) -> Result<Self::LogGuard, ConfigError> {
        config::init_logging(cli_override, config)
    }

    fn reconcile_autostart_on_startup(&self) -> Result<AutostartStatus, ConfigError> {
        config::reconcile_autostart_on_startup()
    }

    fn logs_dir(&self) -> PathBuf {
        config::logs_dir()
    }
}

/// Static **Hardware Inventory** scanning and volume-refresh seam (`C-02@v1`).
pub trait InventoryScanning: Send + 'static {
    fn scan(&self) -> Result<HardwareInventory, InventoryError>;
    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory;
}

/// Seam used by **Device Change Debounce** to request one full
/// **Hardware Inventory** rescan when the quiet window expires.
pub trait InventoryRescanTrigger: Send + 'static {
    fn request_full_scan(&self);
}

/// No-op [`InventoryRescanTrigger`] for contexts without an inventory worker.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopInventoryRescanTrigger;

impl InventoryRescanTrigger for NoopInventoryRescanTrigger {
    fn request_full_scan(&self) {}
}

impl InventoryScanning for InventoryScanner {
    fn scan(&self) -> Result<HardwareInventory, InventoryError> {
        InventoryScanner::scan(self)
    }

    fn refresh_volumes(&self, current: &HardwareInventory) -> HardwareInventory {
        InventoryScanner::refresh_volumes(self, current)
    }
}

/// Failure modes for a single Unicode clipboard write attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardError {
    /// Clipboard is currently opened by another window (`OpenClipboard` failed); caller may retry.
    Busy(String),
    /// Non-retryable OS clipboard failure (`EmptyClipboard`, `GlobalAlloc`, `SetClipboardData`, etc.).
    System(String),
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(msg) => write!(f, "clipboard is busy: {msg}"),
            Self::System(msg) => write!(f, "clipboard operation failed: {msg}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

/// UI-thread Unicode (`CF_UNICODETEXT`) clipboard writer seam.
pub trait ClipboardPort: 'static {
    fn try_write_unicode_text(&self, text: &str) -> Result<(), ClipboardError>;
}

/// Production Win32 `CF_UNICODETEXT` clipboard writer.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealClipboardPort;

#[cfg(windows)]
impl ClipboardPort for RealClipboardPort {
    fn try_write_unicode_text(&self, text: &str) -> Result<(), ClipboardError> {
        use std::ptr;

        use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, HANDLE};
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows_sys::Win32::System::Memory::{
            GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
        };
        use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

        struct ClipboardGuard;

        impl Drop for ClipboardGuard {
            fn drop(&mut self) {
                // SAFETY: Constructed only immediately after `OpenClipboard` succeeded.
                unsafe {
                    CloseClipboard();
                }
            }
        }

        // SAFETY: Passing null associates the open clipboard with the current task.
        let opened = unsafe { OpenClipboard(ptr::null_mut()) };
        if opened == 0 {
            let err = unsafe { GetLastError() };
            return Err(ClipboardError::Busy(format!(
                "OpenClipboard failed (Win32 error {err})"
            )));
        }
        let _guard = ClipboardGuard;

        // SAFETY: Clipboard is currently open by this thread.
        if unsafe { EmptyClipboard() } == 0 {
            let err = unsafe { GetLastError() };
            return Err(ClipboardError::System(format!(
                "EmptyClipboard failed (Win32 error {err})"
            )));
        }

        let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = utf16
            .len()
            .checked_mul(std::mem::size_of::<u16>())
            .ok_or_else(|| {
                ClipboardError::System("UTF-16 clipboard payload overflow".to_owned())
            })?;

        // SAFETY: `GlobalAlloc(GMEM_MOVEABLE, byte_len)` returns a handle owned by us until
        // `SetClipboardData` succeeds (at which point the OS takes ownership).
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
        if hmem.is_null() {
            let err = unsafe { GetLastError() };
            return Err(ClipboardError::System(format!(
                "GlobalAlloc failed (Win32 error {err})"
            )));
        }

        // SAFETY: `hmem` is a valid non-null moveable global memory handle of `byte_len` bytes.
        let locked = unsafe { GlobalLock(hmem) } as *mut u16;
        if locked.is_null() {
            let err = unsafe { GetLastError() };
            // SAFETY: `SetClipboardData` has not been called; we still own `hmem`.
            unsafe {
                GlobalFree(hmem);
            }
            return Err(ClipboardError::System(format!(
                "GlobalLock failed (Win32 error {err})"
            )));
        }

        // SAFETY: `locked` points to `byte_len` writable bytes matching `utf16.len()` `u16` elements.
        unsafe {
            ptr::copy_nonoverlapping(utf16.as_ptr(), locked, utf16.len());
            GlobalUnlock(hmem);
        }

        // SAFETY: `hmem` is unlocked and contains a NUL-terminated UTF-16 string.
        let set_handle = unsafe { SetClipboardData(u32::from(CF_UNICODETEXT), hmem as HANDLE) };
        if set_handle.is_null() {
            let err = unsafe { GetLastError() };
            // SAFETY: `SetClipboardData` failed, so ownership of `hmem` remains with us.
            unsafe {
                GlobalFree(hmem);
            }
            return Err(ClipboardError::System(format!(
                "SetClipboardData failed (Win32 error {err})"
            )));
        }

        // `hmem` is now owned by the OS; `_guard` closes the clipboard on drop.
        Ok(())
    }
}

#[cfg(not(windows))]
impl ClipboardPort for RealClipboardPort {
    fn try_write_unicode_text(&self, _text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::System(
            "clipboard is only supported on Windows".to_owned(),
        ))
    }
}

/// UI-thread OS shell launcher seam (e.g. opening the logs directory in Explorer).
pub trait ShellPort: 'static {
    fn open_directory(&self, path: &Path) -> Result<(), String>;
}

/// Production Win32 `ShellExecuteW("open", ...)` directory launcher.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealShellPort;

#[cfg(windows)]
impl ShellPort for RealShellPort {
    fn open_directory(&self, path: &Path) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;

        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let operation: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: Both `operation` and `file` are valid NUL-terminated UTF-16 buffers
        // alive for the duration of the synchronous `ShellExecuteW` call.
        let result = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };

        let code = result as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecuteW failed with code {code}"))
        }
    }
}

#[cfg(not(windows))]
impl ShellPort for RealShellPort {
    fn open_directory(&self, _path: &Path) -> Result<(), String> {
        Err("opening directories is only supported on Windows".to_owned())
    }
}
