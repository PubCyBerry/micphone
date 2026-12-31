//! Unified MicPhone Design System: Color Tokens, Geometry Scale, and Spring Motion Engine.
//!
//! Shared as a single `#![no_std]` source of truth across both Windows 10/11 (`micphone-pc`)
//! and Android 13+ (`micphone-mobile`) so surfaces, hierarchy, spacing, radii, and motion
//! curves remain identical and restrained across platforms.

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

    /// Linear interpolation between two color tokens for smooth hover, press, and state transitions.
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

/// Restrained, timeless dark-neutral palette designed for low visual fatigue over long sessions.
pub mod palette {
    use super::Rgb;

    // Neutral elevation ramp (subtle architectural hierarchy, zero blue-cast glare)
    pub const CANVAS: Rgb = Rgb::new(14, 16, 21);          // #0E1015
    pub const CHROME: Rgb = Rgb::new(19, 22, 29);          // #13161D (header / nav)
    pub const SURFACE: Rgb = Rgb::new(24, 28, 37);         // #181C25 (cards)
    pub const SUBTLE: Rgb = Rgb::new(31, 36, 48);          // #1F2430 (resting buttons / wells)
    pub const SUBTLE_HOVER: Rgb = Rgb::new(39, 45, 60);    // #272D3C (hover lift)
    pub const SUBTLE_PRESSED: Rgb = Rgb::new(26, 30, 40);  // #1A1E28 (tactile press)
    pub const WELL: Rgb = Rgb::new(16, 19, 26);            // #10131A (recessed inputs / VU)

    // Hairline borders & internal separators
    pub const BORDER: Rgb = Rgb::new(38, 44, 58);          // #262C3A
    pub const BORDER_HOVER: Rgb = Rgb::new(56, 65, 86);    // #384156
    pub const DIVIDER: Rgb = Rgb::new(32, 37, 49);         // #202531

    // Signature primary accent (Electric Indigo — reserved strictly for primary CTAs & active state)
    pub const ACCENT: Rgb = Rgb::new(76, 110, 245);        // #4C6EF5
    pub const ACCENT_HOVER: Rgb = Rgb::new(92, 124, 250);  // #5C7CFA
    pub const ACCENT_PRESSED: Rgb = Rgb::new(63, 94, 224); // #3F5EE0
    pub const ACCENT_SOFT: Rgb = Rgb::new(28, 37, 68);     // #1C2544
    pub const ACCENT_GLOW: Rgb = Rgb::new(22, 29, 53);     // #161D35
    pub const ACCENT_BORDER: Rgb = Rgb::new(60, 88, 196);  // #3C58C4
    pub const ACCENT_TEXT: Rgb = Rgb::new(132, 158, 255);  // #849EFF

    // Restrained semantic states (desaturated for calm long-term readability)
    pub const LIVE: Rgb = Rgb::new(34, 184, 138);          // #22B88A (sage emerald)
    pub const LIVE_SOFT: Rgb = Rgb::new(20, 46, 40);       // #142E28
    pub const LIVE_GLOW: Rgb = Rgb::new(17, 36, 33);       // #112421
    pub const LIVE_BORDER: Rgb = Rgb::new(30, 108, 86);    // #1E6C56
    pub const LIVE_TEXT: Rgb = Rgb::new(66, 206, 162);     // #42CEA2

    pub const WARN: Rgb = Rgb::new(229, 169, 59);          // #E5A93B
    pub const WARN_SOFT: Rgb = Rgb::new(46, 36, 20);       // #2E2414
    pub const WARN_BORDER: Rgb = Rgb::new(138, 102, 36);   // #8A6624

    pub const DANGER: Rgb = Rgb::new(224, 90, 90);         // #E05A5A
    pub const DANGER_SOFT: Rgb = Rgb::new(49, 26, 30);     // #311A1E
    pub const DANGER_BORDER: Rgb = Rgb::new(146, 56, 62);  // #92383E

    // Typography hierarchy (soft off-white prevents OLED halation)
    pub const TEXT_PRIMARY: Rgb = Rgb::new(241, 243, 247);   // #F1F3F7
    pub const TEXT_SECONDARY: Rgb = Rgb::new(152, 161, 179); // #98A1B3
    pub const TEXT_TERTIARY: Rgb = Rgb::new(104, 113, 133);  // #687185
    pub const KNOB: Rgb = Rgb::new(248, 250, 252);           // #F8FAFC
}

/// Shared geometric radius & spacing scale (logical dp / 96-DPI px).
pub mod radius {
    pub const SM: i32 = 8;
    pub const MD: i32 = 10;
    pub const LG: i32 = 14;
    pub const XL: i32 = 18;
}

/// Shared critically-damped spring & easing primitives.
///
/// Designed for zero-idle-CPU rendering: `step(dt)` snaps cleanly once settled and returns `false`,
/// allowing Windows `SetTimer` and Android `ALooper_pollOnce` to drop straight into deep sleep.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    /// Snappy micro-interaction spring (~150 ms settle): hover, press, button highlight.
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

    /// Crisp control spring (~200 ms settle): toggles, radio dots, sliders, mode pills.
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

    /// Smooth navigation spring (~260 ms settle): sliding tab indicator, drawers, toasts.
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

    /// Advance spring physics by `dt` seconds (clamped for tab-switch/resume stability).
    /// Returns `true` if still animating, `false` once settled.
    pub fn step(&mut self, dt_sec: f32) -> bool {
        if !self.is_moving() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        // Sub-step into <= 8 ms slices for unconditional numerical stability at any frame drop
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

/// Exponentially smoothed follower (ideal for VU meter attack/release and focus halos).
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

/// Smooth cubic ease-out for page entrances and fade transitions.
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
    fn color_tokens_convert_and_lerp_accurately() {
        let mid = palette::CANVAS.lerp(palette::ACCENT, 0.5);
        assert!(mid.r > palette::CANVAS.r && mid.r < palette::ACCENT.r);
        assert_eq!(palette::ACCENT.bgra(), 0xFF4C_6EF5);
        assert_eq!(palette::ACCENT.rgba(), 0xFFF5_6E4C);
        assert_eq!(palette::ACCENT.gdi(), 0x00F5_6E4C);
    }
}
