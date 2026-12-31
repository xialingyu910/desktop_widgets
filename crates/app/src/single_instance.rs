use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ports::UiNotifier;

/// Named session-local Win32 mutex guarding single-instance execution.
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = r"Local\DesktopWidgets_SingleInstance";

/// Window class name for the primary instance's `HWND_MESSAGE` **Instance Wakeup** listener.
pub const WAKEUP_WINDOW_CLASS_NAME: &str = "DesktopWidgets_InstanceWakeupListener_v1";

/// Registered Win32 window message name for **Instance Wakeup** notifications.
pub const WAKEUP_MESSAGE_NAME: &str = "DesktopWidgets_InstanceWakeup_v1";

/// OS thread name for the dedicated **Instance Wakeup** listener thread.
pub const WAKEUP_LISTENER_THREAD_NAME: &str = "instance-wakeup-listener";

/// Stack size (64 KB) for the dedicated **Instance Wakeup** listener thread.
pub const WAKEUP_LISTENER_STACK_SIZE: usize = 64 * 1024;

/// Maximum time a secondary instance polls for the primary's `HWND_MESSAGE`
/// listener before giving up and exiting silently with code `0`.
pub const SECONDARY_WAKEUP_RETRY_TIMEOUT: Duration = Duration::from_secs(1);

/// Polling interval between `FindWindowExW` probes during secondary startup.
pub const SECONDARY_WAKEUP_POLL_INTERVAL: Duration = Duration::from_millis(25);

const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
const WIN32_ERROR_ALREADY_EXISTS: u32 = 183;

/// Result of attempting to send an **Instance Wakeup** to an already-running
/// primary instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeupSendOutcome {
    /// Listener window was located and the wakeup message was posted.
    Sent,
    /// Listener window was not found (or posting failed) before the retry budget elapsed.
    TimedOut,
}

/// Classification of the raw Win32 `CreateMutexW` + `GetLastError()` result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutexClassification {
    /// Mutex was created fresh and is owned by this primary instance.
    PrimaryOwned,
    /// Mutex already existed (`ERROR_ALREADY_EXISTS`); caller must close the returned handle.
    AlreadyRunningCloseHandle,
    /// Mutex creation failed with `ERROR_ACCESS_DENIED` (e.g. elevated primary instance);
    /// no handle was returned.
    AlreadyRunningNoHandle,
    /// Unexpected OS failure (`CreateMutexW` returned null with another error code).
    UnexpectedError,
}

/// Classifies the `(handle_is_null, last_error)` outcome of `CreateMutexW`.
pub fn classify_mutex_result(handle_is_null: bool, last_error: u32) -> MutexClassification {
    if handle_is_null {
        if last_error == WIN32_ERROR_ACCESS_DENIED {
            MutexClassification::AlreadyRunningNoHandle
        } else {
            MutexClassification::UnexpectedError
        }
    } else if last_error == WIN32_ERROR_ALREADY_EXISTS {
        MutexClassification::AlreadyRunningCloseHandle
    } else {
        MutexClassification::PrimaryOwned
    }
}

/// Runs the bounded secondary-instance **Instance Wakeup** retry loop.
///
/// Calls `try_send` immediately, then polls every `poll_interval` until
/// `try_send` succeeds or `retry_timeout` elapses according to `now`. Each
/// sleep step is clamped to the remaining budget so the loop never oversleeps
/// past `retry_timeout`.
pub fn retry_send_wakeup<Now, Sleep, TrySend>(
    retry_timeout: Duration,
    poll_interval: Duration,
    mut now: Now,
    mut sleep: Sleep,
    mut try_send: TrySend,
) -> WakeupSendOutcome
where
    Now: FnMut() -> Instant,
    Sleep: FnMut(Duration),
    TrySend: FnMut() -> bool,
{
    let deadline = now() + retry_timeout;
    loop {
        if try_send() {
            return WakeupSendOutcome::Sent;
        }
        let current = now();
        let remaining = deadline.saturating_duration_since(current);
        if remaining.is_zero() {
            return WakeupSendOutcome::TimedOut;
        }
        let step = if poll_interval.is_zero() {
            remaining
        } else {
            poll_interval.min(remaining)
        };
        sleep(step);
    }
}

/// Outcome of checking the process-wide single-instance guard at startup.
pub enum SingleInstanceAcquisition<G> {
    /// This process is the primary instance and holds the guard until exit.
    Primary(G),
    /// Another instance is already running (including an elevated primary instance).
    AlreadyRunning,
}

