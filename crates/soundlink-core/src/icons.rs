//! Shared vector shapes: the Soundlink brand mark and every UI icon.
//!
//! Windows, Android and the `.ico` generator all sample these signed distance functions, so a glyph
//! has exactly one definition. Icons live in a `24 x 24` box and the brand badge in a `108 x 108` box.

use crate::design::Rgb;

/// The two brand colors. They never follow the light/dark mode, so the tray, taskbar, launcher and
/// in-app badges always look the same.
pub const BRAND_BG: Rgb = Rgb::new(37, 99, 235);
pub const BRAND_FG: Rgb = Rgb::new(255, 255, 255);
/// Takes the place of `BRAND_BG` on the tray icon while the sound is muted.
pub const BRAND_MUTED: Rgb = Rgb::new(107, 114, 128);

pub const BRAND_BOX: f32 = 108.0;
/// Corner radius of the badge relative to its side.
pub const BRAND_CORNER: f32 = 0.22;
pub const BRAND_STROKE: f32 = 9.4;
pub const BRAND_WAVE_STROKE: f32 = 5.4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Mic,
    MicMuted,
    Speaker,
    Phone,
    Monitor,
    Sliders,
    Pulse,
    WaveFilter,
    Gate,
    Limiter,
    Lossless,
    Bolt,
    Timer,
    Moon,
    VoiceDsp,
    Keyboard,
    TrayDock,
    WindowClose,
    Minimize,
    Close,
    AutoStart,
    Reconnect,
    Refresh,
    Download,
    ScreenOff,
    Theme,
    Globe,
    PinLock,
    Battery,
    Power,
    Play,
    Stop,
    Copy,
    Check,
    Plus,
    Previous,
    Next,
    /// Opens a list.
    Unfold,
    Wifi,
    Usb,
    Shield,
    Help,
    Hash,
    Trash,
    /// Turns back: undo and defaults.
    Undo,
    /// Opens in the browser.
    Link,
}

#[inline]
fn sqrt(v: f32) -> f32 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::{_mm_cvtss_f32, _mm_set_ss, _mm_sqrt_ss};
        _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(v)))
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use core::arch::aarch64::{vdup_n_f32, vget_lane_f32, vsqrt_f32};
        vget_lane_f32::<0>(vsqrt_f32(vdup_n_f32(v)))
    }
}

#[inline]
fn hypot(x: f32, y: f32) -> f32 {
    sqrt(x * x + y * y)
}

const fn sin_cos_deg(deg: f32) -> (f32, f32) {
    let mut a = (deg as f64) % 360.0;
    if a > 180.0 {
        a -= 360.0;
    } else if a < -180.0 {
        a += 360.0;
    }
    let x = a * core::f64::consts::PI / 180.0;
    let (mut sin, mut cos) = (0.0f64, 0.0f64);
    let mut term = 1.0f64;
    let mut n = 0u32;
    while n < 28 {
        match n % 4 {
            0 => cos += term,
            1 => sin += term,
            2 => cos -= term,
            _ => sin -= term,
        }
        n += 1;
        term = term * x / (n as f64);
    }
    (sin as f32, cos as f32)
}

/// Round-capped circular arc spanning clockwise from `a0` to `a1` degrees in y-down coordinates.
struct Arc {
    cx: f32,
    cy: f32,
    r: f32,
    half_w: f32,
    mid: (f32, f32),
    half: (f32, f32),
}

impl Arc {
    const fn new(cx: f32, cy: f32, r: f32, a0: f32, a1: f32, half_w: f32) -> Self {
        Self {
            cx,
            cy,
            r,
            half_w,
            mid: sin_cos_deg((a0 + a1) * 0.5),
            half: sin_cos_deg((a1 - a0) * 0.5),
        }
    }

    #[inline]
    fn sdf(&self, x: f32, y: f32) -> f32 {
        let (px, py) = (x - self.cx, y - self.cy);
        let (mid_sin, mid_cos) = self.mid;
        let (half_sin, half_cos) = self.half;
        let along = px * mid_cos + py * mid_sin;
        let across = (py * mid_cos - px * mid_sin).abs();
        let d = if half_cos * across > half_sin * along {
            hypot(along - self.r * half_cos, across - self.r * half_sin)
        } else {
            (hypot(px, py) - self.r).abs()
        };
        d - self.half_w
    }
}

