use std::f32::consts::TAU;

/// Standard Windows small-icon pixel dimensions (100%, 125%, 150%, 200% DPI).
pub const EMBEDDED_ICON_SIZES: &[u32] = &[16, 20, 24, 32];

/// Selects the closest embedded icon dimension for a requested physical pixel size.
pub fn select_embedded_icon_size(requested_px: u32) -> u32 {
    EMBEDDED_ICON_SIZES
        .iter()
        .copied()
        .find(|&candidate| candidate >= requested_px)
        .unwrap_or(*EMBEDDED_ICON_SIZES.last().expect("non-empty icon sizes"))
}

/// Builds a self-contained 32-bit `BI_RGB` Win32 icon DIB resource (`BITMAPINFOHEADER` +
/// bottom-up BGRA XOR pixels + bottom-up 1-bpp AND mask) for `CreateIconFromResourceEx`.
///
/// Zero external asset or `app` resource-ID dependency.
pub fn build_icon_dib_resource(size: u32) -> Vec<u8> {
    let size = size.clamp(16, 64);
    let xor_len = (size * size * 4) as usize;
    let and_stride = (size.div_ceil(32) * 4) as usize;
    let and_len = and_stride * size as usize;
    let mut buf = Vec::with_capacity(40 + xor_len + and_len);

    // BITMAPINFOHEADER (40 bytes, little-endian)
    buf.extend_from_slice(&40u32.to_le_bytes()); // biSize
    buf.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    buf.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    buf.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    buf.extend_from_slice(&32u16.to_le_bytes()); // biBitCount (BGRA)
    buf.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    buf.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes()); // biSizeImage
    buf.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    buf.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    buf.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    buf.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let mut and_mask = vec![0u8; and_len];

    // Bottom-up rows (`y = size - 1` down to `0`).
    for row_idx in 0..size {
        let y = size - 1 - row_idx;
        let and_row_offset = (row_idx as usize) * and_stride;
        for x in 0..size {
            let [r, g, b, a] = rasterize_tray_pixel(x, y, size);
            if a == 0 {
                buf.extend_from_slice(&[0, 0, 0, 0]);
                let byte_idx = and_row_offset + (x as usize) / 8;
                let bit_mask = 0x80u8 >> (x % 8);
                and_mask[byte_idx] |= bit_mask;
            } else {
                buf.extend_from_slice(&[b, g, r, a]);
            }
        }
    }

    buf.extend_from_slice(&and_mask);
    buf
}

/// Rasterizes one pixel of the embedded ring-gauge card tray icon in RGBA `[r, g, b, a]`.
fn rasterize_tray_pixel(x: u32, y: u32, size: u32) -> [u8; 4] {
    let s = size as f32;
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let half = s * 0.5;
    let dx = px - half;
    let dy = py - half;

    // Rounded-square dark badge SDF (`margin = 0.5px`, corner radius ~22% of size).
    let corner_r = (s * 0.22).max(2.5);
    let box_half = half - 0.5;
    let qx = dx.abs() - (box_half - corner_r);
    let qy = dy.abs() - (box_half - corner_r);
    let sdf_box =
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner_r;

    if sdf_box > 0.75 {
        return [0, 0, 0, 0];
    }

    // Smooth outer badge coverage.
    let badge_alpha = (0.75 - sdf_box).clamp(0.0, 1.0);

    // Base card fill (#181A20) with crisp subtle light border (#4B5563).
    let mut color = if sdf_box > -1.1 {
        [75.0_f32, 85.0, 99.0]
    } else {
        [24.0_f32, 26.0, 32.0]
    };

    // Circular gauge ring track + cyan (#4CC2FF) 270° clockwise sweep from 12 o'clock.
    let dist = dx.hypot(dy);
    let ring_r = s * 0.30;
    let ring_half_w = (s * 0.085).max(1.0);
    let ring_edge = (dist - ring_r).abs() - ring_half_w;
    if ring_edge < 0.65 {
        let cov = (0.65 - ring_edge).clamp(0.0, 1.0);
        // Angle clockwise from 12 o'clock in `[0, TAU)`.
        let mut angle = dx.atan2(-dy);
        if angle < 0.0 {
            angle += TAU;
        }
        let ring_color = if angle <= TAU * 0.75 {
            [76.0_f32, 194.0, 255.0] // Accent CPU cyan
        } else {
            [62.0_f32, 70.0, 84.0] // Ring track
        };
        color = blend_rgb(color, ring_color, cov);
    }

    // Emerald (#34D399) center dot for legibility at 16x16.
    let dot_r = (s * 0.10).max(1.3);
    let dot_edge = dist - dot_r;
    if dot_edge < 0.65 {
        let cov = (0.65 - dot_edge).clamp(0.0, 1.0);
        color = blend_rgb(color, [52.0, 211.0, 153.0], cov);
    }

    [
        color[0].round().clamp(0.0, 255.0) as u8,
        color[1].round().clamp(0.0, 255.0) as u8,
        color[2].round().clamp(0.0, 255.0) as u8,
        (badge_alpha * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn blend_rgb(dst: [f32; 3], src: [f32; 3], alpha: f32) -> [f32; 3] {
    let inv = 1.0 - alpha;
    [
        dst[0] * inv + src[0] * alpha,
        dst[1] * inv + src[1] * alpha,
        dst[2] * inv + src[2] * alpha,
    ]
}

#[cfg(windows)]
pub(crate) mod win32 {
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, DestroyIcon, HICON, LR_DEFAULTCOLOR, SM_CXSMICON,
    };

    use super::{build_icon_dib_resource, select_embedded_icon_size};
    use crate::UiError;

    /// RAII wrapper around a Win32 `HICON` created from embedded icon bytes.
    pub(crate) struct OwnedIcon {
        hicon: HICON,
    }

    impl OwnedIcon {
        /// Creates a DPI-appropriate tray icon from the crate's embedded icon data.
        pub(crate) fn create_for_dpi(dpi: u32) -> Result<Self, UiError> {
            let effective_dpi = dpi.max(96);
            // SAFETY: Read-only Win32 metric query for the small icon dimension at `effective_dpi`.
            let metric_px = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, effective_dpi) };
            let requested_px = if metric_px > 0 {
                metric_px as u32
            } else {
                (16 * effective_dpi / 96).max(16)
            };
            let size = select_embedded_icon_size(requested_px);
            Self::create_for_size(size)
        }

        pub(crate) fn create_for_size(size: u32) -> Result<Self, UiError> {
            let bytes = build_icon_dib_resource(size);
            // SAFETY: `bytes` is a valid 32-bit DIB icon resource with BITMAPINFOHEADER + XOR + AND.
            let hicon = unsafe {
                CreateIconFromResourceEx(
                    &bytes,
                    true,
                    0x0003_0000,
                    size as i32,
                    size as i32,
                    LR_DEFAULTCOLOR,
                )
            }
            .map_err(|e| {
                UiError::TrayInitFailed(format!(
                    "CreateIconFromResourceEx({size}x{size}) failed: {e}"
                ))
            })?;

            Ok(Self { hicon })
        }

        pub(crate) fn hicon(&self) -> HICON {
            self.hicon
        }
    }

    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            if !self.hicon.is_invalid() {
                // SAFETY: `self.hicon` was created by `CreateIconFromResourceEx` and is owned uniquely.
                let _ = unsafe { DestroyIcon(self.hicon) };
            }
        }
    }
}
