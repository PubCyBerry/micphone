//! Modern AudioRelay-inspired RGBA8888 SDF Anti-Aliased Canvas + TrueType Roboto blitter.
//!
//! Uses handwritten AArch64 NEON SIMD scanline fills (`fill_rgba_u32_asm`) for interior spans
//! and smooth subpixel SDF alpha blending on rounded cards, toggle switches, sliders, and circles.

use micphone_core::asm_dsp::fill_rgba_u32_asm;

use crate::ttf::TtfFont;

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
}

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
}

pub struct FrameCanvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: i32,
    pub height: i32,
    pub stride: i32,
}

impl<'a> FrameCanvas<'a> {
    pub fn clear(&mut self, color: u32) {
        fill_rgba_u32_asm(self.pixels, color);
    }

    pub fn fill_rect(&mut self, rc: UiRect, color: u32) {
        let x0 = rc.x0.clamp(0, self.width);
        let x1 = rc.x1.clamp(0, self.width);
        let y0 = rc.y0.clamp(0, self.height);
        let y1 = rc.y1.clamp(0, self.height);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let span = (x1 - x0) as usize;
        for y in y0..y1 {
            let off = (y as usize) * (self.stride as usize) + (x0 as usize);
            if off + span <= self.pixels.len() {
                fill_rgba_u32_asm(&mut self.pixels[off..off + span], color);
            }
        }
    }

    /// Smooth subpixel SDF anti-aliased rounded rectangle with crisp hairline border.
    /// Interior horizontal spans use NEON `fill_rgba_u32_asm` for maximum speed.
    pub fn fill_round_card(&mut self, rc: UiRect, fill: u32, border: u32, radius: f32) {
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
        let bw = 2.0f32; // crisp 2px border on high-DPI mobile screens
        let has_border = border != fill;

        // Fast-path middle interior band (y outside rounded corners)
        let corner_pad = (r.ceil() as i32) + 3;
        let mid_y0 = (rc.y0 + corner_pad).max(y0);
        let mid_y1 = (rc.y1 - corner_pad).min(y1);
        let inner_x0 = (rc.x0 + 3).clamp(x0, x1);
        let inner_x1 = (rc.x1 - 3).clamp(inner_x0, x1);

        for y in y0..y1 {
            let row_base = (y as usize) * (self.stride as usize);
            if y >= mid_y0 && y < mid_y1 && inner_x1 > inner_x0 {
                // Fast NEON fill across full interior width, only edge pixels blended
                let off = row_base + (inner_x0 as usize);
                let span = (inner_x1 - inner_x0) as usize;
                if off + span <= self.pixels.len() {
                    fill_rgba_u32_asm(&mut self.pixels[off..off + span], fill);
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
                            let inner = (-bw - d).clamp(0.0, 1.0);
                            blend_rgba(border, fill, inner)
                        } else {
                            fill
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
                    self.pixels[row_base + (x as usize)] = fill;
                } else if d < 0.8 {
                    let outer = (0.5 - d).clamp(0.0, 1.0);
                    let col = if has_border {
                        let inner = (-bw - d).clamp(0.0, 1.0);
                        blend_rgba(border, fill, inner)
                    } else {
                        fill
                    };
                    let idx = row_base + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], col, outer);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        let x0 = ((cx - r - 1.5).floor() as i32).clamp(0, self.width);
        let x1 = ((cx + r + 1.5).ceil() as i32).clamp(0, self.width);
        let y0 = ((cy - r - 1.5).floor() as i32).clamp(0, self.height);
        let y1 = ((cy + r + 1.5).ceil() as i32).clamp(0, self.height);
        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            let row = (y as usize) * (self.stride as usize);
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - r;
                if d <= -0.8 {
                    self.pixels[row + (x as usize)] = color;
                } else if d < 0.8 {
                    let idx = row + (x as usize);
                    self.pixels[idx] = blend_rgba(self.pixels[idx], color, 0.5 - d);
                }
            }
        }
    }

    pub fn toggle_switch(&mut self, rc: UiRect, on: bool, accent: u32, off_bg: u32, border: u32) {
        let h = rc.h() as f32;
        self.fill_round_card(
            rc,
            if on { accent } else { off_bg },
            if on { accent } else { border },
            h * 0.5,
        );
        let cy = (rc.y0 + rc.y1) as f32 * 0.5;
        let cx = if on {
            rc.x1 as f32 - h * 0.5
        } else {
            rc.x0 as f32 + h * 0.5
        };
        self.fill_circle(cx, cy, h * 0.36, rgba(244, 246, 250));
    }

    pub fn slider(&mut self, rc: UiRect, frac: f32, accent: u32, track_bg: u32, border: u32) {
        let f = frac.clamp(0.0, 1.0);
        let cy = (rc.y0 + rc.y1) / 2;
        let th = (rc.h() / 5).max(8);
        let track = UiRect::new(rc.x0, cy - th / 2, rc.x1, cy + th / 2);
        self.fill_round_card(track, track_bg, border, (th as f32) * 0.5);
        let thumb_x = rc.x0 + (((rc.w() as f32) * f) as i32);
        if thumb_x > rc.x0 + th {
            let filled = UiRect::new(rc.x0, cy - th / 2, thumb_x, cy + th / 2);
            self.fill_round_card(filled, accent, accent, (th as f32) * 0.5);
        }
        let tr = (rc.h() as f32 * 0.34).clamp(14.0, 26.0);
        self.fill_circle(thumb_x as f32, cy as f32, tr, rgba(244, 246, 250));
        self.fill_circle(thumb_x as f32, cy as f32, tr * 0.52, accent);
    }

    pub fn draw_text_ttf(
        &mut self,
        font: &mut Option<TtfFont>,
        x: i32,
        top_y: i32,
        text: &str,
        px_size: u16,
        bold: bool,
        color: u32,
    ) {
        let Some(f) = font.as_mut() else {
            return;
        };
        let baseline = top_y + f.line_ascent(px_size);
        let mut pen_x = x;
        for ch in text.chars() {
            let g = f.get_glyph(ch, px_size, bold);
            if pen_x > self.width - 8 {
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
                        if px < 0 || px >= self.width {
                            continue;
                        }
                        let a_u8 = g.alpha[src_row + (col as usize)];
                        if a_u8 > 3 {
                            let idx = dst_row + (px as usize);
                            self.pixels[idx] =
                                blend_rgba(self.pixels[idx], color, (a_u8 as f32) / 255.0);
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
        color: u32,
    ) {
        let (tw, th) = if let Some(f) = font.as_mut() {
            (f.measure_width(text, px_size, bold), f.line_height(px_size))
        } else {
            return;
        };
        let x = rc.x0 + ((rc.w() - tw) / 2).max(6);
        let y = rc.y0 + ((rc.h() - th) / 2).max(2);
        self.draw_text_ttf(font, x, y, text, px_size, bold, color);
    }
}
