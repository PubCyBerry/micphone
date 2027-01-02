//! Components drawn the same way by both apps: colors by role and state, switches, sliders, level meters.

use crate::design::{Rgb, ThemeColors};
use crate::icons::Icon;
use crate::motion::LevelMeter;

/// Device pixel rectangle, right and bottom exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub const fn w(&self) -> i32 {
        self.x1 - self.x0
    }

    pub const fn h(&self) -> i32 {
        self.y1 - self.y0
    }

    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }

    pub const fn offset(self, dx: i32, dy: i32) -> Self {
        Self::new(self.x0 + dx, self.y0 + dy, self.x1 + dx, self.y1 + dy)
    }

    pub const fn inset(self, by: i32) -> Self {
        Self::new(self.x0 + by, self.y0 + by, self.x1 - by, self.y1 - by)
    }
}

/// An option as its row presents it. `about` has one sentence per line and is empty when the label says it all.
#[derive(Clone, Copy, Debug)]
pub struct Topic {
    pub icon: Icon,
    pub label: &'static str,
    pub about: &'static str,
}

/// Primitives a platform provides.
pub trait Canvas {
    fn round_rect(&mut self, rc: Rect, fill: Rgb, border: Rgb, radius: f32, opacity: f32);
    fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, opacity: f32);
}

/// Fades everything already drawn in `rc` into the flat color behind it. Applied once per group,
/// this gives all of its parts the same opacity.
pub fn veil(cv: &mut impl Canvas, rc: Rect, backdrop: Rgb, opacity: f32) {
    if opacity < 0.996 {
        cv.round_rect(rc, backdrop, backdrop, 0.0, 1.0 - opacity.max(0.0));
    }
}

/// Fill, border and content color of a control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub fill: Rgb,
    pub border: Rgb,
    pub ink: Rgb,
}

impl Look {
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            fill: self.fill.lerp(other.fill, t),
            border: self.border.lerp(other.border, t),
            ink: self.ink.lerp(other.ink, t),
        }
    }
}

/// Role of a button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    /// Only an icon on the title bar until the pointer is on it.
    Ghost,
    /// Only an icon on a list entry until it is touched.
    Quiet,
    Primary,
    Live,
    Warn,
    Danger,
}

impl Tone {
    pub fn look(self, th: &ThemeColors, hover: f32, press: f32) -> Look {
        let flat = |fill: Rgb, ink: Rgb| Look { fill, border: fill, ink };
        let soft = |fill: Rgb, ink: Rgb| flat(fill.lerp(ink, hover * 0.10 + press * 0.16), ink);
        let quiet = |base: Rgb| {
            let fill = base.lerp(th.subtle_hover, hover).lerp(th.subtle_pressed, press);
            flat(fill, th.text_secondary.lerp(th.text_primary, hover.max(press)))
        };
        match self {
            Tone::Neutral => flat(th.subtle.lerp(th.subtle_hover, hover).lerp(th.subtle_pressed, press), th.text_primary),
            Tone::Ghost => quiet(th.chrome),
            Tone::Quiet => quiet(th.well),
            Tone::Primary => flat(th.accent.lerp(th.accent_hover, hover).lerp(th.accent_pressed, press), th.accent_on),
            Tone::Live => soft(th.live_soft, th.live_text),
            Tone::Warn => soft(th.warn_soft, th.warn),
            Tone::Danger => soft(th.danger_soft, th.danger),
        }
    }
}

/// State of the audio link. Green means the other side answers, amber that the microphone is muted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Idle,
    /// Started, no answer yet.
    Connecting,
    Live,
    /// Connected, sending nothing during silence.
    Quiet,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkColors {
    pub fill: Rgb,
    pub on: Rgb,
    pub soft: Rgb,
    pub glow: Rgb,
    pub text: Rgb,
}

impl LinkState {
    pub fn is_linked(self) -> bool {
        !matches!(self, LinkState::Idle | LinkState::Connecting)
    }

    pub fn colors(self, th: &ThemeColors) -> LinkColors {
        match self {
            LinkState::Idle => LinkColors {
                fill: th.accent,
                on: th.accent_on,
                soft: th.accent_soft,
                glow: th.accent_glow,
                text: th.text_secondary,
            },
            LinkState::Connecting => LinkColors { text: th.accent_text, ..LinkState::Idle.colors(th) },
            LinkState::Live | LinkState::Quiet => {
                LinkColors { fill: th.live, on: th.live_on, soft: th.live_soft, glow: th.live_glow, text: th.live_text }
            }
            LinkState::Muted => {
                LinkColors { fill: th.warn, on: th.canvas, soft: th.warn_soft, glow: th.warn_soft, text: th.warn }
            }
        }
    }

    /// Status chip: neutral while idle. `ink` is the color of its dot.
    pub fn chip(self, th: &ThemeColors) -> Look {
        let flat = |fill: Rgb, ink: Rgb| Look { fill, border: fill, ink };
        match self {
            LinkState::Idle => flat(th.subtle, th.text_tertiary),
            LinkState::Connecting => flat(th.accent_soft, th.accent),
            LinkState::Live | LinkState::Quiet => flat(th.live_soft, th.live),
            LinkState::Muted => flat(th.warn_soft, th.warn),
        }
    }
}

