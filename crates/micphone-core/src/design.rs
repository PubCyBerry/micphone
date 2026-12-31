//! Unified Soundlink Design System: 4 Selectable Themes, Geometry Scale, and Spring Motion Engine.
//!
//! Shared as a single `#![no_std]` source of truth across both Windows 10/11 and Android 13+
//! so surfaces, contrast, spacing, radii, and motion curves remain identical across platforms.

/// Platform-agnostic sRGB color token with lossless conversion to Windows BGRA/GDI and Android RGBA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    #[inline]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Windows 32-bit top-down DIB pixel (`0xAARRGGBB` / little-endian BGRA).
    #[inline]
    pub const fn bgra(self) -> u32 {
        0xFF00_0000 | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Android `WINDOW_FORMAT_RGBA_8888` pixel (`0xAABBGGRR` / little-endian RGBA).
    #[inline]
    pub const fn rgba(self) -> u32 {
        0xFF00_0000 | ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    /// Win32 GDI `COLORREF` (`0x00BBGGRR`).
    #[inline]
    pub const fn gdi(self) -> u32 {
        (self.r as u32) | ((self.g as u32) << 8) | ((self.b as u32) << 16)
    }

    /// Linear interpolation between two color tokens for smooth hover, press, and theme crossfades.
    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let f = t.clamp(0.0, 1.0);
        let inv = 1.0 - f;
        Self {
            r: (self.r as f32 * inv + other.r as f32 * f + 0.5) as u8,
            g: (self.g as f32 * inv + other.g as f32 * f + 0.5) as u8,
            b: (self.b as f32 * inv + other.b as f32 * f + 0.5) as u8,
        }
    }
}

/// User-selectable color themes (represented visually as circular swatch orbs in Settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ThemeId {
    /// Warm Carbon & Studio Amber (Braun / pro-audio console warmth)
    CarbonAmber = 0,
    /// Deep Forest & Mint Teal (calm Nordic acoustic precision)
    ForestMint = 1,
    /// Obsidian & Pearl White with pinpoint red live indicator (minimal hardware)
    ObsidianPearl = 2,
    /// Soft Daylight Ivory & Deep Cobalt (editorial paper-and-ink light mode)
    DaylightIvory = 3,
}

impl ThemeId {
    pub const ALL: [ThemeId; 4] = [
        ThemeId::CarbonAmber,
        ThemeId::ForestMint,
        ThemeId::ObsidianPearl,
        ThemeId::DaylightIvory,
    ];

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CarbonAmber => "carbon_amber",
            Self::ForestMint => "forest_mint",
            Self::ObsidianPearl => "obsidian_pearl",
            Self::DaylightIvory => "daylight_ivory",
        }
    }

    #[inline]
    pub fn from_str(s: &str) -> Self {
        match s.trim() {
            "forest_mint" | "1" => Self::ForestMint,
            "obsidian_pearl" | "2" => Self::ObsidianPearl,
            "daylight_ivory" | "3" => Self::DaylightIvory,
            _ => Self::CarbonAmber,
        }
    }

    #[inline]
    pub const fn is_light(self) -> bool {
        matches!(self, Self::DaylightIvory)
    }

    #[inline]
    pub const fn colors(self) -> ThemeColors {
        match self {
            Self::CarbonAmber => THEME_CARBON_AMBER,
            Self::ForestMint => THEME_FOREST_MINT,
            Self::ObsidianPearl => THEME_OBSIDIAN_PEARL,
            Self::DaylightIvory => THEME_DAYLIGHT_IVORY,
        }
    }
}

/// Complete semantic color palette for a theme, supporting smooth animated crossfades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeColors {
    pub canvas: Rgb,
    pub chrome: Rgb,
    pub surface: Rgb,
    pub subtle: Rgb,
    pub subtle_hover: Rgb,
    pub subtle_pressed: Rgb,
    pub well: Rgb,

    pub border: Rgb,
    pub border_hover: Rgb,
    pub divider: Rgb,

    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub accent_pressed: Rgb,
    pub accent_soft: Rgb,
    pub accent_glow: Rgb,
    pub accent_border: Rgb,
    pub accent_text: Rgb,
    pub accent_on: Rgb,

    pub live: Rgb,
    pub live_soft: Rgb,
    pub live_glow: Rgb,
    pub live_border: Rgb,
    pub live_text: Rgb,
    pub live_on: Rgb,

    pub warn: Rgb,
    pub warn_soft: Rgb,
    pub warn_border: Rgb,

    pub danger: Rgb,
    pub danger_soft: Rgb,
    pub danger_border: Rgb,

    pub text_primary: Rgb,
    pub text_secondary: Rgb,
    pub text_tertiary: Rgb,
    pub knob: Rgb,
}

