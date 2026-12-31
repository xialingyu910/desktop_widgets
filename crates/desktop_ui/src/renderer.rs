use contracts::{AppConfig, MetricSnapshot, OpacityPreset};

use crate::UiError;
use crate::compact_layout::{CompactLayout, compute_compact_layout};
use crate::theme::ResolvedTheme;
use crate::window::{COMPACT_CARD_BORDER_WIDTH_DIP, COMPACT_CARD_CORNER_RADIUS_DIP};

/// Active Direct3D 11 driver backend selected during renderer initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RendererBackendKind {
    Hardware,
    Warp,
}

/// Failure returned by a single rendering or swap-chain resize operation.
#[derive(Debug)]
pub enum RenderError {
    /// Recoverable Direct2D/DXGI device loss (`D2DERR_RECREATE_TARGET`,
    /// `DXGI_ERROR_DEVICE_REMOVED`, `DXGI_ERROR_DEVICE_RESET`).
    DeviceLost(String),
    /// Non-recoverable rendering failure.
    Fatal(UiError),
}

impl RenderError {
    #[cfg(windows)]
    pub(crate) fn into_ui_error(self) -> UiError {
        match self {
            Self::DeviceLost(msg) => UiError::RendererInitFailed(msg),
            Self::Fatal(err) => err,
        }
    }
}

impl From<UiError> for RenderError {
    fn from(err: UiError) -> Self {
        Self::Fatal(err)
    }
}

/// Pure render description for a single **Compact View** frame.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactScene {
    pub width_dip: f32,
    pub height_dip: f32,
    pub corner_radius_dip: f32,
    pub border_width_dip: f32,
    pub theme: ResolvedTheme,
    pub opacity: OpacityPreset,
    pub highlight_alpha: f32,
    pub layout: CompactLayout,
}

impl CompactScene {
    pub fn from_state(
        config: &AppConfig,
        snapshot: Option<&MetricSnapshot>,
        theme: ResolvedTheme,
        effective_click_through: bool,
        highlight_alpha: f32,
    ) -> Self {
        let layout = compute_compact_layout(config, snapshot, effective_click_through);
        Self {
            width_dip: layout.card_width_dip,
            height_dip: layout.card_height_dip,
            corner_radius_dip: COMPACT_CARD_CORNER_RADIUS_DIP,
            border_width_dip: COMPACT_CARD_BORDER_WIDTH_DIP,
            theme,
            opacity: config.opacity,
            highlight_alpha,
            layout,
        }
    }

