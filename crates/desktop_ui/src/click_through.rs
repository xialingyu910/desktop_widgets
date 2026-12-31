//! Internal **Click-Through** toggle primitive for the **Compact View** window (#41).
//!
//! Designed to be consumed by the **Click-Through** & **Click-Through Suspension** slice (#47).
//!
//! # Verified Route (Windows 10/11)
//!
//! DirectComposition (`WS_EX_NOREDIRECTIONBITMAP` + `CreateSwapChainForComposition`) remains
//! fully visible with premultiplied-alpha rounded corners and live frame updates when
//! `WS_EX_LAYERED | WS_EX_TRANSPARENT` is toggled on and off at runtime via
//! `SetWindowLongPtrW(GWL_EXSTYLE)` + `SetWindowPos(SWP_FRAMECHANGED)`. Mouse hit-testing
//! passes through to underlying windows on other threads and other processes while enabled,
//! and cleanly returns to the **Compact View** when disabled.

// Consumed by downstream Click-Through integration slice (#47) and `test-support` probes.
#![allow(dead_code)]

use crate::UiError;

/// Win32 `WS_EX_TRANSPARENT` extended window style bit (`0x0000_0020`).
pub const EX_STYLE_TRANSPARENT: u32 = 0x0000_0020;

/// Win32 `WS_EX_LAYERED` extended window style bit (`0x0008_0000`).
pub const EX_STYLE_LAYERED: u32 = 0x0008_0000;

/// Combined extended style mask toggled for cross-thread/cross-process **Click-Through**.
pub const CLICK_THROUGH_EX_STYLE_MASK: u32 = EX_STYLE_LAYERED | EX_STYLE_TRANSPARENT;

/// Computes effective **Click-Through** state from persisted configuration and live tray presence.
///
/// When no system tray icon exists (`tray_present == false`), **Click-Through Suspension**
/// temporarily forces effective click-through to `false` without mutating persisted config.
pub const fn effective_click_through(configured: bool, tray_present: bool) -> bool {
    configured && tray_present
}

/// Underlying OS mechanism used to achieve **Click-Through** on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickThroughStrategy {
    /// Keep DirectComposition (`WS_EX_NOREDIRECTIONBITMAP`) active and toggle
    /// `WS_EX_LAYERED | WS_EX_TRANSPARENT` at runtime.
    DCompLayeredTransparent,
}

/// Computes the next `GWL_EXSTYLE` value when toggling **Click-Through**.
///
/// Only the `WS_EX_LAYERED | WS_EX_TRANSPARENT` bits are modified; all other extended
/// style bits (`WS_EX_TOOLWINDOW`, `WS_EX_NOACTIVATE`, `WS_EX_NOREDIRECTIONBITMAP`,
/// `WS_EX_TOPMOST`, etc.) are preserved unchanged.
pub const fn compute_click_through_ex_style(current_ex_style: u32, enabled: bool) -> u32 {
    if enabled {
        current_ex_style | CLICK_THROUGH_EX_STYLE_MASK
    } else {
        current_ex_style & !CLICK_THROUGH_EX_STYLE_MASK
    }
}

/// Returns `true` when `ex_style` carries both `WS_EX_LAYERED` and `WS_EX_TRANSPARENT`.
pub const fn is_click_through_ex_style(ex_style: u32) -> bool {
    (ex_style & CLICK_THROUGH_EX_STYLE_MASK) == CLICK_THROUGH_EX_STYLE_MASK
}

/// Platform seam for applying **Click-Through** to a target window.
pub trait ClickThroughBackend {
    fn apply(&mut self, enabled: bool) -> Result<(), UiError>;
}

/// Stateful **Click-Through** switch primitive that tracks effective state,
/// suppresses redundant OS style updates, and preserves state on backend failure.
pub struct ClickThroughController<B> {
    backend: B,
    enabled: bool,
    strategy: ClickThroughStrategy,
}

impl<B> ClickThroughController<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            enabled: false,
            strategy: ClickThroughStrategy::DCompLayeredTransparent,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn strategy(&self) -> ClickThroughStrategy {
        self.strategy
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }
}

impl<B: ClickThroughBackend> ClickThroughController<B> {
    /// Applies the requested **Click-Through** state if it differs from the current state.
    ///
    /// Returns `Ok(true)` when a transition was applied, `Ok(false)` when already in the
    /// requested state (no backend call made), or `Err` without mutating internal state.
    pub fn set_enabled(&mut self, enabled: bool) -> Result<bool, UiError> {
        if self.enabled == enabled {
            return Ok(false);
        }
        self.backend.apply(enabled)?;
        self.enabled = enabled;
        Ok(true)
    }

    /// Forces the backend to apply `enabled` even if it matches the cached state
    /// (useful after initial window creation or window recreation).
    pub fn sync_enabled(&mut self, enabled: bool) -> Result<(), UiError> {
        self.backend.apply(enabled)?;
        self.enabled = enabled;
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use windows::Win32::Foundation::{ERROR_SUCCESS, GetLastError, HWND, SetLastError};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, IsWindow, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_EX_LAYERED,
        WS_EX_TRANSPARENT,
    };

    use super::{
        ClickThroughBackend, ClickThroughController, EX_STYLE_LAYERED, EX_STYLE_TRANSPARENT,
        compute_click_through_ex_style, is_click_through_ex_style,
    };
    use crate::UiError;

    // Compile-time check that our platform-independent bit constants match Win32 headers.
    const _: () = assert!(EX_STYLE_TRANSPARENT == WS_EX_TRANSPARENT.0);
    const _: () = assert!(EX_STYLE_LAYERED == WS_EX_LAYERED.0);