/// Active primary-instance guard that keeps the single-instance lock alive and
/// starts the **Instance Wakeup** listener.
pub trait SingleInstancePrimary: Send + 'static {
    type ListenerGuard: Send + 'static;

    /// Starts the **Instance Wakeup** listener, invoking `on_wakeup` on each
    /// incoming request to reveal the **Compact View**.
    fn start_listener(
        &self,
        on_wakeup: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self::ListenerGuard, String>;
}

/// Single-instance guard and **Instance Wakeup** signaling seam.
pub trait SingleInstancePort {
    type Primary: SingleInstancePrimary;

    /// Checks whether this process is the primary instance before loading
    /// configuration or initializing logging.
    fn acquire(&self) -> SingleInstanceAcquisition<Self::Primary>;

    /// Notifies the already-running primary instance to reveal its **Compact View**,
    /// retrying up to the bounded startup timeout before giving up.
    fn notify_primary(&self) -> WakeupSendOutcome;
}

/// No-op primary guard used by deterministic orchestration tests that do not
/// contend on OS mutexes.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopSingleInstancePrimary;

impl SingleInstancePrimary for NoopSingleInstancePrimary {
    type ListenerGuard = ();

    fn start_listener(
        &self,
        _on_wakeup: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self::ListenerGuard, String> {
        Ok(())
    }
}

/// No-op [`SingleInstancePort`] that always treats the caller as primary.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopSingleInstancePort;

impl SingleInstancePort for NoopSingleInstancePort {
    type Primary = NoopSingleInstancePrimary;

    fn acquire(&self) -> SingleInstanceAcquisition<Self::Primary> {
        SingleInstanceAcquisition::Primary(NoopSingleInstancePrimary)
    }

    fn notify_primary(&self) -> WakeupSendOutcome {
        WakeupSendOutcome::Sent
    }
}

struct WakeupRelayState<U> {
    notifier: Option<U>,
    pending_wakeup: bool,
}

/// Thread-safe relay between the **Instance Wakeup** listener thread and the UI
/// host's `on_ready` callback.
///
/// Wakeups received before `on_ready` attaches a [`UiNotifier`] are buffered and
/// replayed once on [`WakeupRelay::attach`]; wakeups received afterward invoke
/// [`UiNotifier::reveal_compact_view`] immediately.
pub struct WakeupRelay<U> {
    state: Arc<Mutex<WakeupRelayState<U>>>,
}

impl<U> Clone for WakeupRelay<U> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<U> Default for WakeupRelay<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U> WakeupRelay<U> {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(WakeupRelayState {
                notifier: None,
                pending_wakeup: false,
            })),
        }
    }

    /// Detaches any attached [`UiNotifier`] during shutdown so late listener
    /// wakeups cannot touch a torn-down UI host.
    pub fn detach(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
        guard.notifier = None;
        guard.pending_wakeup = false;
    }
}

impl<U: UiNotifier> WakeupRelay<U> {
    /// Records or immediately forwards an incoming **Instance Wakeup**.
    pub fn trigger(&self) {
        let notifier = {
            let mut guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
            match guard.notifier.as_ref() {
                Some(notifier) => Some(notifier.clone()),
                None => {
                    guard.pending_wakeup = true;
                    None
                }
            }
        };
        if let Some(notifier) = notifier {
            notifier.reveal_compact_view();
        }
    }

    /// Attaches the UI wakeup handle once `on_ready` fires and immediately
    /// replays any **Instance Wakeup** received before readiness.
    pub fn attach(&self, notifier: U) {
        let should_replay = {
            let mut guard = self.state.lock().unwrap_or_else(|err| err.into_inner());
            guard.notifier = Some(notifier.clone());
            std::mem::take(&mut guard.pending_wakeup)
        };
        if should_replay {
            notifier.reveal_compact_view();
        }
    }
}

/// Configuration for [`Win32SingleInstancePort`]. Production uses [`Default`];
/// integration tests supply unique names so tests can run in parallel without
/// OS mutex or window-class collisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win32SingleInstanceConfig {
    pub mutex_name: String,
    pub window_class_name: String,
    pub wakeup_message_name: String,
    pub retry_timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for Win32SingleInstanceConfig {
    fn default() -> Self {
        Self {
            mutex_name: SINGLE_INSTANCE_MUTEX_NAME.to_owned(),
            window_class_name: WAKEUP_WINDOW_CLASS_NAME.to_owned(),
            wakeup_message_name: WAKEUP_MESSAGE_NAME.to_owned(),
            retry_timeout: SECONDARY_WAKEUP_RETRY_TIMEOUT,
            poll_interval: SECONDARY_WAKEUP_POLL_INTERVAL,
        }
    }
}

