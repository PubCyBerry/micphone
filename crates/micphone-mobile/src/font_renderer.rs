//! Tokenized RGBA8888 SDF Anti-Aliased Canvas + Cached Glyph Blitter for Android 13+.
//!
//! Uses handwritten AArch64 NEON SIMD scanline fills (`fill_rgba_u32_asm`) for opaque interior spans
//! and smooth subpixel SDF alpha blending with per-element opacity for 60 FPS transitions.

use micphone_core::asm_dsp::fill_rgba_u32_asm;
use micphone_core::design::{palette, Rgb};

use crate::ttf::TtfFont;

#[inline]
fn blend_rgba(dst: u32, src: u32, alpha: f32) -> u32 {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.003 {
        return dst;
    }
    if a >= 0.997 {
        return src;
    }
    let inv = 1.0 - a;
    let dr = (dst & 0xFF) as f32;
    let dg = ((dst >> 8) & 0xFF) as f32;
    let db = ((dst >> 16) & 0xFF) as f32;
    let sr = (src & 0xFF) as f32;
    let sg = ((src >> 8) & 0xFF) as f32;
    let sb = ((src >> 16) & 0xFF) as f32;
    let r = (sr * a + dr * inv + 0.5) as u32;
    let g = (sg * a + dg * inv + 0.5) as u32;
    let b = (sb * a + db * inv + 0.5) as u32;
    0xFF00_0000 | (b << 16) | (g << 8) | r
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
}

impl<'a> FrameCanvas<'a> {
    pub fn clear(&mut self, color: Rgb) {
        fill_rgba_u32_asm(self.pixels, color.rgba());
    }

