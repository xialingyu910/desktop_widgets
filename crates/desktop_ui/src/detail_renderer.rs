use contracts::{HardwareInventory, InventoryState};

use crate::compact_layout::DipRect;
pub use crate::detail_layout::{
    DetailHitZone, DetailLayout, DetailWindowHitTest, compute_detail_layout_with_scroll,
    detail_hit_test,
};
use crate::detail_model::{DetailCategory, DetailViewModel};
use crate::theme::ResolvedTheme;
use crate::window::{
    DETAIL_HEADER_HEIGHT_DIP, DETAIL_WINDOW_BORDER_WIDTH_DIP, DETAIL_WINDOW_CORNER_RADIUS_DIP,
    DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_TITLE, DETAIL_WINDOW_WIDTH_DIP,
    detail_close_button_rect,
};

/// Pure render description for a single **Detail View** frame.
///
/// **Detail View** always renders as an opaque rounded card matching `theme` and ignores
/// `OpacityPreset`.
#[derive(Clone, Debug, PartialEq)]
pub struct DetailScene {
    pub width_dip: f32,
    pub height_dip: f32,
    pub corner_radius_dip: f32,
    pub border_width_dip: f32,
    pub header_height_dip: f32,
    pub title: String,
    pub close_button_rect: DipRect,
    pub theme: ResolvedTheme,
    pub selected_category: DetailCategory,
    pub layout: Box<DetailLayout>,
}