/// Production Win32 single-instance guard backed by `CreateMutexW` and an
/// `HWND_MESSAGE` **Instance Wakeup** listener thread.
#[derive(Clone, Debug, Default)]
pub struct Win32SingleInstancePort {
    config: Win32SingleInstanceConfig,
}

impl Win32SingleInstancePort {
    pub fn new(config: Win32SingleInstanceConfig) -> Self {
        Self { config }
    }
}

/// Active Win32 primary-instance mutex guard. Keeps the named mutex handle open
/// until dropped at process exit.
pub struct Win32SingleInstancePrimary {
    #[cfg(windows)]
    mutex_handle: Option<usize>,
    #[cfg_attr(not(windows), allow(dead_code))]
    config: Win32SingleInstanceConfig,
}

#[cfg(windows)]
impl Drop for Win32SingleInstancePrimary {
    fn drop(&mut self) {
        if let Some(handle) = self.mutex_handle.take() {
            // SAFETY: `handle` was returned by `CreateMutexW` and owned exclusively by `self`.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(
                    handle as windows_sys::Win32::Foundation::HANDLE,
                );
            }
        }
    }
}

/// RAII handle for the running `HWND_MESSAGE` **Instance Wakeup** listener
/// thread. Dropping it posts `WM_CLOSE` to the listener window and joins the
/// thread.
pub struct Win32ListenerGuard {
    #[cfg(windows)]
    hwnd: Option<usize>,
    #[cfg(windows)]
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl Drop for Win32ListenerGuard {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            // SAFETY: `hwnd` was created by the listener thread; `PostMessageW` is
            // thread-safe and instructs `wakeup_listener_wnd_proc` to destroy the
            // window and exit its message loop.
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                    hwnd as windows_sys::Win32::Foundation::HWND,
                    windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    0,
                    0,
                );
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
mod win32_impl {
    use std::ptr;
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, FindWindowExW, GWLP_USERDATA, GetMessageW, HWND_MESSAGE, IsWindow, MSG,
        MSGFLT_ALLOW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
        TranslateMessage, UnregisterClassW, WM_CLOSE, WM_DESTROY, WNDCLASSEXW,
    };

    use super::{
        MutexClassification, SingleInstanceAcquisition, SingleInstancePort, SingleInstancePrimary,
        WAKEUP_LISTENER_STACK_SIZE, WAKEUP_LISTENER_THREAD_NAME, WakeupSendOutcome,
        Win32ListenerGuard, Win32SingleInstancePort, Win32SingleInstancePrimary,
        classify_mutex_result, retry_send_wakeup,
    };

    struct ListenerWindowState {
        wakeup_msg: u32,
        on_wakeup: Arc<dyn Fn() + Send + Sync>,
    }