    pub fn fill_rect(&mut self, rc: UiRect, color: Rgb) {
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(0, self.height);
        let y1 = rc.y1.clamp(0, self.height);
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

    pub fn fill_round_card_alpha(&mut self, rc: UiRect, fill: Rgb, border: Rgb, radius: f32, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(0, self.height);
        let y1 = rc.y1.clamp(0, self.height);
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

        let corner_pad = (r.ceil() as i32) + 3;
        let mid_y0 = (rc.y0 + corner_pad).max(y0);
        let mid_y1 = (rc.y1 - corner_pad).min(y1);
        let inner_x0 = (rc.x0 + 3).clamp(x0, x1);
        let inner_x1 = (rc.x1 - 3).clamp(inner_x0, x1);

        for y in y0..y1 {
            let row_base = (y as usize) * (self.stride as usize);
            if opacity >= 0.995 && y >= mid_y0 && y < mid_y1 && inner_x1 > inner_x0 {
                let off = row_base + (inner_x0 as usize);
                let span = (inner_x1 - inner_x0) as usize;
                if off + span <= self.pixels.len() {
                    fill_rgba_u32_asm(&mut self.pixels[off..off + span], fill_c);
                }
                let py = (y as f32 + 0.5 - cy).abs() - by;
                let py_pos = py.max(0.0);
                for x in (x0..inner_x0).chain(inner_x1..x1) {
                    let px = (x as f32 + 0.5 - cx).abs() - bx;
                    let px_pos = px.max(0.0);
                    let d = (px_pos * px_pos + py_pos * py_pos).sqrt() + px.max(py).min(0.0) - r;
                    if d < 0.8 {
                        let outer = (0.5 - d).clamp(0.0, 1.0);
                        let col = if has_border {
                            blend_rgba(border_c, fill_c, (-bw - d).clamp(0.0, 1.0))
                        } else {
                            fill_c
                        };
                        let idx = row_base + (x as usize);
                        self.pixels[idx] = blend_rgba(self.pixels[idx], col, outer);
                    }
                }
                continue;
            }

            let py = (y as f32 + 0.5 - cy).abs() - by;
            let py_pos = py.max(0.0);
            for x in x0..x1 {
                let px = (x as f32 + 0.5 - cx).abs() - bx;
                let px_pos = px.max(0.0);
                let d = (px_pos * px_pos + py_pos * py_pos).sqrt() + px.max(py).min(0.0) - r;
                if d <= -(bw + 0.8) {
                    let idx = row_base + (x as usize);
                    self.pixels[idx] = if opacity >= 0.995 {
                        fill_c
                    } else {
                        blend_rgba(self.pixels[idx], fill_c, opacity)
                    };
                } else if d < 0.8 {
                    let outer = (0.5 - d).clamp(0.0, 1.0) * opacity;
                    let col = if has_border {
                        blend_rgba(border_c, fill_c, (-bw - d).clamp(0.0, 1.0))
                    } else {
                        fill_c
                    };
                    let idx = row_base + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], col, outer);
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
        let y0 = ((cy - r - 1.5).floor() as i32).clamp(0, self.height);
        let y1 = ((cy + r + 1.5).ceil() as i32).clamp(0, self.height);
        let c = color.rgba();
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - r;
                if d <= -0.8 {
                    let idx = row + (x as usize);
                    self.pixels[idx] = if opacity >= 0.995 {
                        c
                    } else {
                        blend_rgba(self.pixels[idx], c, opacity)
                    };
                } else if d < 0.8 {
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], c, (0.5 - d) * opacity);
                }
            }
        }
    }

    pub fn draw_divider(&mut self, x0: i32, x1: i32, y: i32, color: Rgb) {
        self.fill_rect(UiRect::new(x0, y, x1, y + 2), color);
    }

    /// Spring-animated radio indicator (`active_t` animates 0.0 -> 1.0).
    pub fn draw_radio_dot(&mut self, cx: f32, cy: f32, r: f32, active_t: f32, opacity: f32) {
        let t = active_t.clamp(0.0, 1.0);
        let ring_col = palette::BORDER_HOVER.lerp(palette::ACCENT, t).rgba();
        let dot_col = palette::ACCENT.rgba();
        let x0 = ((cx - r - 2.0).floor() as i32).clamp(0, self.width);
        let x1 = ((cx + r + 2.0).ceil() as i32).clamp(0, self.width);
        let y0 = ((cy - r - 2.0).floor() as i32).clamp(0, self.height);
        let y1 = ((cy + r + 2.0).ceil() as i32).clamp(0, self.height);
        let ring_w = (r * 0.24).max(2.5);
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let d_ring = (dist - (r - ring_w * 0.5)).abs() - ring_w * 0.5;
                if d_ring < 0.8 {
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], ring_col, (0.5 - d_ring) * opacity);
                }
                if t > 0.02 {
                    let d_dot = dist - r * 0.50 * t;
                    if d_dot < 0.8 {
                        let idx = row + (x as usize);
                        self.pixels[idx] = blend_rgba(self.pixels[idx], dot_col, (0.5 - d_dot) * opacity);
                    }
                }
            }
        }
    }

    /// Spring-animated pill toggle switch (`pos` animates 0.0 -> 1.0).
    pub fn toggle_switch(&mut self, rc: UiRect, pos: f32, opacity: f32) {
        let p = pos.clamp(0.0, 1.0);
        let h = rc.h() as f32;
        let bg = palette::SUBTLE.lerp(palette::ACCENT, p);
        let bd = palette::BORDER.lerp(palette::ACCENT, p);
        self.fill_round_card_alpha(rc, bg, bd, h * 0.5, opacity);
        let cy = (rc.y0 + rc.y1) as f32 * 0.5;
        let cx_off = rc.x0 as f32 + h * 0.5;
        let cx_on = rc.x1 as f32 - h * 0.5;
        let cx = cx_off + (cx_on - cx_off) * p;
        self.fill_circle_alpha(cx, cy, h * 0.36, palette::KNOB, opacity);
    }

    /// Animated slider with glowing drag halo expansion.
    pub fn slider(&mut self, rc: UiRect, frac: f32, accent: Rgb, halo_t: f32, opacity: f32) {
        let f = frac.clamp(0.0, 1.0);
        let cy = (rc.y0 + rc.y1) / 2;
        let th = (rc.h() / 5).max(8);
        let track = UiRect::new(rc.x0, cy - th / 2, rc.x1, cy + th / 2);
        self.fill_round_card_alpha(track, palette::WELL, palette::BORDER, (th as f32) * 0.5, opacity);
        let thumb_x = rc.x0 + (((rc.w() as f32) * f) as i32);
        if thumb_x > rc.x0 + th {
            let filled = UiRect::new(rc.x0, cy - th / 2, thumb_x, cy + th / 2);
            self.fill_round_card_alpha(filled, accent, accent, (th as f32) * 0.5, opacity);
        }
        let tr = (rc.h() as f32 * 0.33).clamp(14.0, 25.0);
        if halo_t > 0.02 {
            self.fill_circle_alpha(thumb_x as f32, cy as f32, tr + halo_t * tr * 0.75, accent, 0.24 * halo_t * opacity);
        }
        self.fill_circle_alpha(thumb_x as f32, cy as f32, tr + halo_t * 2.5, palette::KNOB, opacity);
        self.fill_circle_alpha(thumb_x as f32, cy as f32, tr * 0.50, accent, opacity);
    }

    pub fn draw_beacon_mic(&mut self, rc: UiRect, fg: Rgb, opacity: f32) {
        if opacity <= 0.01 {
            return;
        }
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(0, self.height);
        let y1 = rc.y1.clamp(0, self.height);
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
                let d = sdf_beacon_mic(ux, uy);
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
        let y0 = rc.y0.clamp(0, self.height);
        let y1 = rc.y1.clamp(0, self.height);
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
        let clip_x = max_x.min(self.width);
        let c = color.rgba();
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
                    if py < 0 || py >= self.height {
                        continue;
                    }
                    let dst_row = (py as usize) * (self.stride as usize);
                    let src_row = (row as usize) * (g.width as usize);
                    for col in 0..g.width {
                        let px = gx0 + col;
                        if px < 0 || px >= clip_x {
                            continue;
                        }
                        let a_u8 = g.alpha[src_row + (col as usize)];
                        if a_u8 > 3 {
                            let idx = dst_row + (px as usize);
                            self.pixels[idx] =
                                blend_rgba(self.pixels[idx], c, ((a_u8 as f32) / 255.0) * opacity);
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
        if opacity <= 0.01 {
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

fn sdf_beacon_mic(x: f32, y: f32) -> f32 {
    let cx = 46.0f32;
    let cy = 54.5f32;
    let mut d = sdf_rbox(x, y, cx, cy - 6.5, 10.0, 16.5, 10.0);
    d = d.min(sdf_arc(x, y, cx, cy, 18.5, 10.0, 170.0, 3.2));
    d = d.min(sdf_seg(x, y, cx, cy + 18.5, cx, cy + 27.5) - 3.2);
    d = d.min(sdf_seg(x, y, cx - 10.5, cy + 28.5, cx + 10.5, cy + 28.5) - 3.2);
    let ox = 57.5f32;
    let oy = 42.5f32;
    d = d.min(sdf_arc(x, y, ox, oy, 15.5, -82.0, -8.0, 2.9));
    d = d.min(sdf_arc(x, y, ox, oy, 26.8, -84.0, -6.0, 2.9));
    d
}
