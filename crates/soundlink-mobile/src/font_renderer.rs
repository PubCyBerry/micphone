//! Ultra-Fast Theme-Aware RGBA8888 SDF Anti-Aliased Canvas + Vector Icon Library + Clipping for Android 13+.
//!
//! - Handwritten AArch64 NEON SIMD scanline fills (`fill_rgba_u32_asm`) for opaque spans
//! - Fixed-point integer alpha blending across flat interior spans (zero `sqrt()` over >95% of pixels -> <4 ms/frame @ 1080p)
//! - Vertical clip region (`clip_y0..clip_y1`) for smooth scrolled cards under fixed header & navigation chrome

use soundlink_core::asm_dsp::fill_rgba_u32_asm;
use soundlink_core::design::{Rgb, ThemeColors};

use crate::ttf::TtfFont;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MobIcon {
    Mic,
    MicMuted,
    StopSquare,
    Monitor,
    KeypadGrid,
    Check,
    Plus,
    Sliders,
    WaveFilter,
    Keyboard,
    Lossless,
    Bolt,
    Moon,
    VoiceDsp,
    AutoStart,
    RemotePc,
    ScreenLock,
    ThemePalette,
    Globe,
    PinLock,
    Battery,
    Wifi,
    Usb,
    Vpn,
}

#[inline]
fn blend_rgba_u8(dst: u32, src: u32, a: u32) -> u32 {
    if a == 0 {
        return dst;
    }
    if a >= 255 {
        return src;
    }
    let inv = 255 - a;
    let dr = dst & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = (dst >> 16) & 0xFF;
    let sr = src & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = (src >> 16) & 0xFF;
    let r = (sr * a + dr * inv + 127) / 255;
    let g = (sg * a + dg * inv + 127) / 255;
    let b = (sb * a + db * inv + 127) / 255;
    0xFF00_0000 | (b << 16) | (g << 8) | r
}

#[inline]
fn blend_rgba(dst: u32, src: u32, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    blend_rgba_u8(dst, src, a)
}

#[inline]
fn fill_span_rgba_alpha(dst: &mut [u32], src: u32, a_u8: u32) {
    if a_u8 >= 254 {
        fill_rgba_u32_asm(dst, src);
        return;
    }
    if a_u8 == 0 {
        return;
    }
    let inv = 256 - a_u8;
    let sr_a = (src & 0xFF) * a_u8;
    let sg_a = ((src >> 8) & 0xFF) * a_u8;
    let sb_a = ((src >> 16) & 0xFF) * a_u8;
    for p in dst.iter_mut() {
        let d = *p;
        let r = (sr_a + (d & 0xFF) * inv + 128) >> 8;
        let g = (sg_a + ((d >> 8) & 0xFF) * inv + 128) >> 8;
        let b = (sb_a + ((d >> 16) & 0xFF) * inv + 128) >> 8;
        *p = 0xFF00_0000 | (b << 16) | (g << 8) | r;
    }
}

#[derive(Clone, Copy)]
pub struct UiRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl UiRect {
    #[inline]
    pub const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    #[inline]
    pub const fn w(&self) -> i32 {
        self.x1 - self.x0
    }
    #[inline]
    pub const fn h(&self) -> i32 {
        self.y1 - self.y0
    }
    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
    #[inline]
    pub const fn offset(self, dx: i32, dy: i32) -> Self {
        Self {
            x0: self.x0 + dx,
            y0: self.y0 + dy,
            x1: self.x1 + dx,
            y1: self.y1 + dy,
        }
    }
    #[inline]
    pub const fn inset(self, p: i32) -> Self {
        Self {
            x0: self.x0 + p,
            y0: self.y0 + p,
            x1: self.x1 - p,
            y1: self.y1 - p,
        }
    }
}

pub struct FrameCanvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub clip_y0: i32,
    pub clip_y1: i32,
}

impl<'a> FrameCanvas<'a> {
    #[inline]
    pub fn set_clip_y(&mut self, y0: i32, y1: i32) {
        self.clip_y0 = y0.clamp(0, self.height);
        self.clip_y1 = y1.clamp(self.clip_y0, self.height);
    }

    #[inline]
    pub fn reset_clip_y(&mut self) {
        self.clip_y0 = 0;
        self.clip_y1 = self.height;
    }

    pub fn clear(&mut self, color: Rgb) {
        fill_rgba_u32_asm(self.pixels, color.rgba());
    }

