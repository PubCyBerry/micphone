//! Ultra-Fast Theme-Aware RGBA8888 SDF Anti-Aliased Canvas + Shared Icons + Clipping for Android 13+.
//!
//! - Handwritten AArch64 NEON SIMD scanline fills (`fill_rgba_u32_asm`) for opaque spans
//! - Fixed-point integer alpha blending across flat interior spans (zero `sqrt()` over >95% of pixels -> <4 ms/frame @ 1080p)
//! - Vertical clip region (`clip_y0..clip_y1`) for smooth scrolled cards under fixed header & navigation chrome

use std::collections::HashMap;

use soundlink_core::asm_dsp::fill_rgba_u32_asm;
use soundlink_core::components::Canvas;
use soundlink_core::design::Rgb;
use soundlink_core::icons::{brand_badge_sdf, brand_mark_sdf, icon_sdf, Icon, BRAND_BG, BRAND_BOX, BRAND_FG};

use crate::ttf::TtfFont;

pub use soundlink_core::components::Rect as UiRect;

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

pub struct FrameCanvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub clip_y0: i32,
    pub clip_y1: i32,
    /// Width of borders in pixels.
    pub stroke: f32,
}

/// Shapes that are the same in every frame, kept as coverage masks. Their outlines take long to compute.
#[derive(Default)]
pub struct Sprites {
    icons: HashMap<(Icon, i32), Vec<u8>>,
    badges: HashMap<i32, (Vec<u8>, Vec<u8>)>,
}

impl Sprites {
    fn icon(&mut self, icon: Icon, size: i32) -> &[u8] {
        self.icons.entry((icon, size)).or_insert_with(|| Self::mask(size, 24.0, |x, y| icon_sdf(icon, x, y)))
    }

    fn badge(&mut self, size: i32) -> (&[u8], &[u8]) {
        let (badge, mark) = self.badges.entry(size).or_insert_with(|| {
            (Self::mask(size, BRAND_BOX, brand_badge_sdf), Self::mask(size, BRAND_BOX, brand_mark_sdf))
        });
        (badge, mark)
    }

    /// `distance` tells how far a point of a square with sides of `side` is outside the shape.
    fn mask(size: i32, side: f32, distance: impl Fn(f32, f32) -> f32) -> Vec<u8> {
        let unit = side / size.max(1) as f32;
        let at = |i: i32| (i as f32 + 0.5) * unit;
        let coverage = |x: i32, y: i32| (0.5 - distance(at(x), at(y)) / unit).clamp(0.0, 1.0);
        (0..size * size).map(|i| (coverage(i % size, i / size) * 255.0 + 0.5) as u8).collect()
    }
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
        let bw = self.stroke;
        let has_border = border != fill;
        let fill_c = fill.rgba();
        let border_c = border.rgba();
        let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;

        let cpad = (r.ceil() as i32) + 3;
        let mid_y0 = (rc.y0 + cpad).clamp(y0, y1);
        let mid_y1 = (rc.y1 - cpad).clamp(mid_y0, y1);
        let mid_x0 = (rc.x0 + cpad).clamp(x0, x1);
        let mid_x1 = (rc.x1 - cpad).clamp(mid_x0, x1);
        let edge = bw.ceil() as i32 + 1;
        let edge_x0 = (rc.x0 + edge).clamp(x0, x1);
        let edge_x1 = (rc.x1 - edge).clamp(edge_x0, x1);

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

    /// Icon in a box of `size` pixels whose center is at most half a pixel away from `(cx, cy)`.
    pub fn draw_icon(&mut self, sprites: &mut Sprites, cx: f32, cy: f32, size: f32, icon: Icon, color: Rgb) {
        let size = size.round() as i32;
        let (x, y) = ((cx - size as f32 * 0.5).round() as i32, (cy - size as f32 * 0.5).round() as i32);
        self.blend_mask(UiRect::new(x, y, x + size, y + size), self.width, sprites.icon(icon, size), color);
    }

    /// Brand badge: the same two colors and proportions as the launcher icon.
    pub fn draw_brand_badge(&mut self, sprites: &mut Sprites, rc: UiRect) {
        let (badge, mark) = sprites.badge(rc.w());
        let rc = UiRect { y1: rc.y0 + rc.w(), ..rc };
        self.blend_mask(rc, self.width, badge, BRAND_BG);
        self.blend_mask(rc, self.width, mark, BRAND_FG);
    }

    /// Paints `color` through a mask that has one byte for every pixel of `rc`, up to column `right`.
    fn blend_mask(&mut self, rc: UiRect, right: i32, mask: &[u8], color: Rgb) {
        let src = color.rgba();
        let (src_rb, src_g) = (src & 0x00FF_00FF, src & 0x0000_FF00);
        let (x0, x1) = (rc.x0.max(0), rc.x1.min(right));
        if x1 <= x0 {
            return;
        }
        for y in rc.y0.max(self.clip_y0)..rc.y1.min(self.clip_y1) {
            let from = ((y - rc.y0) * rc.w() + x0 - rc.x0) as usize;
            let to = (y * self.stride + x0) as usize;
            let n = (x1 - x0) as usize;
            for (px, &a) in self.pixels[to..to + n].iter_mut().zip(&mask[from..from + n]) {
                // Without branches, so that the compiler handles several pixels at once.
                let a = a as u32 + (a as u32 >> 7);
                let rb = ((*px & 0x00FF_00FF) * (256 - a) + src_rb * a) >> 8 & 0x00FF_00FF;
                let g = ((*px & 0x0000_FF00) * (256 - a) + src_g * a) >> 8 & 0x0000_FF00;
                *px = 0xFF00_0000 | rb | g;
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
    ) {
        let Some(f) = font.as_mut() else {
            return;
        };
        let baseline = top_y + f.line_ascent(px_size);
        if baseline + (px_size as i32) < self.clip_y0 || top_y > self.clip_y1 {
            return;
        }
        let clip_x = max_x.min(self.width);
        let mut pen_x = x;
        for ch in text.chars() {
            let g = f.get_glyph(ch, px_size, bold);
            if pen_x + g.advance > clip_x {
                break;
            }
            if g.width > 0 && g.height > 0 {
                let (x, y) = (pen_x + g.x_off, baseline + g.y_off);
                self.blend_mask(UiRect::new(x, y, x + g.width, y + g.height), clip_x, &g.alpha, color);
            }
            pen_x += g.advance;
        }
    }

    /// Left-aligned single-line text optically centered vertically inside `rc`.
    pub fn draw_text_vcenter_left(
        &mut self,
        font: &mut Option<TtfFont>,
        rc: UiRect,
        text: &str,
        px_size: u16,
        bold: bool,
        color: Rgb,
    ) {
        if rc.y1 <= self.clip_y0 || rc.y0 >= self.clip_y1 {
            return;
        }
        let Some(f) = font.as_mut() else {
            return;
        };
        let baseline = rc.y0 + (rc.h() + f.cap_height(px_size)) / 2;
        let top_y = baseline - f.line_ascent(px_size);
        self.draw_text(font, rc.x0, top_y, rc.x1, text, px_size, bold, color);
    }
}

impl Canvas for FrameCanvas<'_> {
    fn round_rect(&mut self, rc: UiRect, fill: Rgb, border: Rgb, radius: f32, opacity: f32) {
        self.fill_round_card_alpha(rc, fill, border, radius, opacity);
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, opacity: f32) {
        self.fill_circle_alpha(cx, cy, r, color, opacity);
    }
}