impl ThemeColors {
    /// Smoothly interpolate every color token between two themes for animated theme switching.
    pub fn lerp(self, other: Self, t: f32) -> Self {
        if t <= 0.001 {
            return self;
        }
        if t >= 0.999 {
            return other;
        }
        Self {
            canvas: self.canvas.lerp(other.canvas, t),
            chrome: self.chrome.lerp(other.chrome, t),
            surface: self.surface.lerp(other.surface, t),
            subtle: self.subtle.lerp(other.subtle, t),
            subtle_hover: self.subtle_hover.lerp(other.subtle_hover, t),
            subtle_pressed: self.subtle_pressed.lerp(other.subtle_pressed, t),
            well: self.well.lerp(other.well, t),
            border: self.border.lerp(other.border, t),
            border_hover: self.border_hover.lerp(other.border_hover, t),
            divider: self.divider.lerp(other.divider, t),
            accent: self.accent.lerp(other.accent, t),
            accent_hover: self.accent_hover.lerp(other.accent_hover, t),
            accent_pressed: self.accent_pressed.lerp(other.accent_pressed, t),
            accent_soft: self.accent_soft.lerp(other.accent_soft, t),
            accent_glow: self.accent_glow.lerp(other.accent_glow, t),
            accent_border: self.accent_border.lerp(other.accent_border, t),
            accent_text: self.accent_text.lerp(other.accent_text, t),
            accent_on: self.accent_on.lerp(other.accent_on, t),
            live: self.live.lerp(other.live, t),
            live_soft: self.live_soft.lerp(other.live_soft, t),
            live_glow: self.live_glow.lerp(other.live_glow, t),
            live_border: self.live_border.lerp(other.live_border, t),
            live_text: self.live_text.lerp(other.live_text, t),
            live_on: self.live_on.lerp(other.live_on, t),
            warn: self.warn.lerp(other.warn, t),
            warn_soft: self.warn_soft.lerp(other.warn_soft, t),
            warn_border: self.warn_border.lerp(other.warn_border, t),
            danger: self.danger.lerp(other.danger, t),
            danger_soft: self.danger_soft.lerp(other.danger_soft, t),
            danger_border: self.danger_border.lerp(other.danger_border, t),
            text_primary: self.text_primary.lerp(other.text_primary, t),
            text_secondary: self.text_secondary.lerp(other.text_secondary, t),
            text_tertiary: self.text_tertiary.lerp(other.text_tertiary, t),
            knob: self.knob.lerp(other.knob, t),
        }
    }
}

/// 1. Warm Carbon & Studio Amber (#11100F + #F08C3A)
pub const THEME_CARBON_AMBER: ThemeColors = ThemeColors {
    canvas: Rgb::new(17, 16, 15),
    chrome: Rgb::new(22, 20, 19),
    surface: Rgb::new(27, 25, 23),
    subtle: Rgb::new(38, 35, 32),
    subtle_hover: Rgb::new(49, 45, 41),
    subtle_pressed: Rgb::new(32, 29, 27),
    well: Rgb::new(19, 17, 16),

    border: Rgb::new(53, 48, 43),
    border_hover: Rgb::new(76, 68, 61),
    divider: Rgb::new(42, 38, 34),

    accent: Rgb::new(240, 140, 58),
    accent_hover: Rgb::new(248, 156, 78),
    accent_pressed: Rgb::new(214, 120, 44),
    accent_soft: Rgb::new(56, 36, 20),
    accent_glow: Rgb::new(40, 27, 17),
    accent_border: Rgb::new(178, 102, 42),
    accent_text: Rgb::new(248, 174, 110),
    accent_on: Rgb::new(20, 17, 15),

    live: Rgb::new(56, 193, 142),
    live_soft: Rgb::new(21, 46, 38),
    live_glow: Rgb::new(18, 36, 30),
    live_border: Rgb::new(36, 118, 88),
    live_text: Rgb::new(82, 214, 166),
    live_on: Rgb::new(15, 24, 20),

    warn: Rgb::new(235, 179, 64),
    warn_soft: Rgb::new(50, 39, 20),
    warn_border: Rgb::new(142, 106, 36),

    danger: Rgb::new(228, 92, 92),
    danger_soft: Rgb::new(52, 26, 26),
    danger_border: Rgb::new(148, 58, 58),

    text_primary: Rgb::new(244, 241, 236),
    text_secondary: Rgb::new(163, 155, 145),
    text_tertiary: Rgb::new(115, 108, 100),
    knob: Rgb::new(250, 248, 245),
};