/// `pos` runs from 0 (off) to 1 (on).
pub fn toggle(cv: &mut impl Canvas, rc: Rect, pos: f32, hover: f32, th: &ThemeColors) {
    let (pos, h) = (pos.clamp(0.0, 1.0), rc.h() as f32);
    let fill = th.off.lerp(th.border_hover, hover).lerp(th.accent.lerp(th.accent_hover, hover), pos);
    cv.round_rect(rc, fill, fill, h * 0.5, 1.0);
    let cx = rc.x0 as f32 + h * 0.5 + (rc.w() as f32 - h) * pos;
    cv.circle(cx, (rc.y0 + rc.y1) as f32 * 0.5, h * 0.38, th.knob, 1.0);
}

/// `travel` is the range of the knob center. The track extends past it by the knob radius, so the knob
/// never leaves its column. `grip` runs from 0 to 1 while the knob is held.
pub fn slider(cv: &mut impl Canvas, travel: Rect, frac: f32, knob_r: f32, grip: f32, th: &ThemeColors) {
    let cy = (travel.y0 + travel.y1) / 2;
    let half = (knob_r * 0.3 + 0.5) as i32;
    let ext = (knob_r + 0.5) as i32;
    let x = travel.x0 + (travel.w() as f32 * frac.clamp(0.0, 1.0) + 0.5) as i32;
    let track = Rect::new(travel.x0 - ext, cy - half, travel.x1 + ext, cy + half);
    cv.round_rect(track, th.subtle, th.subtle, half as f32, 1.0);
    cv.round_rect(Rect { x1: x, ..track }, th.accent, th.accent, half as f32, 1.0);
    let (cx, cy) = (x as f32, cy as f32);
    cv.circle(cx, cy, knob_r * (1.0 + grip * 0.75), th.accent, 0.22 * grip);
    cv.circle(cx, cy, knob_r, th.accent, 1.0);
    cv.circle(cx, cy, knob_r * 0.64, th.knob, 1.0);
}

/// Row of bars that fills `rc`. `unit` is the number of device pixels per logical pixel.
pub fn level_meter(cv: &mut impl Canvas, rc: Rect, segments: i32, meter: &LevelMeter, unit: f32, th: &ThemeColors) {
    const WARN_FROM: f32 = 0.70;
    const DANGER_FROM: f32 = 0.87;
    let gap = ((3.0 * unit + 0.5) as i32).max(1);
    let seg_w = ((rc.w() - (segments - 1) * gap) / segments).max(2);
    let count = |level: f32| (level * segments as f32 + 0.5) as i32;
    let lit = count(meter.level);
    let peak = if meter.peak > 0.03 { (count(meter.peak) - 1).clamp(0, segments - 1) } else { -1 };
    for i in 0..segments {
        let at = i as f32 / segments as f32;
        let color = match () {
            _ if i >= lit && i != peak => th.subtle,
            _ if at >= DANGER_FROM => th.danger,
            _ if at >= WARN_FROM => th.warn,
            _ => th.live,
        };
        // Pixels that are left over go between the bars, so that the first and the last one touch the edges.
        let x = rc.x0 + (i * (rc.w() - seg_w) + (segments - 1) / 2) / (segments - 1);
        cv.round_rect(Rect::new(x, rc.y0, x + seg_w, rc.y1), color, color, 2.0 * unit, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::design::{THEME_DARK, THEME_LIGHT};
    use std::vec::Vec;

    #[derive(Default)]
    struct Recorder(Vec<(Rect, Rgb)>);

    impl Canvas for Recorder {
        fn round_rect(&mut self, rc: Rect, fill: Rgb, _: Rgb, _: f32, _: f32) {
            self.0.push((rc, fill));
        }
        fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, opacity: f32) {
            if opacity > 0.0 {
                self.0.push((Rect::new((cx - r) as i32, (cy - r) as i32, (cx + r) as i32, (cy + r) as i32), color));
            }
        }
    }

    #[test]
    fn controls_stay_inside_their_column() {
        for frac in [0.0, 0.37, 1.0] {
            let mut cv = Recorder::default();
            slider(&mut cv, Rect::new(20, 0, 180, 40), frac, 10.0, 0.0, &THEME_LIGHT);
            assert!(cv.0.iter().all(|(rc, _)| rc.x0 >= 10 && rc.x1 <= 190), "{:?}", cv.0);
            let mut cv = Recorder::default();
            toggle(&mut cv, Rect::new(0, 0, 48, 26), frac, 0.0, &THEME_LIGHT);
            assert!(cv.0.iter().all(|(rc, _)| rc.x0 >= 0 && rc.x1 <= 48));
        }
    }

    #[test]
    fn meter_fills_its_row_and_colors_by_level() {
        for (segments, width, unit) in [(30, 888, 3.0), (36, 822, 1.5), (36, 548, 1.0)] {
            let mut cv = Recorder::default();
            let mut meter = LevelMeter::default();
            (meter.level, meter.peak) = (1.0, 1.0);
            level_meter(&mut cv, Rect::new(0, 0, width, 60), segments, &meter, unit, &THEME_DARK);
            let bars = &cv.0;
            assert_eq!(bars.len(), segments as usize);
            assert_eq!((bars[0].0.x0, bars[bars.len() - 1].0.x1), (0, width));
            assert_eq!((bars[0].1, bars[bars.len() - 1].1), (THEME_DARK.live, THEME_DARK.danger));
        }
    }
}