impl DetailScene {
    /// Creates a default **Detail View** scene selecting [`DetailCategory::Cpu`] with
    /// [`InventoryState::Loading`] (initial loading placeholder).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn new(theme: ResolvedTheme) -> Self {
        Self::from_state(theme, &InventoryState::Loading, None, DetailCategory::Cpu)
    }

    /// Builds a **Detail View** scene from an [`InventoryState`], the previously retained
    /// **Displayed Inventory** (if any), and active [`DetailCategory`] at scroll offset `0.0`.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn from_state(
        theme: ResolvedTheme,
        state: &InventoryState,
        previous_displayed: Option<&HardwareInventory>,
        selected_category: DetailCategory,
    ) -> Self {
        Self::from_state_with_scroll(theme, state, previous_displayed, selected_category, 0.0)
    }

    /// Builds a **Detail View** scene from an [`InventoryState`], the previously retained
    /// **Displayed Inventory** (if any), active [`DetailCategory`], and requested
    /// `scroll_offset_dip` (clamped into `0.0..=max_scroll_dip`).
    pub fn from_state_with_scroll(
        theme: ResolvedTheme,
        state: &InventoryState,
        previous_displayed: Option<&HardwareInventory>,
        selected_category: DetailCategory,
        scroll_offset_dip: f32,
    ) -> Self {
        let model = DetailViewModel::from_state(state, previous_displayed);
        Self::from_view_model_with_scroll(theme, &model, selected_category, scroll_offset_dip)
    }

    /// Builds a **Detail View** scene from an [`InventoryState`] (with no prior **Displayed
    /// Inventory**) and active [`DetailCategory`].
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn from_inventory_state(
        theme: ResolvedTheme,
        state: &InventoryState,
        selected_category: DetailCategory,
    ) -> Self {
        Self::from_state(theme, state, None, selected_category)
    }

    /// Builds a **Detail View** scene from a precomputed [`DetailViewModel`] and active
    /// [`DetailCategory`] at scroll offset `0.0`.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn from_view_model(
        theme: ResolvedTheme,
        model: &DetailViewModel,
        selected_category: DetailCategory,
    ) -> Self {
        Self::from_view_model_with_scroll(theme, model, selected_category, 0.0)
    }

    /// Builds a **Detail View** scene from a precomputed [`DetailViewModel`], active
    /// [`DetailCategory`], and requested `scroll_offset_dip` (clamped into `0.0..=max_scroll_dip`).
    pub fn from_view_model_with_scroll(
        theme: ResolvedTheme,
        model: &DetailViewModel,
        selected_category: DetailCategory,
        scroll_offset_dip: f32,
    ) -> Self {
        let layout = Box::new(compute_detail_layout_with_scroll(
            model,
            selected_category,
            scroll_offset_dip,
        ));
        Self {
            width_dip: DETAIL_WINDOW_WIDTH_DIP,
            height_dip: DETAIL_WINDOW_HEIGHT_DIP,
            corner_radius_dip: DETAIL_WINDOW_CORNER_RADIUS_DIP,
            border_width_dip: DETAIL_WINDOW_BORDER_WIDTH_DIP,
            header_height_dip: DETAIL_HEADER_HEIGHT_DIP,
            title: DETAIL_WINDOW_TITLE.to_owned(),
            close_button_rect: detail_close_button_rect(),
            theme,
            selected_category,
            layout,
        }
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F, D2D1_COLOR_F};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ROUNDED_RECT,
        ID2D1Bitmap1, ID2D1DeviceContext, ID2D1SolidColorBrush,
    };
    use windows::Win32::Graphics::DirectComposition::{IDCompositionTarget, IDCompositionVisual};
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_WRAP, IDWriteTextFormat,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, DXGI_SWAP_CHAIN_FLAG, IDXGISwapChain1};

    use super::DetailScene;
    use crate::UiError;
    use crate::compact_layout::DipRect;
    use crate::detail_layout::{
        DETAIL_HEADER_BUTTON_CORNER_RADIUS_DIP, DETAIL_NAV_ITEM_CORNER_RADIUS_DIP,
        DETAIL_SCROLLBAR_CORNER_RADIUS_DIP, DETAIL_STATUS_BADGE_CORNER_RADIUS_DIP,
        DETAIL_VOLUME_BAR_CORNER_RADIUS_DIP, DetailActionButtonLayout, DetailLayoutItem,
        DetailStatePlaceholderKind,
    };
    use crate::detail_model::{DetailBannerTone, DetailStatusTone, VolumeBarTone};
    use crate::renderer::RenderError;
    use crate::renderer::win32::{
        SharedGpuDevices, UI_FONT_FAMILY, classify_render_error, create_target_bitmap,
        create_text_format, rounded_rect,
    };
    use crate::theme::{ResolvedTheme, Rgba, ThemePalette};

    const CLOSE_BTN_CORNER_RADIUS_DIP: f32 = 6.0;
    const CLOSE_GLYPH_HALF_SIZE_DIP: f32 = 4.5;
    const CLOSE_GLYPH_STROKE_WIDTH_DIP: f32 = 1.5;

    fn rect_to_d2d(r: DipRect) -> D2D_RECT_F {
        D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.right(),
            bottom: r.bottom(),
        }
    }

    fn offset_rect_y(r: DipRect, dy: f32) -> DipRect {
        DipRect::new(r.x, r.y + dy, r.width, r.height)
    }

    const fn danger_red(theme: ResolvedTheme) -> Rgba {
        match theme {
            ResolvedTheme::Dark => Rgba::from_rgb_u8(0xEF, 0x44, 0x44),
            ResolvedTheme::Light => Rgba::from_rgb_u8(0xDC, 0x26, 0x26),
        }
    }

    struct DetailTextFormats {
        title: IDWriteTextFormat,
        badge: IDWriteTextFormat,
        action_button: IDWriteTextFormat,
        banner: IDWriteTextFormat,
        nav: IDWriteTextFormat,
        nav_selected: IDWriteTextFormat,
        category_title: IDWriteTextFormat,
        section_header: IDWriteTextFormat,
        kv_key: IDWriteTextFormat,
        kv_value: IDWriteTextFormat,
        volume_title: IDWriteTextFormat,
        volume_label: IDWriteTextFormat,
        empty: IDWriteTextFormat,
        error_title: IDWriteTextFormat,
        error_detail: IDWriteTextFormat,
        footer: IDWriteTextFormat,
    }

    impl DetailTextFormats {
        fn new(devices: &SharedGpuDevices) -> Result<Self, UiError> {
            let f = devices.dwrite_factory();
            let error_detail = create_text_format(
                f,
                UI_FONT_FAMILY,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                false,
            )?;
            // SAFETY: Configuring wrapping/alignment on a newly created DirectWrite text format.
            unsafe {
                let _ = error_detail.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
                let _ = error_detail.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            }
            Ok(Self {
                title: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    14.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                badge: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    11.0,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    true,
                )?,
                action_button: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    11.5,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    true,
                )?,
                banner: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    11.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                nav: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    12.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                nav_selected: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    12.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                category_title: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    13.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                section_header: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    11.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                kv_key: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    12.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                kv_value: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    12.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                volume_title: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    12.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                volume_label: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    11.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
                empty: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    13.0,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    true,
                )?,
                error_title: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    13.5,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                    true,
                )?,
                error_detail,
                footer: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    11.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                    true,
                )?,
            })
        }
    }

    /// Per-window Direct2D + DirectComposition renderer bound to the **Detail View** window.
    ///
    /// Owns strictly per-window GPU resources (swap chain, DComp target/visual, D2D device
    /// context, target bitmap, brush, and text formats); shared GPU devices live in host-owned
    /// [`SharedGpuDevices`] (see ADR-0002).
    pub(crate) struct DetailRenderer {
        // Drop order is significant: release brush, text formats, target bitmap, D2D context,
        // and DComp visual/target before dropping the swap chain.
        brush: ID2D1SolidColorBrush,
        texts: DetailTextFormats,
        target_bitmap: Option<ID2D1Bitmap1>,
        d2d_context: ID2D1DeviceContext,
        dcomp_visual: IDCompositionVisual,
        dcomp_target: IDCompositionTarget,
        swap_chain: IDXGISwapChain1,
        width_px: u32,
        height_px: u32,
        dpi: u32,
    }

    impl DetailRenderer {
        pub(crate) fn new(
            devices: &SharedGpuDevices,
            detail_hwnd: HWND,
            width_px: u32,
            height_px: u32,
            dpi: u32,
        ) -> Result<Self, RenderError> {
            let clamped_w = width_px.max(1);
            let clamped_h = height_px.max(1);
            let effective_dpi = dpi.max(96);

            let swap_chain = devices.create_swap_chain_for_composition(clamped_w, clamped_h)?;
            let d2d_context = devices.create_d2d_context()?;

            let initial_color = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            // SAFETY: Creating a reusable solid-color brush on the UI thread.
            let brush = unsafe { d2d_context.CreateSolidColorBrush(&initial_color, None) }
                .map_err(|e| classify_render_error("DetailRenderer CreateSolidColorBrush", e))?;

            let texts = DetailTextFormats::new(devices).map_err(RenderError::Fatal)?;

            let target_bitmap = create_target_bitmap(&d2d_context, &swap_chain, effective_dpi)?;
            // SAFETY: `target_bitmap` was created from `swap_chain` on `d2d_context`.
            unsafe {
                d2d_context.SetTarget(&target_bitmap);
                d2d_context.SetDpi(effective_dpi as f32, effective_dpi as f32);
            }

            let (dcomp_target, dcomp_visual) =
                devices.create_dcomp_target_and_visual(detail_hwnd, &swap_chain)?;

            log::debug!(
                "desktop_ui detail renderer initialized ({clamped_w}x{clamped_h}px, dpi={effective_dpi})"
            );

            Ok(Self {
                brush,
                texts,
                target_bitmap: Some(target_bitmap),
                d2d_context,
                dcomp_visual,
                dcomp_target,
                swap_chain,
                width_px: clamped_w,
                height_px: clamped_h,
                dpi: effective_dpi,
            })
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
            if clamped_w == self.width_px
                && clamped_h == self.height_px
                && effective_dpi == self.dpi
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
                    .map_err(|e| {
                        classify_render_error("Detail IDXGISwapChain1::ResizeBuffers", e)
                    })?;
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

        pub(crate) fn render(
            &mut self,
            devices: &SharedGpuDevices,
            scene: &DetailScene,
        ) -> Result<(), RenderError> {
            // Detail View always renders opaque card surface and ignores OpacityPreset.
            let palette = ThemePalette::for_theme(scene.theme);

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

                self.draw_opaque_card(scene, &palette);
                self.draw_header(scene, &palette);
                self.draw_banners(scene, &palette);
                self.draw_nav_rail(scene, &palette);
                self.draw_content_pane(scene, &palette);
                self.draw_footer(scene, &palette);

                self.d2d_context
                    .EndDraw(None, None)
                    .map_err(|e| classify_render_error("Detail ID2D1DeviceContext::EndDraw", e))?;

                self.swap_chain
                    .Present(0, DXGI_PRESENT(0))
                    .ok()
                    .map_err(|e| classify_render_error("Detail IDXGISwapChain1::Present", e))?;
            }

            devices.commit_dcomp()?;
            Ok(())
        }

        unsafe fn set_brush(&self, color: Rgba) {
            let d2d = color.to_d2d();
            unsafe {
                self.brush.SetColor(&d2d);
            }
        }

        unsafe fn draw_text_line(
            &self,
            text: &str,
            format: &IDWriteTextFormat,
            rect: DipRect,
            color: Rgba,
        ) {
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return;
            }
            let wide: Vec<u16> = text.encode_utf16().collect();
            let d2d_rect = rect_to_d2d(rect);
            unsafe {
                self.set_brush(color);
                self.d2d_context.DrawText(
                    &wide,
                    format,
                    &d2d_rect,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }

        unsafe fn draw_opaque_card(&self, scene: &DetailScene, palette: &ThemePalette) {
            let inset = scene.border_width_dip * 0.5;
            let card_rr = D2D1_ROUNDED_RECT {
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
                self.set_brush(palette.card_rgb.with_alpha(1.0));
                self.d2d_context.FillRoundedRectangle(&card_rr, &self.brush);

                self.set_brush(palette.card_border);
                self.d2d_context.DrawRoundedRectangle(
                    &card_rr,
                    &self.brush,
                    scene.border_width_dip,
                    None,
                );
            }
        }

        unsafe fn draw_action_button(
            &self,
            button: &DetailActionButtonLayout,
            palette: &ThemePalette,
        ) {
            let rr = rounded_rect(button.rect, DETAIL_HEADER_BUTTON_CORNER_RADIUS_DIP, 0.5);
            let (fill, border, text_color) = if button.enabled {
                (
                    palette.subtle_surface,
                    palette.card_border,
                    palette.text_primary,
                )
            } else {
                (
                    palette
                        .subtle_surface
                        .with_alpha(palette.subtle_surface.a * 0.45),
                    palette.card_divider,
                    palette.text_muted,
                )
            };
            unsafe {
                self.set_brush(fill);
                self.d2d_context.FillRoundedRectangle(&rr, &self.brush);
                self.set_brush(border);
                self.d2d_context
                    .DrawRoundedRectangle(&rr, &self.brush, 1.0, None);
                self.draw_text_line(
                    button.label,
                    &self.texts.action_button,
                    button.rect,
                    text_color,
                );
            }
        }

        unsafe fn draw_header(&self, scene: &DetailScene, palette: &ThemePalette) {
            let divider_y = scene.header_height_dip;
            unsafe {
                // Header bottom divider.
                self.set_brush(palette.card_divider);
                self.d2d_context.DrawLine(
                    D2D_POINT_2F {
                        x: scene.border_width_dip,
                        y: divider_y,
                    },
                    D2D_POINT_2F {
                        x: (scene.width_dip - scene.border_width_dip).max(scene.border_width_dip),
                        y: divider_y,
                    },
                    &self.brush,
                    1.0,
                    None,
                );

                // Header title text.
                self.draw_text_line(
                    &scene.title,
                    &self.texts.title,
                    scene.layout.header_title_rect,
                    palette.text_primary,
                );

                // Header status badge pill (status label only, never timestamps).
                let badge = &scene.layout.status_badge;
                let danger = danger_red(scene.theme);
                let (badge_bg, badge_border, badge_text) = match badge.tone {
                    DetailStatusTone::Neutral => (
                        palette.subtle_surface,
                        palette.card_border,
                        palette.text_secondary,
                    ),
                    DetailStatusTone::Accent => (
                        palette.accent_primary.with_alpha(0.16),
                        palette.accent_primary.with_alpha(0.45),
                        palette.accent_primary,
                    ),
                    DetailStatusTone::Warning => (
                        palette.warn_amber.with_alpha(0.16),
                        palette.warn_amber_border,
                        palette.warn_amber,
                    ),
                    DetailStatusTone::Danger => {
                        (danger.with_alpha(0.16), danger.with_alpha(0.45), danger)
                    }
                };
                let badge_rr = rounded_rect(badge.rect, DETAIL_STATUS_BADGE_CORNER_RADIUS_DIP, 0.5);
                self.set_brush(badge_bg);
                self.d2d_context
                    .FillRoundedRectangle(&badge_rr, &self.brush);
                self.set_brush(badge_border);
                self.d2d_context
                    .DrawRoundedRectangle(&badge_rr, &self.brush, 1.0, None);
                self.draw_text_line(badge.label, &self.texts.badge, badge.rect, badge_text);

                // Copy summary and Refresh action buttons.
                self.draw_action_button(&scene.layout.copy_button, palette);
                self.draw_action_button(&scene.layout.refresh_button, palette);

                // Close button (×) surface + crisp vector glyph.
                let btn_rr =
                    rounded_rect(scene.close_button_rect, CLOSE_BTN_CORNER_RADIUS_DIP, 0.5);
                self.set_brush(palette.subtle_surface);
                self.d2d_context.FillRoundedRectangle(&btn_rr, &self.brush);

                let cx = scene.close_button_rect.x + scene.close_button_rect.width * 0.5;
                let cy = scene.close_button_rect.y + scene.close_button_rect.height * 0.5;
                let d = CLOSE_GLYPH_HALF_SIZE_DIP;
                self.set_brush(palette.text_primary);
                self.d2d_context.DrawLine(
                    D2D_POINT_2F {
                        x: cx - d,
                        y: cy - d,
                    },
                    D2D_POINT_2F {
                        x: cx + d,
                        y: cy + d,
                    },
                    &self.brush,
                    CLOSE_GLYPH_STROKE_WIDTH_DIP,
                    None,
                );
                self.d2d_context.DrawLine(
                    D2D_POINT_2F {
                        x: cx + d,
                        y: cy - d,
                    },
                    D2D_POINT_2F {
                        x: cx - d,
                        y: cy + d,
                    },
                    &self.brush,
                    CLOSE_GLYPH_STROKE_WIDTH_DIP,
                    None,
                );
            }
        }

        unsafe fn draw_banners(&self, scene: &DetailScene, palette: &ThemePalette) {
            let danger = danger_red(scene.theme);
            let inset_x = scene.border_width_dip;
            for banner in &scene.layout.banners {
                let (bg, border, accent, text_color) = match banner.tone {
                    DetailBannerTone::Warning => (
                        palette.warn_amber.with_alpha(0.14),
                        palette.warn_amber_border,
                        palette.warn_amber,
                        palette.warn_amber,
                    ),
                    DetailBannerTone::Danger => (
                        danger.with_alpha(0.14),
                        danger.with_alpha(0.35),
                        danger,
                        danger,
                    ),
                };
                let fill_rect = D2D_RECT_F {
                    left: inset_x,
                    top: banner.rect.y,
                    right: (banner.rect.right() - inset_x).max(inset_x),
                    bottom: banner.rect.bottom(),
                };
                let accent_bar = D2D_RECT_F {
                    left: inset_x,
                    top: banner.rect.y,
                    right: inset_x + 3.0,
                    bottom: banner.rect.bottom(),
                };
                unsafe {
                    self.set_brush(bg);
                    self.d2d_context.FillRectangle(&fill_rect, &self.brush);

                    self.set_brush(accent);
                    self.d2d_context.FillRectangle(&accent_bar, &self.brush);

                    self.set_brush(border);
                    self.d2d_context.DrawLine(
                        D2D_POINT_2F {
                            x: inset_x,
                            y: banner.rect.bottom(),
                        },
                        D2D_POINT_2F {
                            x: (banner.rect.right() - inset_x).max(inset_x),
                            y: banner.rect.bottom(),
                        },
                        &self.brush,
                        1.0,
                        None,
                    );

                    self.draw_text_line(
                        &banner.text,
                        &self.texts.banner,
                        banner.text_rect,
                        text_color,
                    );
                }
            }
        }

        unsafe fn draw_footer(&self, scene: &DetailScene, palette: &ThemePalette) {
            let footer = &scene.layout.footer;
            let inset_x = scene.border_width_dip;
            unsafe {
                self.set_brush(palette.card_divider);
                self.d2d_context.DrawLine(
                    D2D_POINT_2F {
                        x: inset_x,
                        y: footer.rect.y,
                    },
                    D2D_POINT_2F {
                        x: (scene.width_dip - inset_x).max(inset_x),
                        y: footer.rect.y,
                    },
                    &self.brush,
                    1.0,
                    None,
                );
                self.draw_text_line(
                    footer.text,
                    &self.texts.footer,
                    footer.text_rect,
                    palette.text_muted,
                );
            }
        }

        unsafe fn draw_nav_rail(&self, scene: &DetailScene, palette: &ThemePalette) {
            let nav_rail = scene.layout.nav_rail_rect;
            unsafe {
                // Vertical divider separating left nav rail and right detail pane.
                self.set_brush(palette.card_divider);
                self.d2d_context.DrawLine(
                    D2D_POINT_2F {
                        x: nav_rail.right(),
                        y: nav_rail.y,
                    },
                    D2D_POINT_2F {
                        x: nav_rail.right(),
                        y: nav_rail.bottom(),
                    },
                    &self.brush,
                    1.0,
                    None,
                );

                for item in &scene.layout.nav_items {
                    if item.selected {
                        let bg_rr = rounded_rect(item.rect, DETAIL_NAV_ITEM_CORNER_RADIUS_DIP, 0.0);
                        self.set_brush(palette.hover_surface);
                        self.d2d_context.FillRoundedRectangle(&bg_rr, &self.brush);

                        let ind_rr = rounded_rect(item.indicator_rect, 1.5, 0.0);
                        self.set_brush(palette.accent_primary);
                        self.d2d_context.FillRoundedRectangle(&ind_rr, &self.brush);

                        self.draw_text_line(
                            item.label,
                            &self.texts.nav_selected,
                            item.text_rect,
                            palette.text_primary,
                        );
                    } else {
                        self.draw_text_line(
                            item.label,
                            &self.texts.nav,
                            item.text_rect,
                            palette.text_secondary,
                        );
                    }
                }
            }
        }

        unsafe fn draw_content_pane(&self, scene: &DetailScene, palette: &ThemePalette) {
            let viewport = scene.layout.content_viewport_rect;
            let clip_rect = rect_to_d2d(viewport);
            let scroll_y = -scene.layout.scroll_offset_dip;
            unsafe {
                self.d2d_context
                    .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                if let Some(state_ph) = &scene.layout.state_placeholder {
                    match state_ph.kind {
                        DetailStatePlaceholderKind::Loading => {
                            self.draw_text_line(
                                &state_ph.title,
                                &self.texts.empty,
                                state_ph.title_rect,
                                palette.text_secondary,
                            );
                        }
                        DetailStatePlaceholderKind::Error => {
                            self.draw_text_line(
                                &state_ph.title,
                                &self.texts.error_title,
                                state_ph.title_rect,
                                danger_red(scene.theme),
                            );
                            if let (Some(detail), Some(detail_rect)) =
                                (&state_ph.detail, state_ph.detail_rect)
                            {
                                self.draw_text_line(
                                    detail,
                                    &self.texts.error_detail,
                                    detail_rect,
                                    palette.text_secondary,
                                );
                            }
                        }
                    }
                } else {
                    let title_rect = offset_rect_y(scene.layout.category_title_rect, scroll_y);
                    if title_rect.bottom() >= viewport.y && title_rect.y <= viewport.bottom() {
                        self.draw_text_line(
                            scene.layout.category_title,
                            &self.texts.category_title,
                            title_rect,
                            palette.text_primary,
                        );
                    }

                    if let Some(empty) = &scene.layout.empty_placeholder {
                        self.draw_text_line(
                            empty.text,
                            &self.texts.empty,
                            offset_rect_y(empty.rect, scroll_y),
                            palette.text_muted,
                        );
                    } else {
                        for item in &scene.layout.items {
                            match item {
                                DetailLayoutItem::SectionDivider { x_start, x_end, y } => {
                                    let sy = *y + scroll_y;
                                    if sy < viewport.y - 1.0 || sy > viewport.bottom() + 1.0 {
                                        continue;
                                    }
                                    self.set_brush(palette.card_divider);
                                    self.d2d_context.DrawLine(
                                        D2D_POINT_2F { x: *x_start, y: sy },
                                        D2D_POINT_2F { x: *x_end, y: sy },
                                        &self.brush,
                                        1.0,
                                        None,
                                    );
                                }
                                DetailLayoutItem::SectionHeader { rect, title } => {
                                    let r = offset_rect_y(*rect, scroll_y);
                                    if r.bottom() < viewport.y || r.y > viewport.bottom() {
                                        continue;
                                    }
                                    self.draw_text_line(
                                        title,
                                        &self.texts.section_header,
                                        r,
                                        palette.text_secondary,
                                    );
                                }
                                DetailLayoutItem::KeyValue(row) => {
                                    let row_r = offset_rect_y(row.row_rect, scroll_y);
                                    if row_r.bottom() < viewport.y || row_r.y > viewport.bottom() {
                                        continue;
                                    }
                                    self.draw_text_line(
                                        &row.key,
                                        &self.texts.kv_key,
                                        offset_rect_y(row.key_rect, scroll_y),
                                        palette.text_secondary,
                                    );
                                    self.draw_text_line(
                                        &row.value,
                                        &self.texts.kv_value,
                                        offset_rect_y(row.value_rect, scroll_y),
                                        palette.text_primary,
                                    );
                                }
                                DetailLayoutItem::VolumeBar(bar) => {
                                    let row_r = offset_rect_y(bar.row_rect, scroll_y);
                                    if row_r.bottom() < viewport.y || row_r.y > viewport.bottom() {
                                        continue;
                                    }
                                    self.draw_text_line(
                                        &bar.title,
                                        &self.texts.volume_title,
                                        offset_rect_y(bar.title_rect, scroll_y),
                                        palette.text_primary,
                                    );

                                    let track_rr = rounded_rect(
                                        offset_rect_y(bar.track_rect, scroll_y),
                                        DETAIL_VOLUME_BAR_CORNER_RADIUS_DIP,
                                        0.0,
                                    );
                                    self.set_brush(palette.ring_track);
                                    self.d2d_context
                                        .FillRoundedRectangle(&track_rr, &self.brush);

                                    if bar.fill_rect.width > 0.0 {
                                        let fill_color = match bar.tone {
                                            VolumeBarTone::Accent => palette.accent_primary,
                                            VolumeBarTone::Warning => palette.warn_amber,
                                            VolumeBarTone::Danger => danger_red(scene.theme),
                                        };
                                        let fill_rr = rounded_rect(
                                            offset_rect_y(bar.fill_rect, scroll_y),
                                            DETAIL_VOLUME_BAR_CORNER_RADIUS_DIP,
                                            0.0,
                                        );
                                        self.set_brush(fill_color);
                                        self.d2d_context
                                            .FillRoundedRectangle(&fill_rr, &self.brush);
                                    }

                                    self.draw_text_line(
                                        &bar.usage_label,
                                        &self.texts.volume_label,
                                        offset_rect_y(bar.label_rect, scroll_y),
                                        palette.text_secondary,
                                    );
                                }
                            }
                        }
                    }

                    if let Some(scrollbar) = scene.layout.scrollbar {
                        let track_rr = rounded_rect(
                            scrollbar.track_rect,
                            DETAIL_SCROLLBAR_CORNER_RADIUS_DIP,
                            0.0,
                        );
                        self.set_brush(palette.ring_track.with_alpha(palette.ring_track.a * 0.55));
                        self.d2d_context
                            .FillRoundedRectangle(&track_rr, &self.brush);

                        let thumb_rr = rounded_rect(
                            scrollbar.thumb_rect,
                            DETAIL_SCROLLBAR_CORNER_RADIUS_DIP,
                            0.0,
                        );
                        self.set_brush(palette.text_muted.with_alpha(0.55));
                        self.d2d_context
                            .FillRoundedRectangle(&thumb_rr, &self.brush);
                    }
                }

                self.d2d_context.PopAxisAlignedClip();
            }
        }
    }

    impl Drop for DetailRenderer {
        fn drop(&mut self) {
            // SAFETY: Unbind D2D target and detach DComp visual/target before COM references drop.
            // Callers immediately invoke `SharedGpuDevices::commit_dcomp_best_effort()` so DWM
            // releases the swap chain and visual memory right away.
            unsafe {
                self.d2d_context.SetTarget(None);
                self.target_bitmap = None;
                let _ = self.dcomp_visual.SetContent(None);
                let _ = self.dcomp_target.SetRoot(None);
            }
        }
    }
}