    pub fn fill_rect(&mut self, rc: UiRect, color: Rgb) {
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(self.clip_y0, self.clip_y1);
        let y1 = rc.y1.clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let c = color.rgba();
        let span = (x1 - x0) as usize;
        for y in y0..y1 {
            let off = (y as usize) * (self.stride as usize) + (x0 as usize);
            if off + span <= self.pixels.len() {
                fill_rgba_u32_asm(&mut self.pixels[off..off + span], c);
            }
        }
    }

    pub fn fill_round_card(&mut self, rc: UiRect, fill: Rgb, border: Rgb, radius: f32) {
        self.fill_round_card_alpha(rc, fill, border, radius, 1.0);
    }

    /// Corner-only SDF rounded card: zero `sqrt()` across interior spans even when semi-transparent.
    pub fn fill_round_card_alpha(&mut self, rc: UiRect, fill: Rgb, border: Rgb, radius: f32, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(self.clip_y0, self.clip_y1);
        let y1 = rc.y1.clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let cx = (rc.x0 + rc.x1) as f32 * 0.5;
        let cy = (rc.y0 + rc.y1) as f32 * 0.5;
        let hx = (rc.w() as f32 * 0.5).max(1.0);
        let hy = (rc.h() as f32 * 0.5).max(1.0);
        let r = radius.min(hx).min(hy).max(2.0);
        let bx = hx - r;
        let by = hy - r;
        let bw = 2.0f32;
        let has_border = border != fill;
        let fill_c = fill.rgba();
        let border_c = border.rgba();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;

        let cpad = (r.ceil() as i32) + 3;
        let mid_y0 = (rc.y0 + cpad).clamp(y0, y1);
        let mid_y1 = (rc.y1 - cpad).clamp(mid_y0, y1);
        let mid_x0 = (rc.x0 + cpad).clamp(x0, x1);
        let mid_x1 = (rc.x1 - cpad).clamp(mid_x0, x1);
        let edge_x0 = (rc.x0 + 3).clamp(x0, x1);
        let edge_x1 = (rc.x1 - 3).clamp(edge_x0, x1);

        let eval_sdf = |px_arr: &mut [u32], row: usize, x: i32, py: f32, py_pos: f32| {
            let px = (x as f32 + 0.5 - cx).abs() - bx;
            let px_pos = px.max(0.0);
            let d = (px_pos * px_pos + py_pos * py_pos).sqrt() + px.max(py).min(0.0) - r;
            if d <= -(bw + 0.8) {
                let idx = row + (x as usize);
                px_arr[idx] = if op_u8 >= 254 {
                    fill_c
                } else {
                    blend_rgba_u8(px_arr[idx], fill_c, op_u8)
                };
            } else if d < 0.8 {
                let outer = (0.5 - d).clamp(0.0, 1.0) * opacity;
                let col = if has_border {
                    blend_rgba(border_c, fill_c, (-bw - d).clamp(0.0, 1.0))
                } else {
                    fill_c
                };
                let idx = row + (x as usize);
                px_arr[idx] = blend_rgba(px_arr[idx], col, outer);
            }
        };

        for y in y0..y1 {
            let row_base = (y as usize) * (self.stride as usize);
            if y >= mid_y0 && y < mid_y1 {
                if edge_x1 > edge_x0 {
                    let off = row_base + (edge_x0 as usize);
                    let span = (edge_x1 - edge_x0) as usize;
                    if off + span <= self.pixels.len() {
                        fill_span_rgba_alpha(&mut self.pixels[off..off + span], fill_c, op_u8);
                    }
                }
                let py = (y as f32 + 0.5 - cy).abs() - by;
                let py_pos = py.max(0.0);
                for x in x0..edge_x0 {
                    eval_sdf(self.pixels, row_base, x, py, py_pos);
                }
                for x in edge_x1..x1 {
                    eval_sdf(self.pixels, row_base, x, py, py_pos);
                }
            } else {
                let py = (y as f32 + 0.5 - cy).abs() - by;
                let py_pos = py.max(0.0);
                for x in x0..mid_x0 {
                    eval_sdf(self.pixels, row_base, x, py, py_pos);
                }
                if mid_x1 > mid_x0 {
                    let off = row_base + (mid_x0 as usize);
                    let span = (mid_x1 - mid_x0) as usize;
                    if off + span <= self.pixels.len() {
                        let d = py - r;
                        if d <= -(bw + 0.8) {
                            fill_span_rgba_alpha(&mut self.pixels[off..off + span], fill_c, op_u8);
                        } else if d < 0.8 {
                            let outer = (0.5 - d).clamp(0.0, 1.0) * opacity;
                            let col = if has_border {
                                blend_rgba(border_c, fill_c, (-bw - d).clamp(0.0, 1.0))
                            } else {
                                fill_c
                            };
                            let ca = (outer * 255.0 + 0.5) as u32;
                            fill_span_rgba_alpha(&mut self.pixels[off..off + span], col, ca);
                        }
                    }
                }
                for x in mid_x1..x1 {
                    eval_sdf(self.pixels, row_base, x, py, py_pos);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgb) {
        self.fill_circle_alpha(cx, cy, r, color, 1.0);
    }

    pub fn fill_circle_alpha(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, opacity: f32) {
        if opacity <= 0.01 || r <= 0.4 {
            return;
        }
        let x0 = ((cx - r - 1.5).floor() as i32).clamp(0, self.width);
        let x1 = ((cx + r + 1.5).ceil() as i32).clamp(0, self.width);
        let y0 = ((cy - r - 1.5).floor() as i32).clamp(self.clip_y0, self.clip_y1);
        let y1 = ((cy + r + 1.5).ceil() as i32).clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let c = color.rgba();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let inner_r = (r - 0.8).max(0.0);
        let inner_r2 = inner_r * inner_r;
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let dy2 = dy * dy;
            let row = (y as usize) * (self.stride as usize);
            if dy2 < inner_r2 {
                let half_chord = (inner_r2 - dy2).sqrt();
                let ix0 = ((cx - half_chord).ceil() as i32).clamp(x0, x1);
                let ix1 = ((cx + half_chord).floor() as i32).clamp(ix0, x1);
                if ix1 > ix0 {
                    let off = row + (ix0 as usize);
                    let span = (ix1 - ix0) as usize;
                    if off + span <= self.pixels.len() {
                        fill_span_rgba_alpha(&mut self.pixels[off..off + span], c, op_u8);
                    }
                }
                for x in (x0..ix0).chain(ix1..x1) {
                    let dx = (x as f32 + 0.5) - cx;
                    let d = (dx * dx + dy2).sqrt() - r;
                    if d < 0.8 {
                        let idx = row + (x as usize);
                        self.pixels[idx] = blend_rgba(self.pixels[idx], c, (0.5 - d) * opacity);
                    }
                }
            } else {
                for x in x0..x1 {
                    let dx = (x as f32 + 0.5) - cx;
                    let d = (dx * dx + dy2).sqrt() - r;
                    if d < 0.8 {
                        let idx = row + (x as usize);
                        self.pixels[idx] = blend_rgba(self.pixels[idx], c, (0.5 - d) * opacity);
                    }
                }
            }
        }
    }

    pub fn circle_ring(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, color: Rgb, opacity: f32) {
        if opacity <= 0.01 || r <= 0.4 {
            return;
        }
        let x0 = ((cx - r - stroke - 2.0).floor() as i32).clamp(0, self.width);
        let x1 = ((cx + r + stroke + 2.0).ceil() as i32).clamp(0, self.width);
        let y0 = ((cy - r - stroke - 2.0).floor() as i32).clamp(self.clip_y0, self.clip_y1);
        let y1 = ((cy + r + stroke + 2.0).ceil() as i32).clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let c = color.rgba();
        let half_s = stroke * 0.5;
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let dy2 = dy * dy;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = ((dx * dx + dy2).sqrt() - r).abs() - half_s;
                if d < 0.8 {
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], c, (0.5 - d).clamp(0.0, 1.0) * opacity);
                }
            }
        }
    }

    pub fn draw_divider(&mut self, x0: i32, x1: i32, y: i32, color: Rgb) {
        self.fill_rect(UiRect::new(x0, y, x1, y + 2), color);
    }

    pub fn toggle_switch(&mut self, rc: UiRect, pos: f32, th: &ThemeColors, opacity: f32) {
        let p = pos.clamp(0.0, 1.0);
        let h = rc.h() as f32;
        let bg = th.subtle.lerp(th.accent, p);
        let bd = th.border.lerp(th.accent, p);
        self.fill_round_card_alpha(rc, bg, bd, h * 0.5, opacity);
        let cy = (rc.y0 + rc.y1) as f32 * 0.5;
        let cx_off = rc.x0 as f32 + h * 0.5;
        let cx_on = rc.x1 as f32 - h * 0.5;
        let cx = cx_off + (cx_on - cx_off) * p;
        let knob_c = th.knob.lerp(th.accent_on, if th.accent.r > 220 && th.accent.g > 220 { p } else { 0.0 });
        self.fill_circle_alpha(cx, cy, h * 0.36, knob_c, opacity);
    }

    pub fn slider(&mut self, rc: UiRect, frac: f32, accent: Rgb, halo_t: f32, th: &ThemeColors, opacity: f32) {
        let f = frac.clamp(0.0, 1.0);
        let cy = (rc.y0 + rc.y1) / 2;
        let th_px = (rc.h() / 5).max(8);
        let track = UiRect::new(rc.x0, cy - th_px / 2, rc.x1, cy + th_px / 2);
        self.fill_round_card_alpha(track, th.well, th.border, (th_px as f32) * 0.5, opacity);
        let thumb_x = rc.x0 + (((rc.w() as f32) * f) as i32);
        if thumb_x > rc.x0 + th_px {
            let filled = UiRect::new(rc.x0, cy - th_px / 2, thumb_x, cy + th_px / 2);
            self.fill_round_card_alpha(filled, accent, accent, (th_px as f32) * 0.5, opacity);
        }
        let tr = (rc.h() as f32 * 0.33).clamp(14.0, 25.0);
        if halo_t > 0.02 {
            self.fill_circle_alpha(thumb_x as f32, cy as f32, tr + halo_t * tr * 0.75, accent, 0.24 * halo_t * opacity);
        }
        self.fill_circle_alpha(thumb_x as f32, cy as f32, tr + halo_t * 2.5, th.knob, opacity);
        self.circle_ring(thumb_x as f32, cy as f32, tr + halo_t * 2.5, 1.8, th.border, opacity);
        self.fill_circle_alpha(thumb_x as f32, cy as f32, tr * 0.48, accent, opacity);
    }

    pub fn draw_mob_icon(&mut self, rc: UiRect, icon: MobIcon, color: Rgb, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(self.clip_y0, self.clip_y1);
        let y1 = rc.y1.clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let inv_w = 24.0 / (rc.w().max(1) as f32);
        let inv_h = 24.0 / (rc.h().max(1) as f32);
        let px_u = inv_w.max(inv_h);
        let c = color.rgba();
        for y in y0..y1 {
            let uy = ((y - rc.y0) as f32 + 0.5) * inv_h;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let ux = ((x - rc.x0) as f32 + 0.5) * inv_w;
                let d = sdf_mob_icon(icon, ux, uy);
                if d < px_u {
                    let cov = (0.5 - d / px_u).clamp(0.0, 1.0) * opacity;
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], c, cov);
                }
            }
        }
    }

    pub fn draw_brand_logo(&mut self, rc: UiRect, fg: Rgb, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(self.clip_y0, self.clip_y1);
        let y1 = rc.y1.clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let inv_w = 108.0 / (rc.w().max(1) as f32);
        let inv_h = 108.0 / (rc.h().max(1) as f32);
        let px_unit = inv_w.max(inv_h);
        let c = fg.rgba();
        for y in y0..y1 {
            let uy = ((y - rc.y0) as f32 + 0.5) * inv_h;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let ux = ((x - rc.x0) as f32 + 0.5) * inv_w;
                let d = sdf_mobius_flow(ux, uy);
                if d < px_unit {
                    let cov = (0.5 - d / px_unit).clamp(0.0, 1.0) * opacity;
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], c, cov);
                }
            }
        }
    }

    pub fn draw_tab_icon(&mut self, rc: UiRect, kind: u8, color: Rgb) {
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(self.clip_y0, self.clip_y1);
        let y1 = rc.y1.clamp(self.clip_y0, self.clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let inv_w = 24.0 / (rc.w().max(1) as f32);
        let inv_h = 24.0 / (rc.h().max(1) as f32);
        let px_u = inv_w.max(inv_h);
        let c = color.rgba();
        for y in y0..y1 {
            let uy = ((y - rc.y0) as f32 + 0.5) * inv_h;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let ux = ((x - rc.x0) as f32 + 0.5) * inv_w;
                let d = match kind {
                    0 => {
                        let mut v = sdf_rbox(ux, uy, 10.5, 10.0, 3.0, 5.2, 3.0);
                        v = v.min(sdf_arc(ux, uy, 10.5, 12.0, 5.4, 12.0, 168.0, 1.15));
                        v = v.min(sdf_seg(ux, uy, 10.5, 17.4, 10.5, 20.4) - 1.15);
                        v = v.min(sdf_seg(ux, uy, 7.2, 20.6, 13.8, 20.6) - 1.15);
                        v = v.min(sdf_arc(ux, uy, 13.8, 8.2, 5.2, -80.0, -10.0, 1.05));
                        v
                    }
                    1 => {
                        let mut v = sdf_rbox(ux, uy, 6.0, 12.0, 1.5, 4.5, 1.5);
                        v = v.min(sdf_rbox(ux, uy, 12.0, 12.0, 1.5, 7.8, 1.5));
                        v = v.min(sdf_rbox(ux, uy, 18.0, 12.0, 1.5, 5.4, 1.5));
                        v
                    }
                    _ => {
                        let mut v = sdf_seg(ux, uy, 4.0, 8.5, 20.0, 8.5) - 1.1;
                        v = v.min(sdf_seg(ux, uy, 4.0, 15.5, 20.0, 15.5) - 1.1);
                        let d1 = ((ux - 14.5).powi(2) + (uy - 8.5).powi(2)).sqrt() - 2.6;
                        let d2 = ((ux - 9.5).powi(2) + (uy - 15.5).powi(2)).sqrt() - 2.6;
                        v.min(d1).min(d2)
                    }
                };
                if d < px_u {
                    let cov = (0.5 - d / px_u).clamp(0.0, 1.0);
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], c, cov);
                }
            }
        }
    }

    pub fn draw_text_ttf(
        &mut self,
        font: &mut Option<TtfFont>,
        x: i32,
        top_y: i32,
        text: &str,
        px_size: u16,
        bold: bool,
        color: Rgb,
    ) {
        self.draw_text_ttf_alpha(font, x, top_y, self.width - 8, text, px_size, bold, color, 1.0);
    }

    pub fn draw_text_ttf_alpha(
        &mut self,
        font: &mut Option<TtfFont>,
        x: i32,
        top_y: i32,
        max_x: i32,
        text: &str,
        px_size: u16,
        bold: bool,
        color: Rgb,
        opacity: f32,
    ) {
        if opacity <= 0.01 {
            return;
        }
        let Some(f) = font.as_mut() else {
            return;
        };
        let baseline = top_y + f.line_ascent(px_size);
        if baseline + (px_size as i32) < self.clip_y0 || top_y > self.clip_y1 {
            return;
        }
        let clip_x = max_x.min(self.width);
        let c = color.rgba();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let mut pen_x = x;
        for ch in text.chars() {
            let g = f.get_glyph(ch, px_size, bold);
            if pen_x + g.advance > clip_x {
                break;
            }
            if g.width > 0 && g.height > 0 {
                let gx0 = pen_x + g.x_off;
                let gy0 = baseline + g.y_off;
                for row in 0..g.height {
                    let py = gy0 + row;
                    if py < self.clip_y0 || py >= self.clip_y1 {
                        continue;
                    }
                    let dst_row = (py as usize) * (self.stride as usize);
                    let src_row = (row as usize) * (g.width as usize);
                    for col in 0..g.width {
                        let px = gx0 + col;
                        if px < 0 || px >= clip_x {
                            continue;
                        }
                        let a_u8 = g.alpha[src_row + (col as usize)] as u32;
                        if a_u8 > 3 {
                            let eff_a = (a_u8 * op_u8 + 127) / 255;
                            let idx = dst_row + (px as usize);
                            self.pixels[idx] = blend_rgba_u8(self.pixels[idx], c, eff_a);
                        }
                    }
                }
            }
            pen_x += g.advance;
        }
    }

    pub fn draw_text_centered_ttf(
        &mut self,
        font: &mut Option<TtfFont>,
        rc: UiRect,
        text: &str,
        px_size: u16,
        bold: bool,
        color: Rgb,
    ) {
        self.draw_text_centered_ttf_alpha(font, rc, text, px_size, bold, color, 1.0);
    }

    pub fn draw_text_centered_ttf_alpha(
        &mut self,
        font: &mut Option<TtfFont>,
        rc: UiRect,
        text: &str,
        px_size: u16,
        bold: bool,
        color: Rgb,
        opacity: f32,
    ) {
        if opacity <= 0.01 || rc.y1 <= self.clip_y0 || rc.y0 >= self.clip_y1 {
            return;
        }
        let (tw, ascent, cap_h) = if let Some(f) = font.as_mut() {
            (
                f.measure_width(text, px_size, bold),
                f.line_ascent(px_size),
                f.cap_height(px_size),
            )
        } else {
            return;
        };
        let x = rc.x0 + ((rc.w() - tw) / 2).max(4);
        let baseline = rc.y0 + (rc.h() + cap_h) / 2;
        let top_y = baseline - ascent;
        self.draw_text_ttf_alpha(font, x, top_y, rc.x1 - 4, text, px_size, bold, color, opacity);
    }

    /// Left-aligned single-line text optically centered vertically inside `rc` with explicit `left_pad` & `right_pad`.
    pub fn draw_text_vcenter_left_ttf_alpha(
        &mut self,
        font: &mut Option<TtfFont>,
        rc: UiRect,
        left_pad: i32,
        right_pad: i32,
        text: &str,
        px_size: u16,
        bold: bool,
        color: Rgb,
        opacity: f32,
    ) {
        if opacity <= 0.01 || rc.y1 <= self.clip_y0 || rc.y0 >= self.clip_y1 {
            return;
        }
        let (ascent, cap_h) = if let Some(f) = font.as_mut() {
            (f.line_ascent(px_size), f.cap_height(px_size))
        } else {
            return;
        };
        let baseline = rc.y0 + (rc.h() + cap_h) / 2;
        let top_y = baseline - ascent;
        self.draw_text_ttf_alpha(
            font,
            rc.x0 + left_pad,
            top_y,
            rc.x1 - right_pad,
            text,
            px_size,
            bold,
            color,
            opacity,
        );
    }
}

