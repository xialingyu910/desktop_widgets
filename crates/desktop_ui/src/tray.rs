use std::fmt;
use std::time::Duration;

use crate::UiError;

/// Maximum retry attempts for startup tray init and `TaskbarCreated` recovery (`5 × 500 ms`).
pub const TRAY_RETRY_COUNT: u32 = 5;

/// Delay between consecutive tray creation retries in milliseconds.
pub const TRAY_RETRY_INTERVAL_MS: u32 = 500;

/// Stable icon identifier used with `Shell_NotifyIconW`.
#[cfg_attr(not(windows), allow(dead_code))]
pub const TRAY_ICON_ID: u32 = 1;

/// Balloon notification payload displayed via the system tray icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayNotice {
    pub title: String,
    pub body: String,
}

/// Side effects produced by a [`TrayState`] transition for the host backend to execute.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayTransition {
    pub start_retry_timer: bool,
    pub stop_retry_timer: bool,
    pub flush_notice: Option<TrayNotice>,
    pub retries_exhausted: bool,
    pub presence_changed: bool,
}

/// Pure tray presence, retry, and latest-only notice-buffering state machine.
#[derive(Clone, Debug, Default)]
pub struct TrayState {
    present: bool,
    pending_notice: Option<TrayNotice>,
    retries_remaining: u32,
    retry_timer_active: bool,
}

impl TrayState {
    pub const fn new() -> Self {
        Self {
            present: false,
            pending_notice: None,
            retries_remaining: 0,
            retry_timer_active: false,
        }
    }

    pub const fn is_present(&self) -> bool {
        self.present
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn pending_notice(&self) -> Option<&TrayNotice> {
        self.pending_notice.as_ref()
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub const fn retry_timer_active(&self) -> bool {
        self.retry_timer_active
    }

    pub fn mark_startup_ready(&mut self) {
        self.present = true;
        self.retries_remaining = 0;
        self.retry_timer_active = false;
    }

    /// Routes an incoming tray notice.
    ///
    /// - When the tray icon is present, returns `Some(notice)` for immediate display.
    /// - When the tray icon is absent, retains **only the latest** notice (overwriting any older
    ///   buffered notice) and returns `None`.
    pub fn enqueue_notice(&mut self, notice: TrayNotice) -> Option<TrayNotice> {
        if self.present {
            Some(notice)
        } else {
            self.pending_notice = Some(notice);
            None
        }
    }

    /// Handles a `TaskbarCreated` broadcast after attempting an immediate icon re-registration.
    pub fn on_taskbar_created(&mut self, immediate_add_succeeded: bool) -> TrayTransition {
        let was_present = self.present;
        if immediate_add_succeeded {
            let stop_retry_timer = self.retry_timer_active;
            self.present = true;
            self.retry_timer_active = false;
            self.retries_remaining = 0;
            TrayTransition {
                start_retry_timer: false,
                stop_retry_timer,
                flush_notice: self.pending_notice.take(),
                retries_exhausted: false,
                presence_changed: !was_present,
            }
        } else {
            self.present = false;
            self.retries_remaining = TRAY_RETRY_COUNT;
            self.retry_timer_active = true;
            TrayTransition {
                start_retry_timer: true,
                stop_retry_timer: false,
                flush_notice: None,
                retries_exhausted: false,
                presence_changed: was_present,
            }
        }
    }

    /// Handles a `500 ms` `TaskbarCreated` retry timer tick after attempting `NIM_ADD`.
    pub fn on_retry_timer_tick(&mut self, add_succeeded: bool) -> TrayTransition {
        if !self.retry_timer_active || self.present {
            return TrayTransition::default();
        }
        if add_succeeded {
            self.present = true;
            self.retry_timer_active = false;
            self.retries_remaining = 0;
            TrayTransition {
                start_retry_timer: false,
                stop_retry_timer: true,
                flush_notice: self.pending_notice.take(),
                retries_exhausted: false,
                presence_changed: true,
            }
        } else {
            self.retries_remaining = self.retries_remaining.saturating_sub(1);
            if self.retries_remaining == 0 {
                self.retry_timer_active = false;
                TrayTransition {
                    start_retry_timer: false,
                    stop_retry_timer: true,
                    flush_notice: None,
                    retries_exhausted: true,
                    presence_changed: false,
                }
            } else {
                TrayTransition::default()
            }
        }
    }

    /// Clears transient tray state and discards any buffered notice on host shutdown.
    pub fn on_exit(&mut self) {
        self.pending_notice = None;
        self.present = false;
        self.retry_timer_active = false;
        self.retries_remaining = 0;
    }
}

/// Registers or refreshes a tray icon using `NIM_ADD`, falling back to `NIM_MODIFY` when the
/// `(hWnd, uID)` icon is already registered (e.g. a non-restart `TaskbarCreated` broadcast).
pub fn add_or_refresh_tray_icon<FAdd, FModify>(
    mut try_add: FAdd,
    mut try_modify: FModify,
) -> Result<(), String>
where
    FAdd: FnMut() -> bool,
    FModify: FnMut() -> bool,
{
    if try_add() {
        return Ok(());
    }
    if try_modify() {
        return Ok(());
    }
    Err("Shell_NotifyIconW(NIM_ADD) and fallback NIM_MODIFY returned FALSE".into())
}

/// Runs startup tray registration with up to `5 × 500 ms` retries.
///
/// If all retries fail, returns [`UiError::TrayInitFailed`].
pub fn init_tray_with_retries<E, F, S>(mut try_add: F, mut sleep: S) -> Result<(), UiError>
where
    E: fmt::Display,
    F: FnMut() -> Result<(), E>,
    S: FnMut(Duration),
{
    let mut last_err = match try_add() {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    let interval = Duration::from_millis(TRAY_RETRY_INTERVAL_MS as u64);
    for attempt in 1..=TRAY_RETRY_COUNT {
        log::warn!(
            "startup tray init failed ({last_err}); retry {attempt}/{TRAY_RETRY_COUNT} after {TRAY_RETRY_INTERVAL_MS}ms"
        );
        sleep(interval);
        match try_add() {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }

    Err(UiError::TrayInitFailed(format!(
        "Shell_NotifyIconW(NIM_ADD) failed after {TRAY_RETRY_COUNT} retries: {last_err}"
    )))
}

/// Encodes `text` as a NUL-terminated UTF-16 fixed-size buffer without splitting surrogate pairs.
pub fn encode_utf16_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N <= 1 {
        return buf;
    }
    let max_units = N - 1;
    let mut cursor = 0usize;
    let mut scratch = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut scratch);
        if cursor + encoded.len() > max_units {
            break;
        }
        buf[cursor..cursor + encoded.len()].copy_from_slice(encoded);
        cursor += encoded.len();
    }
    buf[cursor] = 0;
    buf
}

#[cfg(windows)]
pub(crate) mod win32 {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MF_CHECKED, MF_ENABLED, MF_GRAYED,
        MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, PostMessageW, SetForegroundWindow,
        TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_NULL,
    };
    use windows::core::PCWSTR;

