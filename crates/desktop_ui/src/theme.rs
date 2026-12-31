use contracts::{OpacityPreset, ThemeMode};

/// Resolved concrete theme (after evaluating [`ThemeMode::System`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

/// Straight-alpha RGBA color with channels normalized in `0.0..=1.0`.
///
/// Direct2D `ID2D1DeviceContext` targeting a premultiplied-alpha DXGI swap chain
/// expects straight-alpha `D2D1_COLOR_F` values on brushes and premultiplies
/// during blending.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn from_rgb_u8(r: u8, g: u8, b: u8) -> Self {
        Self::from_rgba_u8(r, g, b, 1.0)
    }

    pub const fn from_rgba_u8(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    #[cfg(windows)]
    pub const fn to_d2d(self) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
        windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a,
        }
    }
}

/// Complete visual color palette for **Compact View** in dark or light mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemePalette {
    pub card_rgb: Rgba,
    pub card_border: Rgba,
    pub card_divider: Rgba,
    pub subtle_surface: Rgba,
    pub hover_surface: Rgba,
    pub ring_track: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub accent_cpu: Rgba,
    pub accent_memory: Rgba,
    pub accent_gpu: Rgba,
    pub accent_disk: Rgba,
    pub accent_network: Rgba,
    pub accent_primary: Rgba,
    pub warn_amber: Rgba,
    pub warn_amber_border: Rgba,
}

impl ThemePalette {
    pub const DARK: Self = Self {
        card_rgb: Rgba::from_rgb_u8(24, 26, 32),
        card_border: Rgba::from_rgba_u8(255, 255, 255, 0.12),
        card_divider: Rgba::from_rgba_u8(255, 255, 255, 0.08),
        subtle_surface: Rgba::from_rgba_u8(255, 255, 255, 0.06),
        hover_surface: Rgba::from_rgba_u8(255, 255, 255, 0.11),
        ring_track: Rgba::from_rgba_u8(255, 255, 255, 0.10),
        text_primary: Rgba::from_rgb_u8(0xF3, 0xF5, 0xF8),
        text_secondary: Rgba::from_rgb_u8(0xA2, 0xAB, 0xB8),
        text_muted: Rgba::from_rgb_u8(0x76, 0x80, 0x91),
        accent_cpu: Rgba::from_rgb_u8(0x4C, 0xC2, 0xFF),
        accent_memory: Rgba::from_rgb_u8(0xA7, 0x8B, 0xFA),
        accent_gpu: Rgba::from_rgb_u8(0x34, 0xD3, 0x99),
        accent_disk: Rgba::from_rgb_u8(0xFB, 0xBF, 0x24),
        accent_network: Rgba::from_rgb_u8(0xFB, 0x71, 0x85),
        accent_primary: Rgba::from_rgb_u8(0x60, 0xA5, 0xFA),
        warn_amber: Rgba::from_rgb_u8(0xF5, 0x9E, 0x0B),
        warn_amber_border: Rgba::from_rgba_u8(0xF5, 0x9E, 0x0B, 0.35),
    };

    pub const LIGHT: Self = Self {
        card_rgb: Rgba::from_rgb_u8(248, 250, 252),
        card_border: Rgba::from_rgba_u8(15, 23, 42, 0.12),
        card_divider: Rgba::from_rgba_u8(15, 23, 42, 0.08),
        subtle_surface: Rgba::from_rgba_u8(15, 23, 42, 0.05),
        hover_surface: Rgba::from_rgba_u8(15, 23, 42, 0.09),
        ring_track: Rgba::from_rgba_u8(15, 23, 42, 0.10),
        text_primary: Rgba::from_rgb_u8(0x0F, 0x17, 0x2A),
        text_secondary: Rgba::from_rgb_u8(0x47, 0x55, 0x69),
        text_muted: Rgba::from_rgb_u8(0x64, 0x74, 0x8B),
        accent_cpu: Rgba::from_rgb_u8(0x02, 0x84, 0xC7),
        accent_memory: Rgba::from_rgb_u8(0x7C, 0x3A, 0xED),
        accent_gpu: Rgba::from_rgb_u8(0x05, 0x96, 0x69),
        accent_disk: Rgba::from_rgb_u8(0xD9, 0x77, 0x06),
        accent_network: Rgba::from_rgb_u8(0xE1, 0x1D, 0x48),
        accent_primary: Rgba::from_rgb_u8(0x25, 0x63, 0xEB),
        warn_amber: Rgba::from_rgb_u8(0xD9, 0x77, 0x06),
        warn_amber_border: Rgba::from_rgba_u8(0xD9, 0x77, 0x06, 0.40),
    };

    pub const fn for_theme(theme: ResolvedTheme) -> Self {
        match theme {
            ResolvedTheme::Dark => Self::DARK,
            ResolvedTheme::Light => Self::LIGHT,
        }
    }

