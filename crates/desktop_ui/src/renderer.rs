use contracts::OpacityPreset;

use crate::UiError;
use crate::theme::ResolvedTheme;
use crate::window::{
    COMPACT_CARD_BORDER_WIDTH_DIP, COMPACT_CARD_CORNER_RADIUS_DIP, COMPACT_CARD_DEFAULT_HEIGHT_DIP,
    COMPACT_CARD_WIDTH_DIP,
};

/// Active Direct3D 11 driver backend selected during renderer initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RendererBackendKind {
    Hardware,
    Warp,
}

/// Pure render description for a single **Compact View** frame.
///
/// Downstream slices extend this scene with metric rings/pills (#42) and highlight animation (#45).
#[derive(Clone, Debug, PartialEq)]
pub struct CompactScene {
    pub width_dip: f32,
    pub height_dip: f32,
    pub corner_radius_dip: f32,
    pub border_width_dip: f32,
    pub theme: ResolvedTheme,
    pub opacity: OpacityPreset,
    pub highlight_alpha: f32,
}

impl CompactScene {
    pub fn empty_card(theme: ResolvedTheme, opacity: OpacityPreset) -> Self {
        Self {
            width_dip: COMPACT_CARD_WIDTH_DIP,
            height_dip: COMPACT_CARD_DEFAULT_HEIGHT_DIP,
            corner_radius_dip: COMPACT_CARD_CORNER_RADIUS_DIP,
            border_width_dip: COMPACT_CARD_BORDER_WIDTH_DIP,
            theme,
            opacity,
            highlight_alpha: 0.0,
        }
    }
}

