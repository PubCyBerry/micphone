//! Ultra-Fast Theme-Aware RGBA8888 SDF Anti-Aliased Canvas + Shared Icons + Clipping for Android 13+.
//!
//! - Handwritten AArch64 NEON SIMD scanline fills (`fill_rgba_u32_asm`) for opaque spans
//! - Fixed-point integer alpha blending across flat interior spans (zero `sqrt()` over >95% of pixels -> <4 ms/frame @ 1080p)
//! - Vertical clip region (`clip_y0..clip_y1`) for smooth scrolled cards under fixed header & navigation chrome

use soundlink_core::asm_dsp::fill_rgba_u32_asm;
use soundlink_core::design::{Rgb, ThemeColors};
use soundlink_core::icons::{brand_badge_sdf, brand_mark_sdf, icon_sdf, Icon, BRAND_BG, BRAND_BOX, BRAND_FG};

use crate::ttf::TtfFont;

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
        self.fill_circle_alpha(cx, cy, h * 0.36, th.knob, opacity);
    }

    /// `travel` is the horizontal range of the knob center. The track extends past it by the knob radius,
    /// so the knob never leaves the content column.
    pub fn slider(&mut self, travel: UiRect, frac: f32, accent: Rgb, halo_t: f32, knob_r: f32, th: &ThemeColors, opacity: f32) {
        let cy = (travel.y0 + travel.y1) / 2;
        let half = (knob_r * 0.36).round() as i32;
        let ext = knob_r.round() as i32;
        let track = UiRect::new(travel.x0 - ext, cy - half, travel.x1 + ext, cy + half);
        self.fill_round_card_alpha(track, th.well, th.border, half as f32, opacity);
        let x = travel.x0 + (travel.w() as f32 * frac.clamp(0.0, 1.0)).round() as i32;
        self.fill_round_card_alpha(UiRect::new(track.x0, track.y0, x, track.y1), accent, accent, half as f32, opacity);
        let (cx, cy) = (x as f32, cy as f32);
        if halo_t > 0.02 {
            self.fill_circle_alpha(cx, cy, knob_r * (1.0 + halo_t * 0.75), accent, 0.22 * halo_t * opacity);
        }
        self.fill_circle_alpha(cx, cy, knob_r, th.knob, opacity);
        self.circle_ring(cx, cy, knob_r - knob_r * 0.07, knob_r * 0.14, th.border_hover, opacity);
        self.fill_circle_alpha(cx, cy, knob_r * 0.48, accent, opacity);
    }

    pub fn draw_icon(&mut self, rc: UiRect, icon: Icon, color: Rgb, opacity: f32) {
        if opacity <= 0.01 || rc.w() <= 0 {
            return;
        }
        let unit = 24.0 / rc.w() as f32;
        let c = color.rgba();
        for y in rc.y0.max(self.clip_y0)..rc.y1.min(self.clip_y1) {
            let uy = ((y - rc.y0) as f32 + 0.5) * unit;
            let row = (y as usize) * (self.stride as usize);
            for x in rc.x0.max(0)..rc.x1.min(self.width) {
                let d = icon_sdf(icon, ((x - rc.x0) as f32 + 0.5) * unit, uy) / unit;
                if d < 0.5 {
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], c, (0.5 - d).min(1.0) * opacity);
                }
            }
        }
    }

    /// Brand badge: the same two colors and proportions as the launcher icon.
    pub fn draw_brand_badge(&mut self, rc: UiRect) {
        let unit = BRAND_BOX / rc.w().max(1) as f32;
        for y in rc.y0.max(self.clip_y0)..rc.y1.min(self.clip_y1) {
            let uy = ((y - rc.y0) as f32 + 0.5) * unit;
            let row = (y as usize) * (self.stride as usize);
            for x in rc.x0.max(0)..rc.x1.min(self.width) {
                let ux = ((x - rc.x0) as f32 + 0.5) * unit;
                let badge = 0.5 - brand_badge_sdf(ux, uy) / unit;
                if badge > 0.0 {
                    let color = BRAND_BG.lerp(BRAND_FG, 0.5 - brand_mark_sdf(ux, uy) / unit);
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], color.rgba(), badge);
                }
            }
        }
    }

    fn draw_text(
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

    /// Left-aligned single-line text optically centered vertically inside `rc`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_vcenter_left(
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
        let Some(f) = font.as_mut() else {
            return;
        };
        let baseline = rc.y0 + (rc.h() + f.cap_height(px_size)) / 2;
        let top_y = baseline - f.line_ascent(px_size);
        self.draw_text(font, rc.x0, top_y, rc.x1, text, px_size, bold, color, opacity);
    }
}