/// 2. Deep Forest & Mint Teal (#0C1211 + #2DD4A8)
pub const THEME_FOREST_MINT: ThemeColors = ThemeColors {
    canvas: Rgb::new(12, 18, 17),
    chrome: Rgb::new(16, 24, 22),
    surface: Rgb::new(20, 30, 28),
    subtle: Rgb::new(29, 43, 40),
    subtle_hover: Rgb::new(37, 56, 52),
    subtle_pressed: Rgb::new(24, 36, 34),
    well: Rgb::new(14, 21, 19),

    border: Rgb::new(40, 59, 55),
    border_hover: Rgb::new(58, 85, 79),
    divider: Rgb::new(31, 46, 43),

    accent: Rgb::new(45, 212, 168),
    accent_hover: Rgb::new(66, 226, 184),
    accent_pressed: Rgb::new(33, 182, 143),
    accent_soft: Rgb::new(18, 52, 44),
    accent_glow: Rgb::new(15, 40, 35),
    accent_border: Rgb::new(34, 142, 114),
    accent_text: Rgb::new(102, 232, 196),
    accent_on: Rgb::new(10, 20, 18),

    live: Rgb::new(78, 222, 162),
    live_soft: Rgb::new(19, 54, 42),
    live_glow: Rgb::new(15, 40, 32),
    live_border: Rgb::new(36, 134, 98),
    live_text: Rgb::new(110, 235, 185),
    live_on: Rgb::new(10, 20, 16),

    warn: Rgb::new(234, 179, 56),
    warn_soft: Rgb::new(48, 40, 20),
    warn_border: Rgb::new(142, 108, 34),

    danger: Rgb::new(230, 96, 96),
    danger_soft: Rgb::new(50, 26, 28),
    danger_border: Rgb::new(148, 60, 64),

    text_primary: Rgb::new(236, 245, 242),
    text_secondary: Rgb::new(143, 168, 161),
    text_tertiary: Rgb::new(96, 120, 114),
    knob: Rgb::new(244, 250, 248),
};

/// 3. Obsidian & Pearl White (#0A0A0C + #F4F4F6 + #FF4D4F live precision red)
pub const THEME_OBSIDIAN_PEARL: ThemeColors = ThemeColors {
    canvas: Rgb::new(10, 10, 12),
    chrome: Rgb::new(15, 15, 18),
    surface: Rgb::new(21, 21, 24),
    subtle: Rgb::new(32, 32, 37),
    subtle_hover: Rgb::new(44, 44, 51),
    subtle_pressed: Rgb::new(26, 26, 31),
    well: Rgb::new(13, 13, 16),

    border: Rgb::new(45, 45, 52),
    border_hover: Rgb::new(72, 72, 84),
    divider: Rgb::new(34, 34, 40),

    accent: Rgb::new(244, 244, 246),
    accent_hover: Rgb::new(255, 255, 255),
    accent_pressed: Rgb::new(214, 214, 220),
    accent_soft: Rgb::new(42, 42, 49),
    accent_glow: Rgb::new(30, 30, 36),
    accent_border: Rgb::new(116, 116, 128),
    accent_text: Rgb::new(244, 244, 246),
    accent_on: Rgb::new(10, 10, 12),

    live: Rgb::new(255, 77, 79),
    live_soft: Rgb::new(54, 22, 24),
    live_glow: Rgb::new(38, 18, 20),
    live_border: Rgb::new(166, 52, 54),
    live_text: Rgb::new(255, 112, 114),
    live_on: Rgb::new(255, 255, 255),

    warn: Rgb::new(236, 178, 56),
    warn_soft: Rgb::new(48, 38, 18),
    warn_border: Rgb::new(142, 106, 34),

    danger: Rgb::new(255, 86, 86),
    danger_soft: Rgb::new(54, 24, 26),
    danger_border: Rgb::new(162, 56, 58),

    text_primary: Rgb::new(250, 250, 252),
    text_secondary: Rgb::new(148, 148, 158),
    text_tertiary: Rgb::new(102, 102, 112),
    knob: Rgb::new(250, 250, 252),
};