#[inline]
fn sdf_rbox(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn sdf_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6)).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

fn sdf_arc(px: f32, py: f32, cx: f32, cy: f32, rad: f32, a0_deg: f32, a1_deg: f32, half_w: f32) -> f32 {
    let dx = px - cx;
    let dy = py - cy;
    let mut ang = dy.atan2(dx).to_degrees();
    let mid = 0.5 * (a0_deg + a1_deg);
    let half_span = 0.5 * (a1_deg - a0_deg);
    while ang - mid > 180.0 {
        ang -= 360.0;
    }
    while ang - mid < -180.0 {
        ang += 360.0;
    }
    let d_center = if (ang - mid).abs() <= half_span {
        ((dx * dx + dy * dy).sqrt() - rad).abs()
    } else {
        let r0 = a0_deg.to_radians();
        let r1 = a1_deg.to_radians();
        let d0 = ((px - (cx + rad * r0.cos())).powi(2) + (py - (cy + rad * r0.sin())).powi(2)).sqrt();
        let d1 = ((px - (cx + rad * r1.cos())).powi(2) + (py - (cy + rad * r1.sin())).powi(2)).sqrt();
        d0.min(d1)
    };
    d_center - half_w
}

fn sdf_mob_icon(icon: MobIcon, x: f32, y: f32) -> f32 {
    match icon {
        MobIcon::Mic => {
            let mut d = sdf_rbox(x, y, 12.0, 9.2, 3.0, 5.2, 3.0);
            d = d.min(sdf_arc(x, y, 12.0, 11.4, 5.6, 12.0, 168.0, 1.05));
            d = d.min(sdf_seg(x, y, 12.0, 17.0, 12.0, 20.2) - 1.05);
            d = d.min(sdf_seg(x, y, 8.6, 20.4, 15.4, 20.4) - 1.05);
            d
        }
        MobIcon::MicMuted => {
            let base = sdf_mob_icon(MobIcon::Mic, x, y);
            let slash = sdf_seg(x, y, 4.6, 4.6, 19.4, 19.4) - 1.2;
            base.min(slash)
        }
        MobIcon::StopSquare => sdf_rbox(x, y, 12.0, 12.0, 5.4, 5.4, 1.8),
        MobIcon::Monitor => {
            let scr = sdf_rbox(x, y, 12.0, 10.2, 7.6, 5.2, 1.5).abs() - 0.95;
            let stand = sdf_seg(x, y, 12.0, 15.4, 12.0, 18.6) - 1.0;
            let base = sdf_seg(x, y, 8.2, 19.0, 15.8, 19.0) - 1.0;
            scr.min(stand).min(base)
        }
        MobIcon::KeypadGrid => {
            let mut d = 99.0f32;
            for r in 0..3 {
                for c in 0..3 {
                    let cx = 6.8 + (c as f32) * 5.2;
                    let cy = 6.8 + (r as f32) * 5.2;
                    let dot = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - 1.45;
                    d = d.min(dot);
                }
            }
            d
        }
        MobIcon::Check => {
            sdf_seg(x, y, 5.4, 12.4, 10.2, 17.0)
                .min(sdf_seg(x, y, 10.2, 17.0, 18.8, 7.4))
                - 1.3
        }
        MobIcon::Plus => {
            sdf_seg(x, y, 6.0, 12.0, 18.0, 12.0)
                .min(sdf_seg(x, y, 12.0, 6.0, 12.0, 18.0))
                - 1.25
        }
        MobIcon::Sliders => {
            let mut d = sdf_seg(x, y, 4.5, 8.2, 19.5, 8.2) - 0.95;
            d = d.min(sdf_seg(x, y, 4.5, 15.8, 19.5, 15.8) - 0.95);
            d = d.min(((x - 14.8).powi(2) + (y - 8.2).powi(2)).sqrt() - 2.3);
            d = d.min(((x - 9.2).powi(2) + (y - 15.8).powi(2)).sqrt() - 2.3);
            d
        }
        MobIcon::WaveFilter => {
            let mut d = sdf_rbox(x, y, 6.0, 12.0, 1.1, 3.8, 1.1);
            d = d.min(sdf_rbox(x, y, 10.0, 12.0, 1.1, 6.8, 1.1));
            d = d.min(sdf_rbox(x, y, 14.0, 12.0, 1.1, 5.0, 1.1));
            d = d.min(sdf_rbox(x, y, 18.0, 12.0, 1.1, 2.8, 1.1));
            d
        }
        MobIcon::Keyboard => {
            let frame = sdf_rbox(x, y, 12.0, 12.0, 7.8, 5.2, 1.6).abs() - 0.95;
            let k1 = sdf_rbox(x, y, 8.2, 10.2, 0.9, 0.9, 0.4);
            let k2 = sdf_rbox(x, y, 12.0, 10.2, 0.9, 0.9, 0.4);
            let k3 = sdf_rbox(x, y, 15.8, 10.2, 0.9, 0.9, 0.4);
            let sp = sdf_seg(x, y, 8.6, 14.2, 15.4, 14.2) - 0.85;
            frame.min(k1).min(k2).min(k3).min(sp)
        }
        MobIcon::Lossless => {
            // Crisp faceted diamond (studio lossless emblem)
            let mut d = sdf_seg(x, y, 12.0, 4.6, 19.2, 10.4) - 0.95;
            d = d.min(sdf_seg(x, y, 12.0, 4.6, 4.8, 10.4) - 0.95);
            d = d.min(sdf_seg(x, y, 4.8, 10.4, 12.0, 19.4) - 0.95);
            d = d.min(sdf_seg(x, y, 19.2, 10.4, 12.0, 19.4) - 0.95);
            d = d.min(sdf_seg(x, y, 5.2, 10.4, 18.8, 10.4) - 0.8);
            d
        }
        MobIcon::Bolt => {
            sdf_seg(x, y, 13.5, 4.5, 7.4, 12.6)
                .min(sdf_seg(x, y, 7.4, 12.6, 12.2, 12.6))
                .min(sdf_seg(x, y, 12.2, 12.6, 10.5, 19.5))
                .min(sdf_seg(x, y, 10.5, 19.5, 16.6, 11.4))
                .min(sdf_seg(x, y, 16.6, 11.4, 11.8, 11.4))
                - 0.95
        }
        MobIcon::Moon => {
            let outer = ((x - 12.2).powi(2) + (y - 12.0).powi(2)).sqrt() - 6.8;
            let cutout = ((x - 15.6).powi(2) + (y - 9.4).powi(2)).sqrt() - 5.6;
            outer.max(-cutout)
        }
        MobIcon::VoiceDsp => {
            let ring = (((x - 12.0).powi(2) + (y - 12.0).powi(2)).sqrt() - 7.0).abs() - 0.95;
            let b1 = sdf_rbox(x, y, 9.2, 12.0, 0.9, 2.4, 0.9);
            let b2 = sdf_rbox(x, y, 12.0, 12.0, 0.9, 4.2, 0.9);
            let b3 = sdf_rbox(x, y, 14.8, 12.0, 0.9, 2.8, 0.9);
            ring.min(b1).min(b2).min(b3)
        }
        MobIcon::AutoStart => {
            let ring = (((x - 12.0).powi(2) + (y - 12.0).powi(2)).sqrt() - 7.2).abs() - 0.95;
            let tri = sdf_seg(x, y, 10.2, 8.6, 15.6, 12.0)
                .min(sdf_seg(x, y, 15.6, 12.0, 10.2, 15.4))
                .min(sdf_seg(x, y, 10.2, 15.4, 10.2, 8.6))
                - 0.9;
            ring.min(tri)
        }
        MobIcon::RemotePc => {
            let a1 = sdf_arc(x, y, 12.0, 12.0, 6.2, -155.0, -25.0, 1.0);
            let h1 = sdf_seg(x, y, 17.6, 9.4, 17.8, 5.8).min(sdf_seg(x, y, 17.6, 9.4, 14.0, 9.4)) - 0.95;
            let a2 = sdf_arc(x, y, 12.0, 12.0, 6.2, 25.0, 155.0, 1.0);
            let h2 = sdf_seg(x, y, 6.4, 14.6, 6.2, 18.2).min(sdf_seg(x, y, 6.4, 14.6, 10.0, 14.6)) - 0.95;
            a1.min(h1).min(a2).min(h2)
        }
        MobIcon::ScreenLock => {
            let mut d = sdf_seg(x, y, 12.0, 4.5, 18.2, 7.2) - 0.95;
            d = d.min(sdf_seg(x, y, 12.0, 4.5, 5.8, 7.2) - 0.95);
            d = d.min(sdf_seg(x, y, 18.2, 7.2, 17.2, 13.8) - 0.95);
            d = d.min(sdf_seg(x, y, 5.8, 7.2, 6.8, 13.8) - 0.95);
            d = d.min(sdf_seg(x, y, 17.2, 13.8, 12.0, 19.5) - 0.95);
            d = d.min(sdf_seg(x, y, 6.8, 13.8, 12.0, 19.5) - 0.95);
            d
        }
        MobIcon::ThemePalette => {
            let c1 = ((x - 9.4).powi(2) + (y - 12.0).powi(2)).sqrt() - 4.8;
            let c2 = (((x - 14.6).powi(2) + (y - 12.0).powi(2)).sqrt() - 4.8).abs() - 1.05;
            c1.min(c2)
        }
        MobIcon::Globe => {
            let ring = (((x - 12.0).powi(2) + (y - 12.0).powi(2)).sqrt() - 7.2).abs() - 0.95;
            let h = sdf_seg(x, y, 5.2, 12.0, 18.8, 12.0) - 0.8;
            let v = sdf_seg(x, y, 12.0, 5.2, 12.0, 18.8) - 0.8;
            ring.min(h).min(v)
        }
        MobIcon::PinLock => {
            let body = sdf_rbox(x, y, 12.0, 14.8, 5.6, 4.4, 1.4).abs() - 0.95;
            let shackle = sdf_arc(x, y, 12.0, 10.2, 3.4, -180.0, 0.0, 0.95);
            let dot = ((x - 12.0).powi(2) + (y - 14.8).powi(2)).sqrt() - 1.25;
            body.min(shackle).min(dot)
        }
        MobIcon::Battery => {
            let body = sdf_rbox(x, y, 11.2, 12.0, 6.6, 4.2, 1.3).abs() - 0.95;
            let tip = sdf_rbox(x, y, 19.0, 12.0, 0.9, 1.8, 0.6);
            let charge = sdf_rbox(x, y, 9.6, 12.0, 3.2, 1.8, 0.5);
            body.min(tip).min(charge)
        }
        MobIcon::Wifi => {
            let dot = ((x - 12.0).powi(2) + (y - 17.2).powi(2)).sqrt() - 1.45;
            let a1 = sdf_arc(x, y, 12.0, 17.2, 4.6, -135.0, -45.0, 0.95);
            let a2 = sdf_arc(x, y, 12.0, 17.2, 8.4, -135.0, -45.0, 0.95);
            dot.min(a1).min(a2)
        }
        MobIcon::Usb => {
            let stem = sdf_seg(x, y, 12.0, 5.5, 12.0, 18.5) - 0.95;
            let b1 = sdf_seg(x, y, 12.0, 13.5, 8.2, 10.5) - 0.85;
            let b2 = sdf_seg(x, y, 12.0, 13.5, 15.8, 10.5) - 0.85;
            let dot = ((x - 12.0).powi(2) + (y - 18.2).powi(2)).sqrt() - 1.6;
            stem.min(b1).min(b2).min(dot)
        }
        MobIcon::Vpn => sdf_mob_icon(MobIcon::ScreenLock, x, y),
    }
}

fn sdf_mobius_half(u: f32, v: f32) -> f32 {
    let hw = 4.6f32;
    let hw_o = 2.6f32;
    let mut d = sdf_seg(u, v, -11.5, -4.5, -6.5, -13.0) - hw;
    d = d.min(sdf_seg(u, v, -6.5, -13.0, 14.0, -13.0) - hw);
    d = d.min(sdf_arc(u, v, 14.0, 0.0, 13.0, -90.0, 45.0, hw));
    d = d.min(sdf_arc(u, v, 14.0, 0.0, 23.8, -112.0, -18.0, hw_o));
    d
}

fn sdf_mobius_flow(x: f32, y: f32) -> f32 {
    let dx = x - 54.0;
    let dy = y - 54.0;
    let s = 0.70710678f32 * 0.86;
    let u = (dx - dy) * s;
    let v = (dx + dy) * s;
    sdf_mobius_half(u, v).min(sdf_mobius_half(-u, -v))
}