    fn encode_wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[cfg(target_pointer_width = "64")]
    unsafe fn set_window_user_data(hwnd: HWND, value: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
        // SAFETY: Caller ensures `hwnd` is a valid window created on the current thread.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, value);
        }
    }

    #[cfg(target_pointer_width = "32")]
    unsafe fn set_window_user_data(hwnd: HWND, value: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongW;
        // SAFETY: Caller ensures `hwnd` is a valid window created on the current thread.
        unsafe {
            SetWindowLongW(hwnd, GWLP_USERDATA, value as i32);
        }
    }

    #[cfg(target_pointer_width = "64")]
    unsafe fn get_window_user_data(hwnd: HWND) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW;
        // SAFETY: Caller ensures `hwnd` is a valid window.
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
    }

    #[cfg(target_pointer_width = "32")]
    unsafe fn get_window_user_data(hwnd: HWND) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongW;
        // SAFETY: Caller ensures `hwnd` is a valid window.
        unsafe { GetWindowLongW(hwnd, GWLP_USERDATA) as isize }
    }

    unsafe extern "system" fn wakeup_listener_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLOSE => {
                // SAFETY: `hwnd` is the listener window receiving `WM_CLOSE`.
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: Signals the listener thread's `GetMessageW` loop to exit cleanly.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                let state_ptr =
                    // SAFETY: `hwnd` is a valid listener window created on this thread.
                    unsafe { get_window_user_data(hwnd) } as *const ListenerWindowState;
                if !state_ptr.is_null() {
                    // SAFETY: `state_ptr` points to the `Box<ListenerWindowState>` kept alive
                    // on the listener thread until after `hwnd` is destroyed.
                    let state = unsafe { &*state_ptr };
                    if msg == state.wakeup_msg {
                        // Never unwind across an `extern "system"` boundary.
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            (state.on_wakeup)();
                        }));
                        return 0;
                    }
                }
                // SAFETY: Delegates unhandled messages to the default Win32 window procedure.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    impl SingleInstancePrimary for Win32SingleInstancePrimary {
        type ListenerGuard = Win32ListenerGuard;

        fn start_listener(
            &self,
            on_wakeup: Arc<dyn Fn() + Send + Sync>,
        ) -> Result<Self::ListenerGuard, String> {
            let class_name = self.config.window_class_name.clone();
            let wakeup_message_name = self.config.wakeup_message_name.clone();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<usize, String>>(1);

            let join_handle = thread::Builder::new()
                .name(WAKEUP_LISTENER_THREAD_NAME.to_owned())
                .stack_size(WAKEUP_LISTENER_STACK_SIZE)
                .spawn(move || {
                    let msg_wide = encode_wide_nul(&wakeup_message_name);
                    // SAFETY: `msg_wide` is a valid NUL-terminated UTF-16 string.
                    let wakeup_msg = unsafe { RegisterWindowMessageW(msg_wide.as_ptr()) };
                    if wakeup_msg == 0 {
                        let err = unsafe { GetLastError() };
                        let _ = ready_tx.send(Err(format!(
                            "RegisterWindowMessageW failed (Win32 error {err})"
                        )));
                        return;
                    }

                    // SAFETY: Passing null returns the current executable's module handle.
                    let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
                    let class_wide = encode_wide_nul(&class_name);

                    let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
                    wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
                    wc.lpfnWndProc = Some(wakeup_listener_wnd_proc);
                    wc.hInstance = hinstance;
                    wc.lpszClassName = class_wide.as_ptr();

                    // SAFETY: `wc` is properly initialized with `cbSize` and NUL-terminated class name.
                    let atom = unsafe { RegisterClassExW(&wc) };
                    let registered_class = if atom != 0 {
                        true
                    } else {
                        let err = unsafe { GetLastError() };
                        if err != ERROR_CLASS_ALREADY_EXISTS {
                            let _ = ready_tx
                                .send(Err(format!("RegisterClassExW failed (Win32 error {err})")));
                            return;
                        }
                        false
                    };

                    let state = Box::new(ListenerWindowState {
                        wakeup_msg,
                        on_wakeup,
                    });

                    // SAFETY: Creating a message-only (`HWND_MESSAGE`) window with our registered class.
                    let hwnd = unsafe {
                        CreateWindowExW(
                            0,
                            class_wide.as_ptr(),
                            ptr::null(),
                            0,
                            0,
                            0,
                            0,
                            0,
                            HWND_MESSAGE,
                            ptr::null_mut(),
                            hinstance,
                            ptr::null(),
                        )
                    };
                    if hwnd.is_null() {
                        let err = unsafe { GetLastError() };
                        if registered_class {
                            unsafe {
                                UnregisterClassW(class_wide.as_ptr(), hinstance);
                            }
                        }
                        let _ = ready_tx
                            .send(Err(format!("CreateWindowExW failed (Win32 error {err})")));
                        return;
                    }

                    // SAFETY: `state` is heap-allocated and remains pinned at this address until
                    // after `hwnd` is destroyed following the message loop exit.
                    unsafe {
                        set_window_user_data(
                            hwnd,
                            (&*state as *const ListenerWindowState) as isize,
                        );
                        // Allow medium-IL secondary launches to post the wakeup message even when
                        // the primary instance runs elevated (UIPI).
                        ChangeWindowMessageFilterEx(
                            hwnd,
                            wakeup_msg,
                            MSGFLT_ALLOW,
                            ptr::null_mut(),
                        );
                    }

                    let _ = ready_tx.send(Ok(hwnd as usize));

                    let mut msg: MSG = unsafe { std::mem::zeroed() };
                    loop {
                        // SAFETY: Standard thread message pump for the listener window.
                        let status = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
                        if status <= 0 {
                            break;
                        }
                        unsafe {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }

                    // Guarantee `hwnd` is destroyed before `state` drops and before unregistering the class.
                    unsafe {
                        if IsWindow(hwnd) != 0 {
                            DestroyWindow(hwnd);
                        }
                    }
                    drop(state);

                    if registered_class {
                        // SAFETY: The listener window using `class_wide` has been destroyed.
                        unsafe {
                            UnregisterClassW(class_wide.as_ptr(), hinstance);
                        }
                    }
                })
                .map_err(|err| format!("failed to spawn listener thread: {err}"))?;

            match ready_rx.recv() {
                Ok(Ok(hwnd)) => Ok(Win32ListenerGuard {
                    hwnd: Some(hwnd),
                    thread: Some(join_handle),
                }),
                Ok(Err(err)) => {
                    let _ = join_handle.join();
                    Err(err)
                }
                Err(_) => {
                    let _ = join_handle.join();
                    Err("listener thread exited before completing initialization".to_owned())
                }
            }
        }
    }

    impl SingleInstancePort for Win32SingleInstancePort {
        type Primary = Win32SingleInstancePrimary;

        fn acquire(&self) -> SingleInstanceAcquisition<Self::Primary> {
            let mutex_wide = encode_wide_nul(&self.config.mutex_name);
            // SAFETY: `mutex_wide` is a valid NUL-terminated UTF-16 string; we do not take
            // initial ownership (`0`) because existence of the named kernel object suffices.
            let handle = unsafe { CreateMutexW(ptr::null(), 0, mutex_wide.as_ptr()) };
            let last_error = unsafe { GetLastError() };

            match classify_mutex_result(handle.is_null(), last_error) {
                MutexClassification::PrimaryOwned => {
                    SingleInstanceAcquisition::Primary(Win32SingleInstancePrimary {
                        mutex_handle: Some(handle as usize),
                        config: self.config.clone(),
                    })
                }
                MutexClassification::AlreadyRunningCloseHandle => {
                    // SAFETY: `CreateMutexW` returned a valid duplicate handle on `ERROR_ALREADY_EXISTS`.
                    unsafe {
                        CloseHandle(handle);
                    }
                    SingleInstanceAcquisition::AlreadyRunning
                }
                MutexClassification::AlreadyRunningNoHandle => {
                    SingleInstanceAcquisition::AlreadyRunning
                }
                MutexClassification::UnexpectedError => {
                    SingleInstanceAcquisition::Primary(Win32SingleInstancePrimary {
                        mutex_handle: None,
                        config: self.config.clone(),
                    })
                }
            }
        }

        fn notify_primary(&self) -> WakeupSendOutcome {
            let msg_wide = encode_wide_nul(&self.config.wakeup_message_name);
            // SAFETY: `msg_wide` is a valid NUL-terminated UTF-16 string.
            let wakeup_msg = unsafe { RegisterWindowMessageW(msg_wide.as_ptr()) };
            if wakeup_msg == 0 {
                return WakeupSendOutcome::TimedOut;
            }

            let class_wide = encode_wide_nul(&self.config.window_class_name);
            retry_send_wakeup(
                self.config.retry_timeout,
                self.config.poll_interval,
                Instant::now,
                thread::sleep,
                || {
                    // SAFETY: Searching message-only windows by NUL-terminated UTF-16 class name.
                    let hwnd = unsafe {
                        FindWindowExW(
                            HWND_MESSAGE,
                            ptr::null_mut(),
                            class_wide.as_ptr(),
                            ptr::null(),
                        )
                    };
                    if hwnd.is_null() {
                        return false;
                    }
                    // SAFETY: `hwnd` is the primary's message-only listener and `wakeup_msg` is
                    // the registered **Instance Wakeup** message ID.
                    unsafe { PostMessageW(hwnd, wakeup_msg, 0, 0) != 0 }
                },
            )
        }
    }
}

#[cfg(not(windows))]
mod non_win32_impl {
    use std::sync::Arc;

    use super::{
        SingleInstanceAcquisition, SingleInstancePort, SingleInstancePrimary, WakeupSendOutcome,
        Win32ListenerGuard, Win32SingleInstancePort, Win32SingleInstancePrimary,
    };

    impl SingleInstancePrimary for Win32SingleInstancePrimary {
        type ListenerGuard = Win32ListenerGuard;

        fn start_listener(
            &self,
            _on_wakeup: Arc<dyn Fn() + Send + Sync>,
        ) -> Result<Self::ListenerGuard, String> {
            Ok(Win32ListenerGuard {})
        }
    }

    impl SingleInstancePort for Win32SingleInstancePort {
        type Primary = Win32SingleInstancePrimary;

        fn acquire(&self) -> SingleInstanceAcquisition<Self::Primary> {
            SingleInstanceAcquisition::Primary(Win32SingleInstancePrimary {
                config: self.config.clone(),
            })
        }

        fn notify_primary(&self) -> WakeupSendOutcome {
            WakeupSendOutcome::TimedOut
        }
    }
}
