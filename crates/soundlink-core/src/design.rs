//! Design tokens of both apps: light/dark palettes, geometry and the spring primitive.
//!
//! `components` turns them into controls and `motion` into transitions.

use crate::math::{exp, sin_cos, sqrt};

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

/// Light/dark appearance preference. `Auto` follows the operating system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ThemeMode {
    Auto = 0,
    Light = 1,
    Dark = 2,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Auto, ThemeMode::Light, ThemeMode::Dark];

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Also accepts the theme names saved by v0.6.0 and earlier.
    #[inline]
    pub fn from_str(s: &str) -> Self {
        match s.trim() {
            "light" | "daylight_ivory" => Self::Light,
            "dark" | "carbon_amber" | "forest_mint" | "obsidian_pearl" => Self::Dark,
            _ => Self::Auto,
        }
    }

    #[inline]
    pub const fn is_dark(self, os_dark: bool) -> bool {
        match self {
            Self::Auto => os_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    #[inline]
    pub const fn colors(self, os_dark: bool) -> ThemeColors {
        if self.is_dark(os_dark) {
            THEME_DARK
        } else {
            THEME_LIGHT
        }
    }
}

/// Complete semantic color palette of one appearance, supporting smooth animated crossfades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeColors {
    pub canvas: Rgb,
    pub chrome: Rgb,
    pub surface: Rgb,
    pub subtle: Rgb,
    pub subtle_hover: Rgb,
    pub subtle_pressed: Rgb,
    /// List entries, text fields and the track of a segmented control.
    pub well: Rgb,
    /// Chosen part of a segmented control.
    pub raised: Rgb,
    /// Switch that is off.
    pub off: Rgb,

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
    /// Smoothly interpolate every color token between two palettes for animated light/dark switching.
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
            raised: self.raised.lerp(other.raised, t),
            off: self.off.lerp(other.off, t),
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

/// Dark appearance: near-black slate and cobalt.
pub const THEME_DARK: ThemeColors = ThemeColors {
    canvas: Rgb::new(13, 15, 20),
    chrome: Rgb::new(19, 21, 28),
    surface: Rgb::new(24, 27, 35),
    subtle: Rgb::new(43, 48, 61),
    subtle_hover: Rgb::new(54, 60, 76),
    subtle_pressed: Rgb::new(35, 39, 50),
    well: Rgb::new(33, 37, 47),
    raised: Rgb::new(58, 65, 84),
    off: Rgb::new(72, 79, 98),

    border: Rgb::new(56, 62, 78),
    border_hover: Rgb::new(92, 100, 122),
    divider: Rgb::new(38, 42, 53),

    accent: Rgb::new(52, 110, 240),
    accent_hover: Rgb::new(74, 128, 248),
    accent_pressed: Rgb::new(38, 88, 208),
    accent_soft: Rgb::new(29, 45, 88),
    accent_glow: Rgb::new(23, 34, 62),
    accent_border: Rgb::new(54, 92, 180),
    accent_text: Rgb::new(143, 180, 255),
    accent_on: Rgb::new(255, 255, 255),

    live: Rgb::new(52, 199, 112),
    live_soft: Rgb::new(18, 47, 33),
    live_glow: Rgb::new(17, 38, 29),
    live_border: Rgb::new(36, 120, 72),
    live_text: Rgb::new(92, 219, 144),
    live_on: Rgb::new(10, 24, 16),

    warn: Rgb::new(240, 180, 64),
    warn_soft: Rgb::new(51, 40, 20),
    warn_border: Rgb::new(145, 108, 38),

    danger: Rgb::new(240, 98, 98),
    danger_soft: Rgb::new(56, 28, 32),
    danger_border: Rgb::new(156, 62, 66),

    text_primary: Rgb::new(240, 243, 248),
    text_secondary: Rgb::new(172, 179, 194),
    text_tertiary: Rgb::new(141, 149, 166),
    knob: Rgb::new(250, 251, 253),
};

/// Light appearance: white surfaces on cool gray, and cobalt.
pub const THEME_LIGHT: ThemeColors = ThemeColors {
    canvas: Rgb::new(241, 243, 248),
    chrome: Rgb::new(251, 252, 254),
    surface: Rgb::new(255, 255, 255),
    subtle: Rgb::new(233, 237, 244),
    subtle_hover: Rgb::new(222, 228, 238),
    subtle_pressed: Rgb::new(210, 218, 231),
    well: Rgb::new(243, 245, 250),
    raised: Rgb::new(255, 255, 255),
    off: Rgb::new(186, 195, 210),

    border: Rgb::new(211, 218, 230),
    border_hover: Rgb::new(160, 171, 190),
    divider: Rgb::new(232, 236, 243),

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
    live_text: Rgb::new(20, 122, 58),
    live_on: Rgb::new(255, 255, 255),

    warn: Rgb::new(194, 120, 18),
    warn_soft: Rgb::new(253, 243, 222),
    warn_border: Rgb::new(232, 186, 102),

    danger: Rgb::new(214, 56, 56),
    danger_soft: Rgb::new(253, 234, 234),
    danger_border: Rgb::new(236, 154, 154),

    text_primary: Rgb::new(20, 24, 33),
    text_secondary: Rgb::new(83, 92, 110),
    text_tertiary: Rgb::new(105, 114, 133),
    knob: Rgb::new(255, 255, 255),
};

/// Corner radii in logical pixels (Android dp, 96-DPI px).
pub mod radius {
    /// Selection pill inside a segmented control, and small badges.
    pub const XS: i32 = 7;
    /// Buttons, fields, segmented controls and list entries.
    pub const SM: i32 = 10;
    /// Cards.
    pub const LG: i32 = 16;
    /// Fully round ends. Canvases limit a radius to half the shorter side.
    pub const FULL: i32 = 99;
}

/// Spacing in logical pixels.
pub mod space {
    /// Card edge to its content, and the smallest margin around anything inside a card.
    pub const CARD_PAD: i32 = 16;
    pub const CARD_GAP: i32 = 12;
    /// Between neighboring controls.
    pub const CONTROL_GAP: i32 = 8;
}

/// Icon box sizes in logical pixels.
pub mod icon_size {
    /// Next to small text.
    pub const SUB: i32 = 14;
    pub const BUTTON: i32 = 18;
    /// First column of a settings row.
    pub const ROW: i32 = 20;
    /// List entries and the tab bar.
    pub const ENTRY: i32 = 22;
}

/// Spring without visible overshoot. Its path is the same at every frame rate.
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
        let dt = dt_sec.min(0.1);
        let decay = self.damping * 0.5;
        let pulse = sqrt((self.stiffness - decay * decay).max(1.0));
        let (sin, cos) = sin_cos(pulse * dt);
        let left = exp(-decay * dt);
        let away = self.value - self.target;
        let push = (self.velocity + decay * away) / pulse;
        self.value = self.target + left * (away * cos + push * sin);
        self.velocity = left * ((push * pulse - away * decay) * cos - (away * pulse + push * decay) * sin);
        if !self.is_moving() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// Covers the same share of the remaining way in the same time at every frame rate.
#[inline]
pub fn approach(current: f32, target: f32, rate: f32, dt_sec: f32) -> (f32, bool) {
    let diff = target - current;
    if diff.abs() < 0.0015 {
        return (target, false);
    }
    let next = target - diff * exp(-rate * dt_sec);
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
    fn motion_looks_the_same_at_every_refresh_rate() {
        // Half a second, sampled ten times.
        let path = |hz: usize| {
            let (mut spring, mut level) = (Spring::nav(0.0), 0.0);
            spring.set_target(1.0);
            let mut seen = Vec::new();
            for frame in 1..=hz / 2 {
                spring.step(1.0 / hz as f32);
                level = approach(level, 1.0, 14.0, 1.0 / hz as f32).0;
                if frame % (hz / 20) == 0 {
                    seen.push((spring.value, level));
                }
            }
            seen
        };
        let usual = path(60);
        assert!(usual[0].0 > 0.1 && usual.iter().all(|(s, _)| *s < 1.02));
        for hz in [20, 40, 80, 120, 140, 160, 240, 360, 480] {
            for (a, b) in usual.iter().zip(path(hz)) {
                assert!((a.0 - b.0).abs() < 0.004 && (a.1 - b.1).abs() < 0.004, "{hz} Hz: {a:?} {b:?}");
            }
        }
    }

    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let lum = |c: Rgb| {
            let ch = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
        };
        let (la, lb) = (lum(a), lum(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn mode_roundtrips_and_migrates_legacy_theme_names() {
        for mode in ThemeMode::ALL {
            assert_eq!(ThemeMode::from_str(mode.as_str()), mode);
        }
        assert_eq!(ThemeMode::from_str("daylight_ivory"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_str("carbon_amber"), ThemeMode::Dark);
        assert_eq!(ThemeMode::Auto.colors(true), THEME_DARK);
        assert_eq!(ThemeMode::Auto.colors(false), THEME_LIGHT);
        assert_eq!(ThemeMode::Light.colors(true), THEME_LIGHT);
    }

    #[test]
    fn palettes_crossfade_and_convert_accurately() {
        let mid = THEME_DARK.lerp(THEME_LIGHT, 0.5);
        assert!(mid.canvas.r > THEME_DARK.canvas.r && mid.canvas.r < THEME_LIGHT.canvas.r);
        assert_eq!(THEME_LIGHT.accent.bgra(), 0xFF25_63EB);
        assert_eq!(THEME_LIGHT.accent.rgba(), 0xFFEB_6325);
        assert_eq!(THEME_LIGHT.accent.gdi(), 0x00EB_6325);
    }

    #[test]
    fn android_launch_screen_uses_canvas_colors() {
        let hex = |c: Rgb| std::format!("#{:02X}{:02X}{:02X}<", c.r, c.g, c.b);
        for (xml, th) in [
            (include_str!("../../../android/res/values/theme.xml"), THEME_LIGHT),
            (include_str!("../../../android/res/values-night/theme.xml"), THEME_DARK),
        ] {
            assert_eq!(xml.matches(&hex(th.canvas)).count(), 2);
        }
    }

    #[test]
    fn palettes_keep_readable_contrast() {
        for th in [THEME_LIGHT, THEME_DARK] {
            for bg in [th.surface, th.canvas, th.chrome, th.well] {
                assert!(contrast(th.text_primary, bg) >= 7.0);
                assert!(contrast(th.text_secondary, bg) >= 4.5);
                assert!(contrast(th.text_tertiary, bg) >= 4.3);
            }
            assert!(contrast(th.accent_on, th.accent) >= 4.5);
            assert!(contrast(th.accent, th.surface) >= 3.0);
            assert!(contrast(th.accent_text, th.accent_soft) >= 4.5);
            assert!(contrast(th.live_text, th.live_soft) >= 4.5);
        }
    }
}