    /// Returns the effective palette for a resolved theme and background opacity preset.
    ///
    /// Background opacity applies strictly to [`Self::card_background`]; all text, ring, dot,
    /// and warning foreground tokens remain 100% opaque (`a == 1.0`). At low background opacity
    /// (`50%` / `30%`), secondary/muted text contrast and structural borders/tracks are boosted
    /// so every metric and badge remains clearly readable over busy wallpapers.
    pub const fn for_theme_and_opacity(theme: ResolvedTheme, opacity: OpacityPreset) -> Self {
        let base = Self::for_theme(theme);
        match (theme, opacity) {
            (_, OpacityPreset::Opaque100 | OpacityPreset::Alpha85 | OpacityPreset::Alpha70) => base,
            (ResolvedTheme::Dark, OpacityPreset::Alpha50) => Self {
                card_border: Rgba::from_rgba_u8(255, 255, 255, 0.18),
                card_divider: Rgba::from_rgba_u8(255, 255, 255, 0.14),
                subtle_surface: Rgba::from_rgba_u8(255, 255, 255, 0.09),
                ring_track: Rgba::from_rgba_u8(255, 255, 255, 0.16),
                text_secondary: Rgba::from_rgb_u8(0xB8, 0xC2, 0xD0),
                text_muted: Rgba::from_rgb_u8(0x94, 0xA0, 0xB2),
                warn_amber_border: Rgba::from_rgba_u8(0xF5, 0x9E, 0x0B, 0.50),
                ..base
            },
            (ResolvedTheme::Dark, OpacityPreset::Alpha30) => Self {
                card_border: Rgba::from_rgba_u8(255, 255, 255, 0.26),
                card_divider: Rgba::from_rgba_u8(255, 255, 255, 0.20),
                subtle_surface: Rgba::from_rgba_u8(255, 255, 255, 0.12),
                ring_track: Rgba::from_rgba_u8(255, 255, 255, 0.24),
                text_secondary: Rgba::from_rgb_u8(0xCB, 0xD5, 0xE1),
                text_muted: Rgba::from_rgb_u8(0xB0, 0xBA, 0xC9),
                warn_amber_border: Rgba::from_rgba_u8(0xF5, 0x9E, 0x0B, 0.65),
                ..base
            },
            (ResolvedTheme::Light, OpacityPreset::Alpha50) => Self {
                card_border: Rgba::from_rgba_u8(15, 23, 42, 0.18),
                card_divider: Rgba::from_rgba_u8(15, 23, 42, 0.14),
                subtle_surface: Rgba::from_rgba_u8(15, 23, 42, 0.08),
                ring_track: Rgba::from_rgba_u8(15, 23, 42, 0.16),
                text_secondary: Rgba::from_rgb_u8(0x3B, 0x49, 0x5E),
                text_muted: Rgba::from_rgb_u8(0x4B, 0x5A, 0x70),
                warn_amber_border: Rgba::from_rgba_u8(0xD9, 0x77, 0x06, 0.55),
                ..base
            },
            (ResolvedTheme::Light, OpacityPreset::Alpha30) => Self {
                card_border: Rgba::from_rgba_u8(15, 23, 42, 0.26),
                card_divider: Rgba::from_rgba_u8(15, 23, 42, 0.20),
                subtle_surface: Rgba::from_rgba_u8(15, 23, 42, 0.10),
                ring_track: Rgba::from_rgba_u8(15, 23, 42, 0.24),
                text_secondary: Rgba::from_rgb_u8(0x33, 0x41, 0x55),
                text_muted: Rgba::from_rgb_u8(0x3F, 0x4D, 0x63),
                warn_amber_border: Rgba::from_rgba_u8(0xD9, 0x77, 0x06, 0.70),
                ..base
            },
        }
    }

    /// Card background fill with the configured discrete opacity preset applied.
    ///
    /// Foreground text, borders, rings, and badges never inherit this alpha.
    pub const fn card_background(&self, opacity: OpacityPreset) -> Rgba {
        self.card_rgb.with_alpha(opacity.alpha_f32())
    }
}

/// Resolves [`ThemeMode`] using the current OS light-theme preference.
pub const fn resolve_theme(mode: ThemeMode, system_is_light: bool) -> ResolvedTheme {
    match mode {
        ThemeMode::Dark => ResolvedTheme::Dark,
        ThemeMode::Light => ResolvedTheme::Light,
        ThemeMode::System => {
            if system_is_light {
                ResolvedTheme::Light
            } else {
                ResolvedTheme::Dark
            }
        }
    }
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
///
/// Defaults to `false` (Dark) when unavailable.
#[cfg(windows)]
pub(crate) fn query_system_apps_use_light_theme() -> bool {
    use std::ffi::c_void;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;

    let mut value: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` is a valid stack buffer of `size` bytes; both strings are null-terminated wide literals.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    status.is_ok() && value != 0
}
