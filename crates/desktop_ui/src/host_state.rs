//! Pure, platform-independent host state machines for **Render Pause** and Direct2D/DXGI
//! device-loss recovery.

/// Numeric HRESULT value for `D2DERR_RECREATE_TARGET` (`0x8899000C`).
pub const D2DERR_RECREATE_TARGET_CODE: i32 = 0x8899_000C_u32 as i32;

/// Numeric HRESULT value for `DXGI_ERROR_DEVICE_REMOVED` (`0x887A0005`).
pub const DXGI_ERROR_DEVICE_REMOVED_CODE: i32 = 0x887A_0005_u32 as i32;

/// Numeric HRESULT value for `DXGI_ERROR_DEVICE_RESET` (`0x887A0007`).
pub const DXGI_ERROR_DEVICE_RESET_CODE: i32 = 0x887A_0007_u32 as i32;

#[cfg(windows)]
const _: () = {
    assert!(
        D2DERR_RECREATE_TARGET_CODE == windows::Win32::Foundation::D2DERR_RECREATE_TARGET.0
    );
    assert!(
        DXGI_ERROR_DEVICE_REMOVED_CODE
            == windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED.0
    );
    assert!(
        DXGI_ERROR_DEVICE_RESET_CODE == windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_RESET.0
    );
};

/// Returns `true` when `hresult` indicates a recoverable Direct2D/DXGI device loss
/// (`D2DERR_RECREATE_TARGET`, `DXGI_ERROR_DEVICE_REMOVED`, or `DXGI_ERROR_DEVICE_RESET`).
pub const fn is_device_lost_hresult(code: i32) -> bool {
    matches!(
        code,
        D2DERR_RECREATE_TARGET_CODE
            | DXGI_ERROR_DEVICE_REMOVED_CODE
            | DXGI_ERROR_DEVICE_RESET_CODE
    )
}

/// Maps a Windows `GUID_CONSOLE_DISPLAY_STATE` payload value (`0 = off`, `1 = on`, `2 = dimmed`)
/// to whether the console display is off (`Some(true)` for off, `Some(false)` for on/dimmed,
/// `None` for unrecognized values).
pub const fn display_state_is_off(raw_state: u32) -> Option<bool> {
    match raw_state {
        0 => Some(true),
        1 | 2 => Some(false),
        _ => None,
    }
}

/// Combined **Render Pause** state machine (`session_locked || system_suspended || display_off`).
///
/// Transition setters return `Some(new_paused)` **only** when the combined `is_paused()` value
/// flips, guaranteeing duplicate or overlapping OS power/session notifications never emit
/// redundant `UiEvent::PowerPauseChanged` events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderPauseState {
    session_locked: bool,
    system_suspended: bool,
    display_off: bool,
}

impl RenderPauseState {
    pub const fn new() -> Self {
        Self {
            session_locked: false,
            system_suspended: false,
            display_off: false,
        }
    }

    pub const fn is_paused(&self) -> bool {
        self.session_locked || self.system_suspended || self.display_off
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub const fn session_locked(&self) -> bool {
        self.session_locked
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub const fn system_suspended(&self) -> bool {
        self.system_suspended
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub const fn display_off(&self) -> bool {
        self.display_off
    }

    pub fn set_session_locked(&mut self, locked: bool) -> Option<bool> {
        self.apply_transition(|s| s.session_locked = locked)
    }

    pub fn set_system_suspended(&mut self, suspended: bool) -> Option<bool> {
        self.apply_transition(|s| s.system_suspended = suspended)
    }

    pub fn set_display_off(&mut self, off: bool) -> Option<bool> {
        self.apply_transition(|s| s.display_off = off)
    }

    fn apply_transition(&mut self, update: impl FnOnce(&mut Self)) -> Option<bool> {
        let prev = self.is_paused();
        update(self);
        let next = self.is_paused();
        (prev != next).then_some(next)
    }
}

/// Tracks consecutive Direct2D/DXGI renderer recovery failures.
///
/// Any successful recovery resets the consecutive failure counter back to `0`. Reaching
/// [`Self::MAX_CONSECUTIVE_FAILURES`] (`3`) exhausts recovery and maps to
/// `UiError::DeviceLostExhausted`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceRecoveryTracker {
    consecutive_failures: u32,
}

impl DeviceRecoveryTracker {
    pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;

    pub const fn new() -> Self {
        Self {
            consecutive_failures: 0,
        }
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub const fn is_exhausted(&self) -> bool {
        self.consecutive_failures >= Self::MAX_CONSECUTIVE_FAILURES
    }

    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
    }

    /// Increments the consecutive failure count and returns `true` when recovery is exhausted
    /// (`consecutive_failures >= MAX_CONSECUTIVE_FAILURES`).
    pub fn record_failure(&mut self) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.is_exhausted()
    }
}