    /// Applies **Click-Through** directly to a Win32 top-level `HWND` by toggling
    /// `WS_EX_LAYERED | WS_EX_TRANSPARENT` while keeping `WS_EX_NOREDIRECTIONBITMAP`
    /// and DirectComposition intact.
    pub fn apply_click_through(hwnd: HWND, enabled: bool) -> Result<(), UiError> {
        // SAFETY: `IsWindow` safely validates any HWND on the current desktop.
        if hwnd.0.is_null() || !unsafe { IsWindow(hwnd).as_bool() } {
            return Err(UiError::WindowInitFailed(
                "cannot toggle click-through on an invalid HWND".into(),
            ));
        }

        // SAFETY: `hwnd` was validated above; reading `GWL_EXSTYLE` is non-mutating.
        let current_ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let next_ex = compute_click_through_ex_style(current_ex, enabled);

        if next_ex != current_ex {
            // SAFETY: Win32 documents clearing last error before `SetWindowLongPtrW` so a
            // previous value of 0 can be distinguished from an actual failure.
            unsafe {
                SetLastError(ERROR_SUCCESS);
                let prev = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_ex as isize);
                if prev == 0 {
                    let err = GetLastError();
                    if err != ERROR_SUCCESS {
                        return Err(UiError::WindowInitFailed(format!(
                            "SetWindowLongPtrW(GWL_EXSTYLE) failed: {err:?}"
                        )));
                    }
                }

                // Flush cached window style/hit-test state without moving, resizing,
                // changing Z-order, or activating the window.
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                )
                .map_err(|e| {
                    UiError::WindowInitFailed(format!(
                        "SetWindowPos(SWP_FRAMECHANGED) after click-through toggle failed: {e}"
                    ))
                })?;
            }
        }

        Ok(())
    }

    /// Queries whether `hwnd` currently has `WS_EX_LAYERED | WS_EX_TRANSPARENT` applied.
    pub fn read_click_through_active(hwnd: HWND) -> bool {
        if hwnd.0.is_null() {
            return false;
        }
        // SAFETY: Read-only query on `hwnd`.
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        is_click_through_ex_style(ex)
    }

    /// Win32 [`ClickThroughBackend`] bound to a single **Compact View** `HWND`.
    pub struct Win32ClickThroughBackend {
        hwnd: HWND,
    }

    impl Win32ClickThroughBackend {
        pub fn new(hwnd: HWND) -> Self {
            Self { hwnd }
        }

        pub fn hwnd(&self) -> HWND {
            self.hwnd
        }
    }

    impl ClickThroughBackend for Win32ClickThroughBackend {
        fn apply(&mut self, enabled: bool) -> Result<(), UiError> {
            apply_click_through(self.hwnd, enabled)
        }
    }

    /// Convenience alias for the production Win32 **Click-Through** controller (#47).
    pub type Win32ClickThroughController = ClickThroughController<Win32ClickThroughBackend>;

    impl ClickThroughController<Win32ClickThroughBackend> {
        pub fn for_hwnd(hwnd: HWND) -> Self {
            Self::new(Win32ClickThroughBackend::new(hwnd))
        }
    }

    /// Test-only probe harness wrapping the real `SharedGpuDevices` + `DCompRenderer` so
    /// `tests/click_through_probe.rs` can verify DComp rendering and runtime **Click-Through**
    /// toggling.
    #[cfg(feature = "test-support")]
    pub struct DCompClickThroughProbe {
        gpu: crate::renderer::SharedGpuStack<
            crate::renderer::win32::SharedGpuDevices,
            crate::renderer::win32::DCompRenderer,
        >,
        controller: Win32ClickThroughController,
    }

    #[cfg(feature = "test-support")]
    impl Drop for DCompClickThroughProbe {
        fn drop(&mut self) {
            self.gpu
                .destroy(crate::renderer::win32::SharedGpuDevices::commit_dcomp_best_effort);
        }
    }

    #[cfg(feature = "test-support")]
    impl DCompClickThroughProbe {
        pub fn new(
            hwnd: HWND,
            width_px: u32,
            height_px: u32,
            dpi: u32,
        ) -> Result<Self, UiError> {
            let mut gpu = crate::renderer::SharedGpuStack::new();
            gpu.init(crate::renderer::win32::SharedGpuDevices::new, |devices| {
                crate::renderer::win32::DCompRenderer::new(devices, hwnd, width_px, height_px, dpi)
            })?;
            let controller = Win32ClickThroughController::for_hwnd(hwnd);
            Ok(Self { gpu, controller })
        }

        pub fn render(&mut self, scene: &crate::renderer::CompactScene) -> Result<(), UiError> {
            let (devices, renderer) = self.gpu.parts_mut().ok_or_else(|| {
                UiError::RendererInitFailed("probe renderer unavailable".into())
            })?;
            renderer
                .render(devices, scene)
                .map_err(crate::renderer::RenderError::into_ui_error)
        }

        pub fn set_click_through(&mut self, enabled: bool) -> Result<bool, UiError> {
            self.controller.set_enabled(enabled)
        }

        pub fn sync_click_through(&mut self, enabled: bool) -> Result<(), UiError> {
            self.controller.sync_enabled(enabled)
        }

        pub fn is_click_through_enabled(&self) -> bool {
            self.controller.is_enabled()
        }

        pub fn backend_kind(&self) -> crate::renderer::RendererBackendKind {
            self.gpu
                .shared()
                .expect("probe SharedGpuDevices initialized")
                .backend_kind()
        }
    }
}