/// Attempts hardware D3D11 device creation first and falls back to WARP software rendering.
///
/// If both attempts fail, returns [`UiError::RendererInitFailed`] preserving both failure details.
pub fn select_d3d_device_with_fallback<D, E, F>(
    mut try_create: F,
) -> Result<(D, RendererBackendKind), UiError>
where
    E: std::fmt::Display,
    F: FnMut(RendererBackendKind) -> Result<D, E>,
{
    match try_create(RendererBackendKind::Hardware) {
        Ok(device) => Ok((device, RendererBackendKind::Hardware)),
        Err(hw_err) => {
            log::warn!("D3D11 hardware device creation failed ({hw_err}); falling back to WARP");
            match try_create(RendererBackendKind::Warp) {
                Ok(device) => Ok((device, RendererBackendKind::Warp)),
                Err(warp_err) => Err(UiError::RendererInitFailed(format!(
                    "D3D11 hardware failed ({hw_err}); WARP fallback failed ({warp_err})"
                ))),
            }
        }
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
        D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT,
        D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    };
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
        D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    };
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
        DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
        IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    };
    use windows::core::Interface;

    use super::{CompactScene, RendererBackendKind, select_d3d_device_with_fallback};
    use crate::UiError;
    use crate::theme::ThemePalette;

    /// Direct3D 11 + DXGI composition swap chain + Direct2D + DirectComposition renderer
    /// bound to the **Compact View** window on the UI main thread.
    pub(crate) struct DCompRenderer {
        // Field drop order is significant: release target bitmap and D2D/DComp resources
        // before dropping the swap chain and D3D11 device.
        target_bitmap: Option<ID2D1Bitmap1>,
        d2d_context: ID2D1DeviceContext,
        _d2d_device: ID2D1Device,
        _d2d_factory: ID2D1Factory1,
        dcomp_visual: IDCompositionVisual,
        dcomp_target: IDCompositionTarget,
        dcomp_device: IDCompositionDevice,
        swap_chain: IDXGISwapChain1,
        _d3d_device: ID3D11Device,
        backend_kind: RendererBackendKind,
        dpi: u32,
    }

    impl DCompRenderer {
        pub(crate) fn new(
            compact_hwnd: HWND,
            width_px: u32,
            height_px: u32,
            dpi: u32,
        ) -> Result<Self, UiError> {
            let (d3d_device, backend_kind) =
                select_d3d_device_with_fallback(create_d3d11_device)?;
            let dxgi_device: IDXGIDevice = d3d_device.cast().map_err(|e| {
                UiError::RendererInitFailed(format!("failed to query IDXGIDevice: {e}"))
            })?;

            // SAFETY: Creating DXGI factory and composition swap chain on the UI thread.
            let dxgi_factory: IDXGIFactory2 =
                unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.map_err(|e| {
                    UiError::RendererInitFailed(format!("CreateDXGIFactory2 failed: {e}"))
                })?;

            let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width_px.max(1),
                Height: height_px.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            // SAFETY: `dxgi_device` and `swap_desc` are valid.
            let swap_chain = unsafe {
                dxgi_factory.CreateSwapChainForComposition(&dxgi_device, &swap_desc, None)
            }
            .map_err(|e| {
                UiError::RendererInitFailed(format!("CreateSwapChainForComposition failed: {e}"))
            })?;

            // SAFETY: Single-threaded D2D1 factory + device + device context on the UI thread.
            let d2d_factory: ID2D1Factory1 =
                unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.map_err(
                    |e| UiError::RendererInitFailed(format!("D2D1CreateFactory failed: {e}")),
                )?;
            let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device) }.map_err(|e| {
                UiError::RendererInitFailed(format!("ID2D1Factory1::CreateDevice failed: {e}"))
            })?;
            let d2d_context = unsafe {
                d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            }
            .map_err(|e| {
                UiError::RendererInitFailed(format!(
                    "ID2D1Device::CreateDeviceContext failed: {e}"
                ))
            })?;

            // SAFETY: DirectComposition device, HWND target, and root visual binding.
            let dcomp_device: IDCompositionDevice =
                unsafe { DCompositionCreateDevice(&dxgi_device) }.map_err(|e| {
                    UiError::RendererInitFailed(format!("DCompositionCreateDevice failed: {e}"))
                })?;
            let dcomp_target = unsafe { dcomp_device.CreateTargetForHwnd(compact_hwnd, true) }
                .map_err(|e| {
                    UiError::RendererInitFailed(format!("CreateTargetForHwnd failed: {e}"))
                })?;
            let dcomp_visual = unsafe { dcomp_device.CreateVisual() }.map_err(|e| {
                UiError::RendererInitFailed(format!("CreateVisual failed: {e}"))
            })?;
            unsafe {
                dcomp_visual.SetContent(&swap_chain).map_err(|e| {
                    UiError::RendererInitFailed(format!("SetContent(swap_chain) failed: {e}"))
                })?;
                dcomp_target.SetRoot(&dcomp_visual).map_err(|e| {
                    UiError::RendererInitFailed(format!("SetRoot(visual) failed: {e}"))
                })?;
                dcomp_device.Commit().map_err(|e| {
                    UiError::RendererInitFailed(format!("IDCompositionDevice::Commit failed: {e}"))
                })?;
            }

            let effective_dpi = dpi.max(96);
            let target_bitmap = create_target_bitmap(&d2d_context, &swap_chain, effective_dpi)?;
            // SAFETY: `target_bitmap` was just created from `swap_chain` on `d2d_context`.
            unsafe {
                d2d_context.SetTarget(&target_bitmap);
                d2d_context.SetDpi(effective_dpi as f32, effective_dpi as f32);
            }

            log::info!("desktop_ui DComp renderer initialized ({backend_kind:?}, dpi={effective_dpi})");

            Ok(Self {
                target_bitmap: Some(target_bitmap),
                d2d_context,
                _d2d_device: d2d_device,
                _d2d_factory: d2d_factory,
                dcomp_visual,
                dcomp_target,
                dcomp_device,
                swap_chain,
                _d3d_device: d3d_device,
                backend_kind,
                dpi: effective_dpi,
            })
        }

        #[allow(dead_code)]
        pub(crate) fn backend_kind(&self) -> RendererBackendKind {
            self.backend_kind
        }

        pub(crate) fn render(&mut self, scene: &CompactScene) -> Result<(), UiError> {
            let palette = ThemePalette::for_theme(scene.theme);
            let bg_color = palette.card_background(scene.opacity).to_d2d();
            let border_color = palette.card_border.to_d2d();

            let inset = scene.border_width_dip * 0.5;
            let rounded_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: inset,
                    top: inset,
                    right: (scene.width_dip - inset).max(inset),
                    bottom: (scene.height_dip - inset).max(inset),
                },
                radiusX: scene.corner_radius_dip,
                radiusY: scene.corner_radius_dip,
            };

            // SAFETY: All D2D1/DXGI/DComp resources live on this UI thread and target bitmap is bound.
            unsafe {
                self.d2d_context.SetDpi(self.dpi as f32, self.dpi as f32);
                self.d2d_context.BeginDraw();

                let transparent = D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                };
                self.d2d_context.Clear(Some(&transparent));

                let fill_brush = self
                    .d2d_context
                    .CreateSolidColorBrush(&bg_color, None)
                    .map_err(|e| {
                        let _ = self.d2d_context.EndDraw(None, None);
                        UiError::RendererInitFailed(format!("CreateSolidColorBrush(bg) failed: {e}"))
                    })?;
                self.d2d_context
                    .FillRoundedRectangle(&rounded_rect, &fill_brush);

                let border_brush = self
                    .d2d_context
                    .CreateSolidColorBrush(&border_color, None)
                    .map_err(|e| {
                        let _ = self.d2d_context.EndDraw(None, None);
                        UiError::RendererInitFailed(format!(
                            "CreateSolidColorBrush(border) failed: {e}"
                        ))
                    })?;
                self.d2d_context.DrawRoundedRectangle(
                    &rounded_rect,
                    &border_brush,
                    scene.border_width_dip,
                    None,
                );

                self.d2d_context.EndDraw(None, None).map_err(|e| {
                    UiError::RendererInitFailed(format!("ID2D1DeviceContext::EndDraw failed: {e}"))
                })?;

                self.swap_chain
                    .Present(0, DXGI_PRESENT(0))
                    .ok()
                    .map_err(|e| {
                        UiError::RendererInitFailed(format!("IDXGISwapChain1::Present failed: {e}"))
                    })?;

                self.dcomp_device.Commit().map_err(|e| {
                    UiError::RendererInitFailed(format!("IDCompositionDevice::Commit failed: {e}"))
                })?;
            }

            Ok(())
        }
    }

    impl Drop for DCompRenderer {
        fn drop(&mut self) {
            // SAFETY: Unbind target bitmap and detach DComp visual before COM pointers drop.
            unsafe {
                self.d2d_context.SetTarget(None);
                self.target_bitmap = None;
                let _ = self.dcomp_visual.SetContent(None);
                let _ = self.dcomp_target.SetRoot(None);
                let _ = self.dcomp_device.Commit();
            }
        }
    }

    fn create_d3d11_device(kind: RendererBackendKind) -> windows::core::Result<ID3D11Device> {
        let driver_type = match kind {
            RendererBackendKind::Hardware => D3D_DRIVER_TYPE_HARDWARE,
            RendererBackendKind::Warp => D3D_DRIVER_TYPE_WARP,
        };
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device: Option<ID3D11Device> = None;

        // SAFETY: Standard D3D11 device creation with BGRA support for Direct2D interop.
        unsafe {
            D3D11CreateDevice(
                None,
                driver_type,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        device.ok_or_else(|| {
            windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "D3D11CreateDevice returned null device",
            )
        })
    }

    fn create_target_bitmap(
        d2d_context: &ID2D1DeviceContext,
        swap_chain: &IDXGISwapChain1,
        dpi: u32,
    ) -> Result<ID2D1Bitmap1, UiError> {
        // SAFETY: Backbuffer 0 is an IDXGISurface on our BGRA premultiplied swap chain.
        let surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0) }.map_err(|e| {
            UiError::RendererInitFailed(format!("IDXGISwapChain1::GetBuffer(0) failed: {e}"))
        })?;

        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };

        // SAFETY: `surface` and `props` match the swap chain format and alpha mode.
        unsafe { d2d_context.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }.map_err(|e| {
            UiError::RendererInitFailed(format!("CreateBitmapFromDxgiSurface failed: {e}"))
        })
    }
}