#[inline]
fn seg(x: f32, y: f32, a: (f32, f32), b: (f32, f32), half_w: f32) -> f32 {
    let (pax, pay) = (x - a.0, y - a.1);
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6)).clamp(0.0, 1.0);
    hypot(pax - bax * h, pay - bay * h) - half_w
}

#[inline]
fn poly(x: f32, y: f32, pts: &[(f32, f32)], half_w: f32) -> f32 {
    pts.windows(2)
        .fold(f32::MAX, |d, p| d.min(seg(x, y, p[0], p[1], half_w)))
}

#[inline]
pub fn round_box(x: f32, y: f32, c: (f32, f32), half: (f32, f32), r: f32) -> f32 {
    let qx = (x - c.0).abs() - (half.0 - r);
    let qy = (y - c.1).abs() - (half.1 - r);
    hypot(qx.max(0.0), qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn disc(x: f32, y: f32, c: (f32, f32), r: f32) -> f32 {
    hypot(x - c.0, y - c.1) - r
}

#[inline]
fn ring(x: f32, y: f32, c: (f32, f32), r: f32) -> f32 {
    disc(x, y, c, r).abs() - STROKE
}

/// Half stroke width shared by every outline in the icon set.
const STROKE: f32 = 0.95;

/// Signed distance to `icon` in its `24 x 24` box.
pub fn icon_sdf(icon: Icon, x: f32, y: f32) -> f32 {
    let line = |a, b| seg(x, y, a, b, STROKE);
    let path = |pts: &[(f32, f32)]| poly(x, y, pts, STROKE);
    let frame = |c, half, r| round_box(x, y, c, half, r).abs() - STROKE;
    let bar = |cx: f32, cy: f32, hy: f32| round_box(x, y, (cx, cy), (1.1, hy), 1.1);
    match icon {
        Icon::Mic => round_box(x, y, (12.0, 8.6), (3.0, 5.2), 3.0)
            .min(const { Arc::new(12.0, 10.8, 5.6, 12.0, 168.0, STROKE) }.sdf(x, y))
            .min(line((12.0, 16.4), (12.0, 19.6)))
            .min(line((8.6, 19.6), (15.4, 19.6))),
        Icon::MicMuted => {
            let slash = seg(x, y, (4.6, 4.6), (19.4, 19.4), 1.1);
            icon_sdf(Icon::Mic, x, y).max(-(slash - 1.3)).min(slash)
        }
        Icon::Speaker => round_box(x, y, (6.0, 12.0), (2.2, 3.2), 1.0)
            .min(path(&[(8.0, 9.2), (11.8, 6.2), (11.8, 17.8), (8.0, 14.8)]))
            .min(const { Arc::new(12.0, 12.0, 4.2, -45.0, 45.0, STROKE) }.sdf(x, y))
            .min(const { Arc::new(12.0, 12.0, 7.4, -52.0, 52.0, STROKE) }.sdf(x, y)),
        Icon::Phone => frame((12.0, 12.0), (4.8, 7.8), 1.8).min(line((10.6, 16.6), (13.4, 16.6))),
        Icon::Monitor => frame((12.0, 10.2), (7.6, 5.2), 1.5)
            .min(line((12.0, 15.4), (12.0, 18.6)))
            .min(line((8.2, 19.0), (15.8, 19.0))),
        Icon::Sliders => line((4.5, 8.0), (19.5, 8.0))
            .min(line((4.5, 16.0), (19.5, 16.0)))
            .min(disc(x, y, (14.8, 8.0), 2.3))
            .min(disc(x, y, (9.2, 16.0), 2.3)),
        Icon::Pulse => path(&[
            (4.2, 12.0),
            (7.6, 12.0),
            (10.0, 6.2),
            (14.0, 17.8),
            (16.4, 12.0),
            (19.8, 12.0),
        ]),
        Icon::WaveFilter => bar(6.0, 12.0, 3.8)
            .min(bar(10.0, 12.0, 6.8))
            .min(bar(14.0, 12.0, 5.0))
            .min(bar(18.0, 12.0, 2.8)),
        Icon::Gate => line((4.5, 17.6), (19.5, 17.6))
            .min(bar(8.0, 11.6, 3.0))
            .min(bar(12.0, 9.6, 5.0))
            .min(bar(16.0, 12.4, 2.2)),
        Icon::Limiter => line((4.5, 5.4), (19.5, 5.4))
            .min(bar(8.0, 14.4, 4.2))
            .min(bar(12.0, 13.4, 5.2))
            .min(bar(16.0, 15.4, 3.2)),
        Icon::Lossless => path(&[
            (12.0, 19.2),
            (4.8, 10.2),
            (8.2, 5.4),
            (15.8, 5.4),
            (19.2, 10.2),
            (12.0, 19.2),
        ])
        .min(line((4.8, 10.2), (19.2, 10.2))),
        Icon::Bolt => path(&[
            (13.5, 4.5),
            (7.4, 12.6),
            (12.2, 12.6),
            (10.5, 19.5),
            (16.6, 11.4),
            (11.8, 11.4),
            (13.5, 4.5),
        ]),
        Icon::Timer => ring(x, y, (12.0, 12.0), 7.2).min(path(&[(12.0, 7.8), (12.0, 12.0), (15.0, 13.8)])),
        Icon::Moon => disc(x, y, (12.2, 12.0), 7.0).max(-disc(x, y, (15.6, 9.4), 5.6)),
        Icon::VoiceDsp => ring(x, y, (12.0, 12.0), 7.2)
            .min(round_box(x, y, (9.2, 12.0), (0.9, 2.4), 0.9))
            .min(round_box(x, y, (12.0, 12.0), (0.9, 4.0), 0.9))
            .min(round_box(x, y, (14.8, 12.0), (0.9, 2.8), 0.9)),
        Icon::Keyboard => {
            let key = |cx| round_box(x, y, (cx, 10.2), (0.95, 0.95), 0.4);
            frame((12.0, 12.0), (7.8, 5.2), 1.6)
                .min(key(8.2))
                .min(key(12.0))
                .min(key(15.8))
                .min(line((8.8, 14.0), (15.2, 14.0)))
        }
        Icon::TrayDock => path(&[(5.0, 14.5), (5.0, 18.5), (19.0, 18.5), (19.0, 14.5)])
            .min(line((12.0, 4.8), (12.0, 14.2)))
            .min(path(&[(8.5, 10.8), (12.0, 14.4), (15.5, 10.8)])),
        Icon::WindowClose => frame((12.0, 12.0), (7.4, 6.6), 1.8)
            .min(line((9.8, 9.8), (14.2, 14.2)))
            .min(line((14.2, 9.8), (9.8, 14.2))),
        Icon::Minimize => line((6.2, 12.0), (17.8, 12.0)),
        Icon::Close => line((6.2, 6.2), (17.8, 17.8)).min(line((17.8, 6.2), (6.2, 17.8))),
        Icon::AutoStart => ring(x, y, (12.0, 12.0), 7.2).min(path(&[
            (10.2, 8.8),
            (15.2, 12.0),
            (10.2, 15.2),
            (10.2, 8.8),
        ])),
        Icon::Reconnect => const { Arc::new(12.0, 12.0, 6.2, -155.0, -25.0, STROKE) }
            .sdf(x, y)
            .min(const { Arc::new(12.0, 12.0, 6.2, 25.0, 155.0, STROKE) }.sdf(x, y))
            .min(path(&[(17.8, 5.6), (17.6, 9.4), (13.9, 9.4)]))
            .min(path(&[(6.2, 18.4), (6.4, 14.6), (10.1, 14.6)])),
        Icon::Refresh => const { Arc::new(11.8, 12.6, 6.4, -46.0, 236.0, STROKE) }
            .sdf(x, y)
            .min(path(&[(16.6, 4.4), (16.3, 8.0), (12.7, 8.2)])),
        Icon::Download => line((12.0, 4.8), (12.0, 14.8))
            .min(path(&[(8.0, 11.0), (12.0, 15.0), (16.0, 11.0)]))
            .min(line((5.6, 19.0), (18.4, 19.0))),
        Icon::ScreenOff => {
            let slash = seg(x, y, (5.0, 5.0), (19.0, 19.0), 1.1);
            icon_sdf(Icon::Phone, x, y).max(-(slash - 1.3)).min(slash)
        }
        Icon::Theme => {
            let half = disc(x, y, (12.0, 12.0), 7.2).max(x - 12.0);
            ring(x, y, (12.0, 12.0), 7.2).min(half)
        }
        Icon::Globe => {
            let (dx, dy) = ((x - 12.0) * 2.1, y - 12.0);
            let meridian = (hypot(dx, dy) - 7.2).abs() / 2.1 - 0.75;
            ring(x, y, (12.0, 12.0), 7.2)
                .min(seg(x, y, (5.2, 12.0), (18.8, 12.0), 0.75))
                .min(meridian.max(disc(x, y, (12.0, 12.0), 7.2)))
        }
        Icon::PinLock => frame((12.0, 14.2), (5.8, 4.6), 1.4)
            .min(const { Arc::new(12.0, 8.8, 3.5, -180.0, 0.0, STROKE) }.sdf(x, y))
            .min(disc(x, y, (12.0, 14.2), 1.25)),
        Icon::Battery => frame((11.2, 12.0), (6.6, 4.2), 1.3)
            .min(round_box(x, y, (19.4, 12.0), (0.9, 1.8), 0.6))
            .min(round_box(x, y, (9.6, 12.0), (3.0, 1.8), 0.5)),
        Icon::Power => const { Arc::new(12.0, 12.8, 6.4, -52.0, 232.0, STROKE) }
            .sdf(x, y)
            .min(line((12.0, 4.8), (12.0, 11.5))),
        Icon::Play => path(&[(7.8, 5.8), (17.0, 12.0), (7.8, 18.2), (7.8, 5.8)]),
        Icon::Stop => round_box(x, y, (12.0, 12.0), (5.4, 5.4), 1.7),
        Icon::Copy => frame((14.0, 14.0), (4.6, 5.0), 1.4).min(path(&[(6.2, 14.8), (6.2, 6.2), (14.2, 6.2)])),
        Icon::Previous => path(&[(14.8, 5.8), (9.2, 12.0), (14.8, 18.2)]),
        Icon::Next => path(&[(9.2, 5.8), (14.8, 12.0), (9.2, 18.2)]),
        Icon::Unfold => path(&[(5.8, 9.2), (12.0, 14.8), (18.2, 9.2)]),
        Icon::Check => poly(x, y, &[(5.6, 12.4), (10.2, 16.8), (18.6, 7.6)], 1.2),
        Icon::Plus => seg(x, y, (6.0, 12.0), (18.0, 12.0), 1.2).min(seg(x, y, (12.0, 6.0), (12.0, 18.0), 1.2)),
        Icon::Wifi => disc(x, y, (12.0, 16.3), 1.4)
            .min(const { Arc::new(12.0, 16.3, 4.8, -135.0, -45.0, STROKE) }.sdf(x, y))
            .min(const { Arc::new(12.0, 16.3, 9.0, -135.0, -45.0, STROKE) }.sdf(x, y)),
        Icon::Usb => line((12.0, 4.8), (12.0, 18.0))
            .min(path(&[(7.8, 9.6), (7.8, 11.4), (12.0, 14.6), (16.2, 11.4), (16.2, 9.6)]))
            .min(disc(x, y, (12.0, 18.4), 1.7)),
        Icon::Help => ring(x, y, (12.0, 12.0), 7.8)
            .min(const { Arc::new(12.0, 10.2, 2.3, -175.0, 65.0, STROKE) }.sdf(x, y))
            .min(line((12.0, 12.7), (12.0, 13.2)))
            .min(disc(x, y, (12.0, 15.9), 1.2)),
        Icon::Hash => line((10.2, 5.2), (8.6, 18.8))
            .min(line((15.4, 5.2), (13.8, 18.8)))
            .min(line((5.8, 9.6), (18.6, 9.6)))
            .min(line((5.4, 14.4), (18.2, 14.4))),
        Icon::Trash => line((5.4, 7.2), (18.6, 7.2))
            .min(path(&[(9.4, 7.2), (9.4, 4.9), (14.6, 4.9), (14.6, 7.2)]))
            .min(path(&[(7.0, 7.2), (7.7, 19.1), (16.3, 19.1), (17.0, 7.2)]))
            .min(line((10.3, 10.8), (10.3, 15.4)))
            .min(line((13.7, 10.8), (13.7, 15.4))),
        Icon::Undo => icon_sdf(Icon::Refresh, 24.0 - x, y),
        Icon::Link => path(&[(10.2, 6.4), (5.8, 6.4), (5.8, 18.2), (17.6, 18.2), (17.6, 13.8)])
            .min(line((11.2, 12.8), (18.2, 5.8)))
            .min(path(&[(13.4, 5.4), (18.6, 5.4), (18.6, 10.6)])),
        Icon::Shield => path(&[
            (12.0, 4.4),
            (18.2, 6.9),
            (17.2, 13.8),
            (12.0, 19.6),
            (6.8, 13.8),
            (5.8, 6.9),
            (12.0, 4.4),
        ]),
    }
}

/// Transport icon used wherever an address is listed.
pub fn transport_icon(kind: &str) -> Icon {
    match kind {
        "USB" => Icon::Usb,
        "VPN" => Icon::Shield,
        _ => Icon::Wifi,
    }
}

const MARK_ANGLE: f32 = core::f32::consts::FRAC_1_SQRT_2;
const MARK_HOOK: [(f32, f32); 3] = [(-11.5, -4.5), (-6.5, -13.0), (14.0, -13.0)];
const MARK_BEND: (f32, f32, f32, f32) = (14.0, 13.0, -90.0, 45.0);
const MARK_WAVE: (f32, f32, f32, f32) = (14.0, 23.8, -112.0, -18.0);

fn mark_half(u: f32, v: f32) -> f32 {
    poly(u, v, &MARK_HOOK, BRAND_STROKE * 0.5)
        .min(const { Arc::new(MARK_BEND.0, 0.0, MARK_BEND.1, MARK_BEND.2, MARK_BEND.3, BRAND_STROKE * 0.5) }.sdf(u, v))
        .min(const { Arc::new(MARK_WAVE.0, 0.0, MARK_WAVE.1, MARK_WAVE.2, MARK_WAVE.3, BRAND_WAVE_STROKE * 0.5) }.sdf(u, v))
}

/// Signed distance to the "Mobius Flow" mark in the `108 x 108` badge box.
pub fn brand_mark_sdf(x: f32, y: f32) -> f32 {
    let (dx, dy) = (x - BRAND_BOX * 0.5, y - BRAND_BOX * 0.5);
    let (u, v) = ((dx - dy) * MARK_ANGLE, (dx + dy) * MARK_ANGLE);
    mark_half(u, v).min(mark_half(-u, -v))
}

/// Signed distance to the full-bleed rounded badge in the `108 x 108` box.
pub fn brand_badge_sdf(x: f32, y: f32) -> f32 {
    let half = BRAND_BOX * 0.5;
    round_box(x, y, (half, half), (half, half), BRAND_BOX * BRAND_CORNER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::format;
    use std::string::String;

    const ALL: [Icon; 46] = [
        Icon::Mic, Icon::MicMuted, Icon::Speaker, Icon::Phone, Icon::Monitor, Icon::Sliders, Icon::Pulse,
        Icon::WaveFilter, Icon::Gate, Icon::Limiter, Icon::Lossless, Icon::Bolt, Icon::Timer, Icon::Moon,
        Icon::VoiceDsp, Icon::Keyboard, Icon::TrayDock, Icon::WindowClose, Icon::Minimize, Icon::Close,
        Icon::AutoStart,
        Icon::Reconnect, Icon::Refresh, Icon::Download, Icon::ScreenOff, Icon::Theme, Icon::Globe, Icon::PinLock,
        Icon::Battery, Icon::Power, Icon::Play, Icon::Stop, Icon::Copy, Icon::Check, Icon::Plus,
        Icon::Previous, Icon::Next, Icon::Unfold, Icon::Wifi,
        Icon::Usb, Icon::Shield, Icon::Help, Icon::Hash, Icon::Trash, Icon::Undo, Icon::Link,
    ];

    #[test]
    fn arc_matches_trigonometric_definition() {
        let arc = Arc::new(12.0, 11.0, 6.0, -52.0, 232.0, 1.0);
        for i in 0..24 {
            for j in 0..24 {
                let (x, y) = (i as f32 + 0.5, j as f32 + 0.5);
                let ang = (y - 11.0).atan2(x - 12.0).to_degrees();
                let inside = [ang - 360.0, ang, ang + 360.0].iter().any(|a| (-52.0..=232.0).contains(a));
                let cap = |deg: f32| {
                    let r = deg.to_radians();
                    (x - (12.0 + 6.0 * r.cos())).hypot(y - (11.0 + 6.0 * r.sin()))
                };
                let want = if inside {
                    ((x - 12.0).hypot(y - 11.0) - 6.0).abs()
                } else {
                    cap(-52.0).min(cap(232.0))
                } - 1.0;
                assert!((arc.sdf(x, y) - want).abs() < 1e-3, "({x}, {y})");
            }
        }
    }

    #[test]
    fn icons_are_centered_and_fill_the_box_evenly() {
        let mut off = std::vec::Vec::new();
        for icon in ALL {
            let (mut x0, mut x1, mut y0, mut y1) = (24.0f32, 0.0f32, 24.0f32, 0.0f32);
            for i in 0..240 {
                for j in 0..240 {
                    let (x, y) = (i as f32 * 0.1 + 0.05, j as f32 * 0.1 + 0.05);
                    if icon_sdf(icon, x, y) <= 0.0 {
                        (x0, x1) = (x0.min(x), x1.max(x));
                        (y0, y1) = (y0.min(y), y1.max(y));
                    }
                }
            }
            let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            let extent = (x1 - x0).max(y1 - y0);
            let centered = (cx - 12.0).abs() <= 0.6 && (cy - 12.0).abs() <= 0.6;
            let sized = (13.0..=17.5).contains(&extent) || icon == Icon::Stop;
            if !centered || !sized {
                off.push(format!("{icon:?}: center ({cx:.2}, {cy:.2}), extent {extent:.2}"));
            }
        }
        assert!(off.is_empty(), "{off:#?}");
    }

    fn android_paths() -> [String; 4] {
        let map = |sign: f32, u: f32, v: f32| {
            let (u, v) = (u * sign, v * sign);
            (54.0 + (u + v) * MARK_ANGLE, 54.0 + (v - u) * MARK_ANGLE)
        };
        let on_arc = |arc: (f32, f32, f32, f32), deg: f32| {
            (arc.0 + arc.1 * deg.to_radians().cos(), arc.1 * deg.to_radians().sin())
        };
        let hook = |sign: f32| {
            let p: std::vec::Vec<_> = MARK_HOOK.iter().map(|&(u, v)| map(sign, u, v)).collect();
            let e = on_arc(MARK_BEND, MARK_BEND.3);
            let e = map(sign, e.0, e.1);
            format!(
                "M{:.2},{:.2}L{:.2},{:.2}L{:.2},{:.2}A{r},{r} 0 0,1 {:.2},{:.2}",
                p[0].0, p[0].1, p[1].0, p[1].1, p[2].0, p[2].1, e.0, e.1, r = MARK_BEND.1
            )
        };
        let wave = |sign: f32| {
            let (a, b) = (on_arc(MARK_WAVE, MARK_WAVE.2), on_arc(MARK_WAVE, MARK_WAVE.3));
            let (a, b) = (map(sign, a.0, a.1), map(sign, b.0, b.1));
            format!("M{:.2},{:.2}A{r},{r} 0 0,1 {:.2},{:.2}", a.0, a.1, b.0, b.1, r = MARK_WAVE.1)
        };
        [hook(1.0), wave(1.0), hook(-1.0), wave(-1.0)]
    }

    #[test]
    fn android_launcher_icon_matches_brand_mark() {
        let fg = include_str!("../../../android/res/drawable/ic_launcher_fg.xml");
        let bg = include_str!("../../../android/res/drawable/ic_launcher_bg.xml");
        for path in android_paths() {
            assert!(fg.contains(&path), "missing path {path}");
        }
        let hex = |c: Rgb| format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b);
        assert_eq!(fg.matches(&hex(BRAND_FG)).count(), 4);
        assert!(bg.contains(&hex(BRAND_BG)));
        assert_eq!(fg.matches(&format!("strokeWidth=\"{BRAND_STROKE}\"")).count(), 2);
        assert_eq!(fg.matches(&format!("strokeWidth=\"{BRAND_WAVE_STROKE}\"")).count(), 2);
    }
}
