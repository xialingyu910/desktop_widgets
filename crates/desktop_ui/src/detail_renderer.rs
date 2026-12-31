use contracts::InventoryState;

use crate::compact_layout::DipRect;
pub use crate::detail_layout::{
    DetailHitZone, DetailLayout, DetailWindowHitTest, compute_detail_layout, detail_hit_test,
    detail_window_hit_test,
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
    /// [`InventoryState::Loading`] (empty categories).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn new(theme: ResolvedTheme) -> Self {
        Self::from_inventory_state(theme, &InventoryState::Loading, DetailCategory::Cpu)
    }

    /// Builds a **Detail View** scene from an [`InventoryState`] and active [`DetailCategory`].
    pub fn from_inventory_state(
        theme: ResolvedTheme,
        state: &InventoryState,
        selected_category: DetailCategory,
    ) -> Self {
        let model = DetailViewModel::from_inventory_state(state);
        Self::from_view_model(theme, &model, selected_category)
    }

    /// Builds a **Detail View** scene from a precomputed [`DetailViewModel`] and active
    /// [`DetailCategory`].
    pub fn from_view_model(
        theme: ResolvedTheme,
        model: &DetailViewModel,
        selected_category: DetailCategory,
    ) -> Self {
        let layout = Box::new(compute_detail_layout(model, selected_category));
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
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, IDWriteTextFormat,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, DXGI_SWAP_CHAIN_FLAG, IDXGISwapChain1};

    use super::DetailScene;
    use crate::UiError;
    use crate::compact_layout::DipRect;
    use crate::detail_layout::{
        DETAIL_NAV_ITEM_CORNER_RADIUS_DIP, DETAIL_VOLUME_BAR_CORNER_RADIUS_DIP, DetailLayoutItem,
    };
    use crate::detail_model::VolumeBarTone;
    use crate::renderer::RenderError;
    use crate::renderer::win32::{
        SharedGpuDevices, UI_FONT_FAMILY, classify_render_error, create_target_bitmap,
        create_text_format, rounded_rect,
    };
    use crate::theme::{ResolvedTheme, Rgba, ThemePalette};

    const HEADER_PAD_X_DIP: f32 = 16.0;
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

    const fn volume_danger_red(theme: ResolvedTheme) -> Rgba {
        match theme {
            ResolvedTheme::Dark => Rgba::from_rgb_u8(0xEF, 0x44, 0x44),
            ResolvedTheme::Light => Rgba::from_rgb_u8(0xDC, 0x26, 0x26),
        }
    }

    struct DetailTextFormats {
        title: IDWriteTextFormat,
        nav: IDWriteTextFormat,
        nav_selected: IDWriteTextFormat,
        category_title: IDWriteTextFormat,
        section_header: IDWriteTextFormat,
        kv_key: IDWriteTextFormat,
        kv_value: IDWriteTextFormat,
        volume_title: IDWriteTextFormat,
        volume_label: IDWriteTextFormat,
        empty: IDWriteTextFormat,
    }

    impl DetailTextFormats {
        fn new(devices: &SharedGpuDevices) -> Result<Self, UiError> {
            let f = devices.dwrite_factory();
            Ok(Self {
                title: create_text_format(
                    f,
                    UI_FONT_FAMILY,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    14.0,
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
        ) -> Result<Self, UiError> {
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
                .map_err(|e| {
                    UiError::RendererInitFailed(format!(
                        "DetailRenderer CreateSolidColorBrush failed: {e}"
                    ))
                })?;

            let texts = DetailTextFormats::new(devices)?;

            let target_bitmap = create_target_bitmap(&d2d_context, &swap_chain, effective_dpi)
                .map_err(RenderError::into_ui_error)?;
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
                    .map_err(|e| classify_render_error("Detail IDXGISwapChain1::ResizeBuffers", e))?;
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
                self.draw_nav_rail(scene, &palette);
                self.draw_content_pane(scene, &palette);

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
                let title_rect = DipRect::new(
                    HEADER_PAD_X_DIP,
                    0.0,
                    (scene.close_button_rect.x - 12.0 - HEADER_PAD_X_DIP).max(0.0),
                    scene.header_height_dip,
                );
                self.draw_text_line(&scene.title, &self.texts.title, title_rect, palette.text_primary);

                // Close button (×) surface + crisp vector glyph.
                let btn_rr = rounded_rect(scene.close_button_rect, CLOSE_BTN_CORNER_RADIUS_DIP, 0.5);
                self.set_brush(palette.subtle_surface);
                self.d2d_context.FillRoundedRectangle(&btn_rr, &self.brush);

                let cx = scene.close_button_rect.x + scene.close_button_rect.width * 0.5;
                let cy = scene.close_button_rect.y + scene.close_button_rect.height * 0.5;
                let d = CLOSE_GLYPH_HALF_SIZE_DIP;
                self.set_brush(palette.text_primary);
                self.d2d_context.DrawLine(
                    D2D_POINT_2F { x: cx - d, y: cy - d },
                    D2D_POINT_2F { x: cx + d, y: cy + d },
                    &self.brush,
                    CLOSE_GLYPH_STROKE_WIDTH_DIP,
                    None,
                );
                self.d2d_context.DrawLine(
                    D2D_POINT_2F { x: cx + d, y: cy - d },
                    D2D_POINT_2F { x: cx - d, y: cy + d },
                    &self.brush,
                    CLOSE_GLYPH_STROKE_WIDTH_DIP,
                    None,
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
                        y: nav_rail.bottom() - scene.border_width_dip,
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
            let clip_rect = rect_to_d2d(scene.layout.content_viewport_rect);
            unsafe {
                self.d2d_context
                    .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                self.draw_text_line(
                    scene.layout.category_title,
                    &self.texts.category_title,
                    scene.layout.category_title_rect,
                    palette.text_primary,
                );

                if let Some(empty) = &scene.layout.empty_placeholder {
                    self.draw_text_line(
                        empty.text,
                        &self.texts.empty,
                        empty.rect,
                        palette.text_muted,
                    );
                } else {
                    for item in &scene.layout.items {
                        match item {
                            DetailLayoutItem::SectionDivider { x_start, x_end, y } => {
                                self.set_brush(palette.card_divider);
                                self.d2d_context.DrawLine(
                                    D2D_POINT_2F { x: *x_start, y: *y },
                                    D2D_POINT_2F { x: *x_end, y: *y },
                                    &self.brush,
                                    1.0,
                                    None,
                                );
                            }
                            DetailLayoutItem::SectionHeader { rect, title } => {
                                self.draw_text_line(
                                    title,
                                    &self.texts.section_header,
                                    *rect,
                                    palette.text_secondary,
                                );
                            }
                            DetailLayoutItem::KeyValue(row) => {
                                self.draw_text_line(
                                    &row.key,
                                    &self.texts.kv_key,
                                    row.key_rect,
                                    palette.text_secondary,
                                );
                                self.draw_text_line(
                                    &row.value,
                                    &self.texts.kv_value,
                                    row.value_rect,
                                    palette.text_primary,
                                );
                            }
                            DetailLayoutItem::VolumeBar(bar) => {
                                self.draw_text_line(
                                    &bar.title,
                                    &self.texts.volume_title,
                                    bar.title_rect,
                                    palette.text_primary,
                                );

                                let track_rr = rounded_rect(
                                    bar.track_rect,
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
                                        VolumeBarTone::Danger => volume_danger_red(scene.theme),
                                    };
                                    let fill_rr = rounded_rect(
                                        bar.fill_rect,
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
                                    bar.label_rect,
                                    palette.text_secondary,
                                );
                            }
                        }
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