    #[allow(dead_code)]
    pub fn empty_card(theme: ResolvedTheme, opacity: OpacityPreset) -> Self {
        let layout = CompactLayout::empty_card();
        Self {
            width_dip: layout.card_width_dip,
            height_dip: layout.card_height_dip,
            corner_radius_dip: COMPACT_CARD_CORNER_RADIUS_DIP,
            border_width_dip: COMPACT_CARD_BORDER_WIDTH_DIP,
            theme,
            opacity,
            highlight_alpha: 0.0,
            layout,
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
    use std::f32::consts::TAU;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
        D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
        D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES1,
        D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device,
        ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle1,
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
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
        IDWriteFactory, IDWriteTextFormat, IDWriteTypography,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
        DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    };
    use windows::core::{Interface, PCWSTR, w};

    use super::{CompactScene, RenderError, RendererBackendKind, select_d3d_device_with_fallback};
    use crate::UiError;
    use crate::host_state::is_device_lost_hresult;
    use crate::compact_layout::{
        CARD_PAD_X_DIP, DipRect, IO_PILL_CORNER_RADIUS_DIP, IoPillContent, IoPillKind,
        IoPillLayout, RING_BOX_DIP, RING_SUB_LINE_GAP_DIP, RING_SUB_LINE_HEIGHT_DIP,
        RING_SUB_TOP_GAP_DIP, RING_TILE_CORNER_RADIUS_DIP, RING_TILE_PAD_TOP_DIP, RingKind,
        RingTileLayout,
    };
    use crate::theme::{Rgba, ThemePalette};

    const UI_FONT_FAMILY: PCWSTR = w!("Segoe UI Variable");
    const MONO_FONT_FAMILY: PCWSTR = w!("Cascadia Mono");
    const LOCALE_EMPTY: PCWSTR = w!("");

    struct TextResources {
        dwrite_factory: IDWriteFactory,
        tabular_typography: IDWriteTypography,
        ring_pct: IDWriteTextFormat,
        ring_label: IDWriteTextFormat,
        ring_sub: IDWriteTextFormat,
        io_label: IDWriteTextFormat,
        io_value_right: IDWriteTextFormat,
        io_value_left: IDWriteTextFormat,
        io_reason_right: IDWriteTextFormat,
        io_reason_left: IDWriteTextFormat,
        badge: IDWriteTextFormat,
        detail_btn: IDWriteTextFormat,
    }

    impl TextResources {
        fn new() -> Result<Self, UiError> {
            // SAFETY: Shared DirectWrite factory is lightweight and valid for the process lifetime.
            let dwrite_factory: IDWriteFactory =
                unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.map_err(|e| {
                    UiError::RendererInitFailed(format!("DWriteCreateFactory failed: {e}"))
                })?;

            // SAFETY: Configuring OpenType `tnum` (tabular figures) typography applied to all numeric text.
            let tabular_typography = unsafe { dwrite_factory.CreateTypography() }.map_err(|e| {
                UiError::RendererInitFailed(format!("CreateTypography failed: {e}"))
            })?;
            unsafe {
                tabular_typography
                    .AddFontFeature(DWRITE_FONT_FEATURE {
                        nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                        parameter: 1,
                    })
                    .map_err(|e| {
                        UiError::RendererInitFailed(format!("AddFontFeature(tnum) failed: {e}"))
                    })?;
            }

            Ok(Self {
                ring_pct: create_text_format(
                    &dwrite_factory,
                    MONO_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_BOLD,
                    13.0,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    true,
                )?,
                ring_label: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    10.0,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    false,
                )?,
                ring_sub: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    10.0,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    true,
                )?,
                io_label: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    11.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    false,
                )?,
                io_value_right: create_text_format(
                    &dwrite_factory,
                    MONO_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    11.0,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                    true,
                )?,
                io_value_left: create_text_format(
                    &dwrite_factory,
                    MONO_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    10.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                io_reason_right: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    10.0,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                    true,
                )?,
                io_reason_left: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    10.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                badge: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    10.0,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    false,
                )?,
                detail_btn: create_text_format(
                    &dwrite_factory,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    11.5,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    false,
                )?,
                dwrite_factory,
                tabular_typography,
            })
        }
    }

    fn create_text_format(
        factory: &IDWriteFactory,
        family: PCWSTR,
        weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
        size_dip: f32,
        alignment: DWRITE_TEXT_ALIGNMENT,
        ellipsis: bool,
    ) -> Result<IDWriteTextFormat, UiError> {
        // SAFETY: Valid font family literal and DirectWrite factory on the UI thread.
        let fmt = unsafe {
            factory.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_dip,
                LOCALE_EMPTY,
            )
        }
        .map_err(|e| UiError::RendererInitFailed(format!("CreateTextFormat failed: {e}")))?;

        unsafe {
            let _ = fmt.SetTextAlignment(alignment);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if ellipsis && let Ok(sign) = factory.CreateEllipsisTrimmingSign(&fmt) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = fmt.SetTrimming(&trimming, &sign);
            }
        }
        Ok(fmt)
    }

    /// Direct3D 11 + DXGI composition swap chain + Direct2D + DirectWrite + DirectComposition
    /// renderer bound to the **Compact View** window on the UI main thread.
    pub(crate) struct DCompRenderer {
        // Field drop order is significant: release brushes, target bitmap, DWrite, and D2D/DComp
        // resources before dropping the swap chain and D3D11 device.
        brush: ID2D1SolidColorBrush,
        round_stroke_style: ID2D1StrokeStyle1,
        text: TextResources,
        target_bitmap: Option<ID2D1Bitmap1>,
        d2d_context: ID2D1DeviceContext,
        _d2d_device: ID2D1Device,
        d2d_factory: ID2D1Factory1,
        dcomp_visual: IDCompositionVisual,
        dcomp_target: IDCompositionTarget,
        dcomp_device: IDCompositionDevice,
        swap_chain: IDXGISwapChain1,
        _d3d_device: ID3D11Device,
        backend_kind: RendererBackendKind,
        width_px: u32,
        height_px: u32,
        dpi: u32,
    }

    impl DCompRenderer {
        pub(crate) fn new(
            compact_hwnd: HWND,
            width_px: u32,
            height_px: u32,
            dpi: u32,
        ) -> Result<Self, UiError> {
            let clamped_w = width_px.max(1);
            let clamped_h = height_px.max(1);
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
                Width: clamped_w,
                Height: clamped_h,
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

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                ..Default::default()
            };
            // SAFETY: Valid stroke style properties on our D2D1 factory.
            let round_stroke_style =
                unsafe { d2d_factory.CreateStrokeStyle(&stroke_props, None) }.map_err(|e| {
                    UiError::RendererInitFailed(format!("CreateStrokeStyle failed: {e}"))
                })?;

            let initial_color = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            // SAFETY: Creating a reusable solid-color brush on the UI thread.
            let brush = unsafe { d2d_context.CreateSolidColorBrush(&initial_color, None) }
                .map_err(|e| {
                    UiError::RendererInitFailed(format!("CreateSolidColorBrush failed: {e}"))
                })?;

            let text = TextResources::new()?;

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
            let target_bitmap = create_target_bitmap(&d2d_context, &swap_chain, effective_dpi)
                .map_err(RenderError::into_ui_error)?;
            // SAFETY: `target_bitmap` was just created from `swap_chain` on `d2d_context`.
            unsafe {
                d2d_context.SetTarget(&target_bitmap);
                d2d_context.SetDpi(effective_dpi as f32, effective_dpi as f32);
            }

            log::info!(
                "desktop_ui DComp renderer initialized ({backend_kind:?}, {clamped_w}x{clamped_h}px, dpi={effective_dpi})"
            );

            Ok(Self {
                brush,
                round_stroke_style,
                text,
                target_bitmap: Some(target_bitmap),
                d2d_context,
                _d2d_device: d2d_device,
                d2d_factory,
                dcomp_visual,
                dcomp_target,
                dcomp_device,
                swap_chain,
                _d3d_device: d3d_device,
                backend_kind,
                width_px: clamped_w,
                height_px: clamped_h,
                dpi: effective_dpi,
            })
        }

        #[allow(dead_code)]
        pub(crate) fn backend_kind(&self) -> RendererBackendKind {
            self.backend_kind
        }

        /// Resizes the DXGI composition swap chain and recreates the bound Direct2D target bitmap.
        pub(crate) fn resize(
            &mut self,
            width_px: u32,
            height_px: u32,
            dpi: u32,
        ) -> Result<(), RenderError> {
            let clamped_w = width_px.max(1);
            let clamped_h = height_px.max(1);
            let effective_dpi = dpi.max(96);
            if clamped_w == self.width_px && clamped_h == self.height_px && effective_dpi == self.dpi
            {
                return Ok(());
            }

            // SAFETY: Unbind and release all backbuffer references before `ResizeBuffers`.
            unsafe {
                self.d2d_context.SetTarget(None);
            }
            self.target_bitmap = None;

            // SAFETY: No outstanding references to swap-chain buffers remain.
            unsafe {
                self.swap_chain
                    .ResizeBuffers(
                        0,
                        clamped_w,
                        clamped_h,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                    .map_err(|e| classify_render_error("IDXGISwapChain1::ResizeBuffers", e))?;
            }

            let target_bitmap =
                create_target_bitmap(&self.d2d_context, &self.swap_chain, effective_dpi)?;
            // SAFETY: Binding newly created target bitmap matching the resized swap chain.
            unsafe {
                self.d2d_context.SetTarget(&target_bitmap);
                self.d2d_context
                    .SetDpi(effective_dpi as f32, effective_dpi as f32);
            }

            self.target_bitmap = Some(target_bitmap);
            self.width_px = clamped_w;
            self.height_px = clamped_h;
            self.dpi = effective_dpi;
            Ok(())
        }

        pub(crate) fn render(&mut self, scene: &CompactScene) -> Result<(), RenderError> {
            let palette = ThemePalette::for_theme_and_opacity(scene.theme, scene.opacity);

            // SAFETY: All D2D1/DWrite/DXGI/DComp resources live on this UI thread and target bitmap is bound.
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

                self.draw_card_backdrop(scene, &palette);
                for ring in &scene.layout.rings {
                    self.draw_ring_tile(ring, &palette);
                }
                for pill in &scene.layout.io_pills {
                    self.draw_io_pill(pill, &palette);
                }
                self.draw_footer(scene, &palette);

                self.d2d_context
                    .EndDraw(None, None)
                    .map_err(|e| classify_render_error("ID2D1DeviceContext::EndDraw", e))?;

                self.swap_chain
                    .Present(0, DXGI_PRESENT(0))
                    .ok()
                    .map_err(|e| classify_render_error("IDXGISwapChain1::Present", e))?;

                self.dcomp_device
                    .Commit()
                    .map_err(|e| classify_render_error("IDCompositionDevice::Commit", e))?;
            }

            Ok(())
        }

        unsafe fn set_brush(&self, color: Rgba) {
            let d2d = color.to_d2d();
            unsafe {
                self.brush.SetColor(&d2d);
            }
        }

        unsafe fn draw_card_backdrop(&self, scene: &CompactScene, palette: &ThemePalette) {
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

            unsafe {
                // Opacity preset applies strictly to the card background fill.
                self.set_brush(palette.card_background(scene.opacity));
                self.d2d_context
                    .FillRoundedRectangle(&rounded_rect, &self.brush);

                self.set_brush(palette.card_border);
                self.d2d_context.DrawRoundedRectangle(
                    &rounded_rect,
                    &self.brush,
                    scene.border_width_dip,
                    None,
                );

                if scene.highlight_alpha > 0.01 {
                    let alpha = scene.highlight_alpha.clamp(0.0, 1.0);
                    let highlight_stroke = 2.0_f32;
                    let highlight_inset = highlight_stroke * 0.5;
                    let highlight_rect = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: highlight_inset,
                            top: highlight_inset,
                            right: (scene.width_dip - highlight_inset).max(highlight_inset),
                            bottom: (scene.height_dip - highlight_inset).max(highlight_inset),
                        },
                        radiusX: (scene.corner_radius_dip - 0.5).max(1.0),
                        radiusY: (scene.corner_radius_dip - 0.5).max(1.0),
                    };
                    self.set_brush(palette.accent_primary.with_alpha(alpha));
                    self.d2d_context.DrawRoundedRectangle(
                        &highlight_rect,
                        &self.brush,
                        highlight_stroke,
                        None,
                    );
                }
            }
        }

        unsafe fn draw_ring_tile(&self, tile: &RingTileLayout, palette: &ThemePalette) {
            let tile_rr = rounded_rect(tile.tile_rect, RING_TILE_CORNER_RADIUS_DIP, 0.5);
            unsafe {
                self.set_brush(palette.subtle_surface);
                self.d2d_context.FillRoundedRectangle(&tile_rr, &self.brush);
                self.set_brush(palette.card_divider);
                self.d2d_context
                    .DrawRoundedRectangle(&tile_rr, &self.brush, 1.0, None);

                let ellipse = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: tile.ring_center_x,
                        y: tile.ring_center_y,
                    },
                    radiusX: tile.ring_radius,
                    radiusY: tile.ring_radius,
                };
                self.set_brush(palette.ring_track);
                self.d2d_context
                    .DrawEllipse(&ellipse, &self.brush, tile.ring_stroke_width, None);

                if let Some(progress) = tile.progress
                    && progress > 0.0
                {
                    let accent = match tile.kind {
                        RingKind::Cpu => palette.accent_cpu,
                        RingKind::Memory => palette.accent_memory,
                        RingKind::Gpu => palette.accent_gpu,
                    };
                    self.set_brush(accent);
                    if progress >= 0.9999 {
                        self.d2d_context.DrawEllipse(
                            &ellipse,
                            &self.brush,
                            tile.ring_stroke_width,
                            None,
                        );
                    } else {
                        self.draw_ring_arc(
                            tile.ring_center_x,
                            tile.ring_center_y,
                            tile.ring_radius,
                            tile.ring_stroke_width,
                            progress,
                        );
                    }
                }

                // Ring center primary value (`42%` or `—`) with tabular figures.
                let inner_w = tile.ring_radius * 2.0 - tile.ring_stroke_width;
                let pct_rect = DipRect::new(
                    tile.ring_center_x - inner_w * 0.5,
                    tile.ring_center_y - 14.0,
                    inner_w,
                    16.0,
                );
                self.draw_text(
                    &tile.primary_text,
                    &self.text.ring_pct,
                    pct_rect,
                    palette.text_primary,
                    true,
                );

                // Ring center category label (`CPU` / `内存` / `GPU`).
                let lbl_rect = DipRect::new(
                    tile.ring_center_x - inner_w * 0.5,
                    tile.ring_center_y + 1.0,
                    inner_w,
                    13.0,
                );
                self.draw_text(
                    tile.label,
                    &self.text.ring_label,
                    lbl_rect,
                    palette.text_secondary,
                    false,
                );

                // Optional sub-lines (GHz, memory GB, VRAM, temp, or localized reason).
                let sub_color = if tile.is_degraded {
                    palette.text_secondary
                } else {
                    palette.text_muted
                };
                let mut sub_y = tile.tile_rect.y
                    + RING_TILE_PAD_TOP_DIP
                    + RING_BOX_DIP
                    + RING_SUB_TOP_GAP_DIP;
                let sub_x = tile.tile_rect.x + 3.0;
                let sub_w = (tile.tile_rect.width - 6.0).max(1.0);
                for line in &tile.sub_lines {
                    self.draw_text(
                        line,
                        &self.text.ring_sub,
                        DipRect::new(sub_x, sub_y, sub_w, RING_SUB_LINE_HEIGHT_DIP),
                        sub_color,
                        !tile.is_degraded,
                    );
                    sub_y += RING_SUB_LINE_HEIGHT_DIP + RING_SUB_LINE_GAP_DIP;
                }
            }
        }

        unsafe fn draw_ring_arc(
            &self,
            cx: f32,
            cy: f32,
            radius: f32,
            stroke_width: f32,
            progress: f32,
        ) {
            let Ok(geometry) = (unsafe { self.d2d_factory.CreatePathGeometry() }) else {
                return;
            };
            let Ok(sink) = (unsafe { geometry.Open() }) else {
                return;
            };

            let angle = progress.clamp(0.0, 0.9999) * TAU;
            let start = D2D_POINT_2F {
                x: cx,
                y: cy - radius,
            };
            let end = D2D_POINT_2F {
                x: cx + radius * angle.sin(),
                y: cy - radius * angle.cos(),
            };
            let arc = D2D1_ARC_SEGMENT {
                point: end,
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if progress > 0.5 {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            };

            unsafe {
                sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&arc);
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                if sink.Close().is_ok() {
                    self.d2d_context.DrawGeometry(
                        &geometry,
                        &self.brush,
                        stroke_width,
                        &self.round_stroke_style,
                    );
                }
            }
        }

        unsafe fn draw_io_pill(&self, pill: &IoPillLayout, palette: &ThemePalette) {
            let pill_rr = rounded_rect(pill.rect, IO_PILL_CORNER_RADIUS_DIP, 0.5);
            let accent = match pill.kind {
                IoPillKind::Disk => palette.accent_disk,
                IoPillKind::Network => palette.accent_network,
            };

            unsafe {
                self.set_brush(palette.subtle_surface);
                self.d2d_context.FillRoundedRectangle(&pill_rr, &self.brush);
                self.set_brush(palette.card_divider);
                self.d2d_context
                    .DrawRoundedRectangle(&pill_rr, &self.brush, 1.0, None);

                if pill.is_full_width {
                    let mid_y = pill.rect.y + pill.rect.height * 0.5;
                    let dot = D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: pill.rect.x + 12.0,
                            y: mid_y,
                        },
                        radiusX: 3.0,
                        radiusY: 3.0,
                    };
                    self.set_brush(accent);
                    self.d2d_context.FillEllipse(&dot, &self.brush);

                    self.draw_text(
                        pill.label,
                        &self.text.io_label,
                        DipRect::new(pill.rect.x + 20.0, pill.rect.y, 44.0, pill.rect.height),
                        palette.text_secondary,
                        false,
                    );

                    let val_x = pill.rect.x + 64.0;
                    let val_w = (pill.rect.right() - 9.0 - val_x).max(1.0);
                    match &pill.content {
                        IoPillContent::Rates {
                            first_prefix,
                            first_value,
                            second_prefix,
                            second_value,
                        } => {
                            let combined = format!(
                                "{first_prefix} {first_value} · {second_prefix} {second_value}"
                            );
                            self.draw_text(
                                &combined,
                                &self.text.io_value_right,
                                DipRect::new(val_x, pill.rect.y, val_w, pill.rect.height),
                                palette.text_primary,
                                true,
                            );
                        }
                        IoPillContent::Unavailable { primary, reason } => match reason {
                            Some(reason_text) => {
                                self.draw_text(
                                    primary,
                                    &self.text.io_value_right,
                                    DipRect::new(val_x, pill.rect.y + 5.0, val_w, 16.0),
                                    palette.text_primary,
                                    true,
                                );
                                self.draw_text(
                                    reason_text,
                                    &self.text.io_reason_right,
                                    DipRect::new(val_x, pill.rect.y + 22.0, val_w, 14.0),
                                    palette.text_muted,
                                    false,
                                );
                            }
                            None => {
                                self.draw_text(
                                    primary,
                                    &self.text.io_value_right,
                                    DipRect::new(val_x, pill.rect.y, val_w, pill.rect.height),
                                    palette.text_primary,
                                    true,
                                );
                            }
                        },
                    }
                } else {
                    // Side-by-side 2-column pill: header row + up to 2 stacked rows.
                    let pad_x = 9.0;
                    let header_y = pill.rect.y + 6.0;
                    let dot = D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: pill.rect.x + pad_x + 3.0,
                            y: header_y + 7.5,
                        },
                        radiusX: 3.0,
                        radiusY: 3.0,
                    };
                    self.set_brush(accent);
                    self.d2d_context.FillEllipse(&dot, &self.brush);

                    self.draw_text(
                        pill.label,
                        &self.text.io_label,
                        DipRect::new(
                            pill.rect.x + pad_x + 11.0,
                            header_y,
                            pill.rect.width - pad_x * 2.0 - 11.0,
                            15.0,
                        ),
                        palette.text_secondary,
                        false,
                    );

                    let body_x = pill.rect.x + pad_x;
                    let body_w = (pill.rect.width - pad_x * 2.0).max(1.0);
                    let row1_y = header_y + 19.0;
                    let row2_y = row1_y + 16.0;

                    match &pill.content {
                        IoPillContent::Rates {
                            first_prefix,
                            first_value,
                            second_prefix,
                            second_value,
                        } => {
                            let line1 = format!("{first_prefix} {first_value}");
                            let line2 = format!("{second_prefix} {second_value}");
                            self.draw_text(
                                &line1,
                                &self.text.io_value_left,
                                DipRect::new(body_x, row1_y, body_w, 14.0),
                                palette.text_primary,
                                true,
                            );
                            self.draw_text(
                                &line2,
                                &self.text.io_value_left,
                                DipRect::new(body_x, row2_y, body_w, 14.0),
                                palette.text_primary,
                                true,
                            );
                        }
                        IoPillContent::Unavailable { primary, reason } => {
                            self.draw_text(
                                primary,
                                &self.text.io_value_left,
                                DipRect::new(body_x, row1_y, body_w, 14.0),
                                palette.text_primary,
                                true,
                            );
                            if let Some(reason_text) = reason {
                                self.draw_text(
                                    reason_text,
                                    &self.text.io_reason_left,
                                    DipRect::new(body_x, row2_y, body_w, 14.0),
                                    palette.text_muted,
                                    false,
                                );
                            }
                        }
                    }
                }
            }
        }

        unsafe fn draw_footer(&self, scene: &CompactScene, palette: &ThemePalette) {
            let footer = &scene.layout.footer;
            unsafe {
                if let Some(div_y) = footer.divider_y {
                    self.set_brush(palette.card_divider);
                    self.d2d_context.DrawLine(
                        D2D_POINT_2F {
                            x: CARD_PAD_X_DIP,
                            y: div_y + 0.5,
                        },
                        D2D_POINT_2F {
                            x: scene.width_dip - CARD_PAD_X_DIP,
                            y: div_y + 0.5,
                        },
                        &self.brush,
                        1.0,
                        None,
                    );
                }

                for badge in &footer.badges {
                    let rr = rounded_rect(badge.rect, 4.0, 0.5);
                    let (text_color, border_color) = if badge.is_warning {
                        (palette.warn_amber, palette.warn_amber_border)
                    } else {
                        (palette.text_secondary, palette.card_border)
                    };
                    self.set_brush(palette.subtle_surface);
                    self.d2d_context.FillRoundedRectangle(&rr, &self.brush);
                    self.set_brush(border_color);
                    self.d2d_context
                        .DrawRoundedRectangle(&rr, &self.brush, 1.0, None);
                    self.draw_text(badge.label, &self.text.badge, badge.rect, text_color, false);
                }

                let btn = &footer.detail_button;
                if btn.rect.width > 0.0 && btn.rect.height > 0.0 {
                    let btn_rr = rounded_rect(btn.rect, 6.0, 0.5);
                    self.set_brush(palette.subtle_surface);
                    self.d2d_context.FillRoundedRectangle(&btn_rr, &self.brush);
                    self.set_brush(palette.card_border);
                    self.d2d_context
                        .DrawRoundedRectangle(&btn_rr, &self.brush, 1.0, None);
                    self.draw_text(
                        btn.label,
                        &self.text.detail_btn,
                        btn.rect,
                        palette.text_primary,
                        false,
                    );
                }
            }
        }

        unsafe fn draw_text(
            &self,
            text: &str,
            format: &IDWriteTextFormat,
            rect: DipRect,
            color: Rgba,
            tabular: bool,
        ) {
            if text.is_empty() || rect.width <= 0.0 || rect.height <= 0.0 {
                return;
            }
            let wide: Vec<u16> = text.encode_utf16().collect();
            let Ok(layout) = (unsafe {
                self.text
                    .dwrite_factory
                    .CreateTextLayout(&wide, format, rect.width, rect.height)
            }) else {
                return;
            };

            if tabular {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: wide.len() as u32,
                };
                unsafe {
                    let _ = layout.SetTypography(&self.text.tabular_typography, range);
                }
            }

            unsafe {
                self.set_brush(color);
                self.d2d_context.DrawTextLayout(
                    D2D_POINT_2F {
                        x: rect.x,
                        y: rect.y,
                    },
                    &layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }

    fn rounded_rect(rect: DipRect, radius: f32, stroke_inset: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.x + stroke_inset,
                top: rect.y + stroke_inset,
                right: (rect.right() - stroke_inset).max(rect.x + stroke_inset),
                bottom: (rect.bottom() - stroke_inset).max(rect.y + stroke_inset),
            },
            radiusX: radius,
            radiusY: radius,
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

    fn classify_render_error(op: &str, err: windows::core::Error) -> RenderError {
        let msg = format!("{op} failed: {err}");
        if is_device_lost_hresult(err.code().0) {
            RenderError::DeviceLost(msg)
        } else {
            RenderError::Fatal(UiError::RendererInitFailed(msg))
        }
    }

    fn create_target_bitmap(
        d2d_context: &ID2D1DeviceContext,
        swap_chain: &IDXGISwapChain1,
        dpi: u32,
    ) -> Result<ID2D1Bitmap1, RenderError> {
        // SAFETY: Backbuffer 0 is an IDXGISurface on our BGRA premultiplied swap chain.
        let surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0) }
            .map_err(|e| classify_render_error("IDXGISwapChain1::GetBuffer(0)", e))?;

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
        unsafe { d2d_context.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }
            .map_err(|e| classify_render_error("CreateBitmapFromDxgiSurface", e))
    }
}