/// 4. Soft Daylight Ivory & Deep Cobalt (#F4F3EF + #2563EB)
pub const THEME_DAYLIGHT_IVORY: ThemeColors = ThemeColors {
    canvas: Rgb::new(244, 243, 239),
    chrome: Rgb::new(250, 249, 246),
    surface: Rgb::new(255, 255, 255),
    subtle: Rgb::new(236, 234, 228),
    subtle_hover: Rgb::new(226, 223, 215),
    subtle_pressed: Rgb::new(216, 213, 204),
    well: Rgb::new(242, 240, 235),

    border: Rgb::new(216, 213, 204),
    border_hover: Rgb::new(182, 178, 168),
    divider: Rgb::new(232, 229, 222),

    accent: Rgb::new(37, 99, 235),
    accent_hover: Rgb::new(29, 78, 216),
    accent_pressed: Rgb::new(30, 64, 175),
    accent_soft: Rgb::new(231, 239, 254),
    accent_glow: Rgb::new(219, 231, 252),
    accent_border: Rgb::new(147, 182, 248),
    accent_text: Rgb::new(29, 78, 216),
    accent_on: Rgb::new(255, 255, 255),

    live: Rgb::new(22, 163, 74),
    live_soft: Rgb::new(226, 247, 234),
    live_glow: Rgb::new(212, 242, 224),
    live_border: Rgb::new(124, 208, 154),
    live_text: Rgb::new(21, 128, 61),
    live_on: Rgb::new(255, 255, 255),

    warn: Rgb::new(194, 120, 18),
    warn_soft: Rgb::new(253, 243, 222),
    warn_border: Rgb::new(232, 186, 102),

    danger: Rgb::new(214, 56, 56),
    danger_soft: Rgb::new(253, 234, 234),
    danger_border: Rgb::new(236, 154, 154),

    text_primary: Rgb::new(24, 24, 27),
    text_secondary: Rgb::new(92, 91, 87),
    text_tertiary: Rgb::new(138, 136, 128),
    knob: Rgb::new(255, 255, 255),
};

/// Shared geometric radius & spacing scale (logical dp / 96-DPI px).
pub mod radius {
    pub const SM: i32 = 8;
    pub const MD: i32 = 10;
    pub const LG: i32 = 14;
    pub const XL: i32 = 18;
}

/// Shared critically-damped spring & easing primitives.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    #[inline]
    pub const fn micro(initial: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness: 380.0,
            damping: 36.0,
        }
    }

    #[inline]
    pub const fn control(initial: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness: 290.0,
            damping: 31.0,
        }
    }

    #[inline]
    pub const fn nav(initial: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness: 230.0,
            damping: 29.0,
        }
    }

    #[inline]
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    #[inline]
    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    #[inline]
    pub fn is_moving(&self) -> bool {
        (self.value - self.target).abs() > 0.0015 || self.velocity.abs() > 0.004
    }

    pub fn step(&mut self, dt_sec: f32) -> bool {
        if !self.is_moving() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        let mut rem = dt_sec.clamp(0.001, 0.050);
        while rem > 0.0 {
            let h = rem.min(0.008);
            let force = (self.target - self.value) * self.stiffness;
            let damp = -self.velocity * self.damping;
            self.velocity += (force + damp) * h;
            self.value += self.velocity * h;
            rem -= h;
        }
        if !self.is_moving() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

#[inline]
pub fn approach(current: f32, target: f32, rate: f32, dt_sec: f32) -> (f32, bool) {
    let diff = target - current;
    if diff.abs() < 0.0015 {
        return (target, false);
    }
    let alpha = (rate * dt_sec.clamp(0.001, 0.050)).clamp(0.0, 1.0);
    let next = current + diff * alpha;
    if (target - next).abs() < 0.0015 {
        (target, false)
    } else {
        (next, true)
    }
}

#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_sleeps_cleanly() {
        let mut s = Spring::control(0.0);
        s.set_target(1.0);
        let mut steps = 0;
        while s.step(1.0 / 60.0) && steps < 120 {
            steps += 1;
        }
        assert!(steps > 5 && steps < 45, "unexpected settle steps: {steps}");
        assert!((s.value - 1.0).abs() < 1e-5);
        assert!(!s.is_moving());
    }

    #[test]
    fn themes_roundtrip_and_crossfade_accurately() {
        for id in ThemeId::ALL {
            assert_eq!(ThemeId::from_str(id.as_str()), id);
        }
        let a = ThemeId::CarbonAmber.colors();
        let b = ThemeId::DaylightIvory.colors();
        let mid = a.lerp(b, 0.5);
        assert!(mid.canvas.r > a.canvas.r && mid.canvas.r < b.canvas.r);
        assert_eq!(a.accent.bgra(), 0xFFF0_8C3A);
        assert_eq!(a.accent.rgba(), 0xFF3A_8CF0);
        assert_eq!(a.accent.gdi(), 0x003A_8CF0);
    }
}