    use super::{
        TRAY_ICON_ID, TrayNotice, add_or_refresh_tray_icon, encode_utf16_fixed,
        init_tray_with_retries,
    };
    use crate::UiError;
    use crate::icon::win32::OwnedIcon;
    use crate::menu_model::{MenuCommand, MenuEntry};
    use crate::window::msg;

    const TRAY_TOOLTIP: &str = "Desktop Widgets";

    /// Owns the live Win32 system tray icon and its embedded `HICON`.
    pub(crate) struct Win32Tray {
        host_hwnd: HWND,
        icon: OwnedIcon,
        added: bool,
        ever_added: bool,
    }

    impl Win32Tray {
        pub(crate) fn new(host_hwnd: HWND, dpi: u32) -> Result<Self, UiError> {
            let icon = OwnedIcon::create_for_dpi(dpi)?;
            Ok(Self {
                host_hwnd,
                icon,
                added: false,
                ever_added: false,
            })
        }

        pub(crate) fn init_with_retries(&mut self) -> Result<(), UiError> {
            init_tray_with_retries(|| self.try_add_icon(), std::thread::sleep)
        }

        pub(crate) fn try_add_icon(&mut self) -> Result<(), String> {
            let mut nid = self.base_notify_data();
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = msg::WM_TRAY_CALLBACK;
            nid.hIcon = self.icon.hicon();
            nid.szTip = encode_utf16_fixed::<128>(TRAY_TOOLTIP);

            let res = add_or_refresh_tray_icon(
                // SAFETY: `self.host_hwnd` and `self.icon` are valid on the UI thread.
                || unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool(),
                // SAFETY: Refreshing an already-registered `(hWnd, uID)` icon on the UI thread.
                || unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool(),
            );
            match res {
                Ok(()) => {
                    self.added = true;
                    self.ever_added = true;
                    Ok(())
                }
                Err(err) => {
                    self.added = false;
                    Err(err)
                }
            }
        }

        pub(crate) fn show_balloon(&self, notice: &TrayNotice) {
            if !self.added {
                return;
            }
            let mut nid = self.base_notify_data();
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO;
            nid.szInfoTitle = encode_utf16_fixed::<64>(&notice.title);
            nid.szInfo = encode_utf16_fixed::<256>(&notice.body);

            // SAFETY: Valid `NOTIFYICONDATAW` targeting our live tray icon on the UI thread.
            let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool();
            if !ok {
                log::warn!("Shell_NotifyIconW(NIM_MODIFY, NIF_INFO) failed for tray notice");
            }
        }

        pub(crate) fn remove_icon(&mut self) {
            if !self.added && !self.ever_added {
                return;
            }
            let nid = self.base_notify_data();
            // SAFETY: Best-effort icon removal on the UI thread before window teardown.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            self.added = false;
            self.ever_added = false;
        }

        fn base_notify_data(&self) -> NOTIFYICONDATAW {
            NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.host_hwnd,
                uID: TRAY_ICON_ID,
                ..Default::default()
            }
        }
    }

    impl Drop for Win32Tray {
        fn drop(&mut self) {
            self.remove_icon();
        }
    }

    struct OwnedMenu(HMENU);

    impl Drop for OwnedMenu {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created by `CreatePopupMenu` and owns all attached submenus.
                let _ = unsafe { DestroyMenu(self.0) };
            }
        }
    }

    /// Displays the shared native Win32 popup menu at `(screen_x, screen_y)` and returns the
    /// chosen [`MenuCommand`], if any.
    ///
    /// Uses `owner_hwnd` (the hidden host window) with the standard `SetForegroundWindow` +
    /// `WM_NULL` pattern so clicking outside immediately dismisses the popup menu without
    /// activating the **Compact View**.
    pub(crate) fn show_popup_menu(
        owner_hwnd: HWND,
        screen_x: i32,
        screen_y: i32,
        entries: &[MenuEntry],
    ) -> Option<MenuCommand> {
        let mut commands = Vec::new();
        let menu = build_hmenu(entries, &mut commands)?;

        // SAFETY: Canonical Win32 tray popup menu pattern (SetForegroundWindow -> TrackPopupMenuEx -> PostMessage(WM_NULL)).
        unsafe {
            let _ = SetForegroundWindow(owner_hwnd);
            let chosen = TrackPopupMenuEx(
                menu.0,
                (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY).0,
                screen_x,
                screen_y,
                owner_hwnd,
                None,
            );
            let _ = PostMessageW(owner_hwnd, WM_NULL, WPARAM(0), LPARAM(0));

            if chosen.0 <= 0 {
                return None;
            }
            let idx = (chosen.0 as usize).checked_sub(1)?;
            commands.get(idx).cloned()
        }
    }

    fn build_hmenu(entries: &[MenuEntry], commands: &mut Vec<MenuCommand>) -> Option<OwnedMenu> {
        // SAFETY: Creating an empty Win32 popup menu on the UI thread.
        let hmenu = unsafe { CreatePopupMenu() }.ok()?;
        let owned = OwnedMenu(hmenu);

        for entry in entries {
            match entry {
                MenuEntry::Separator => {
                    // SAFETY: Appending a separator to a valid `HMENU`.
                    let _ = unsafe { AppendMenuW(owned.0, MF_SEPARATOR, 0, PCWSTR::null()) };
                }
                MenuEntry::Action {
                    id,
                    label,
                    checked,
                    enabled,
                } => {
                    commands.push(id.clone());
                    let cmd_id = commands.len();
                    let mut flags = MF_STRING;
                    flags |= if *checked { MF_CHECKED } else { MF_UNCHECKED };
                    flags |= if *enabled { MF_ENABLED } else { MF_GRAYED };
                    let wide = to_wide_nul(&escape_menu_label(label));
                    // SAFETY: `wide` is NUL-terminated and outlives `AppendMenuW`.
                    let _ = unsafe {
                        AppendMenuW(owned.0, flags, cmd_id, PCWSTR::from_raw(wide.as_ptr()))
                    };
                }
                MenuEntry::Submenu { label, children } => {
                    if let Some(child) = build_hmenu(children, commands) {
                        let wide = to_wide_nul(&escape_menu_label(label));
                        let child_raw = child.0;
                        // SAFETY: `child_raw` is a valid `HMENU`; if `AppendMenuW` succeeds,
                        // ownership transfers to `owned.0`.
                        let appended = unsafe {
                            AppendMenuW(
                                owned.0,
                                MF_POPUP | MF_STRING,
                                child_raw.0 as usize,
                                PCWSTR::from_raw(wide.as_ptr()),
                            )
                        };
                        if appended.is_ok() {
                            std::mem::forget(child);
                        }
                    }
                }
            }
        }

        Some(owned)
    }

    fn escape_menu_label(label: &str) -> String {
        if label.contains('&') {
            label.replace('&', "&&")
        } else {
            label.to_owned()
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}
