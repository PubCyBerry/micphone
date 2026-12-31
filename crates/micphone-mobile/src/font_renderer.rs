//! Zero-dependency direct RGBA8888 software rasterizer with NEON SIMD scanline fills
//! and an embedded 5x7 crisp bitmap font for `ANativeWindow`.
//!
//! Avoids initializing an OpenGL/Vulkan GPU context (~40 MB RAM & driver threads saved)
//! and consumes 0.00% CPU/GPU when the screen is off or idle.

use micphone_core::asm_dsp::fill_rgba_u32_asm;

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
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
            let row_off = (y as usize) * (self.stride as usize) + (x0 as usize);
            if row_off + span <= self.pixels.len() {
                fill_rgba_u32_asm(&mut self.pixels[row_off..row_off + span], color);
            }
        }
    }

    pub fn fill_round_card(&mut self, rc: UiRect, fill: u32, border: u32, radius: i32) {
        let r = radius.max(2).min(rc.w() / 2).min(rc.h() / 2);
        // Border outer rounded silhouette, then inner fill inset by 2px
        self.fill_rounded_raw(rc, border, r);
        let inner = UiRect::new(rc.x0 + 2, rc.y0 + 2, rc.x1 - 2, rc.y1 - 2);
        self.fill_rounded_raw(inner, fill, (r - 2).max(1));
    }

    fn fill_rounded_raw(&mut self, rc: UiRect, color: u32, r: i32) {
        let y0 = rc.y0.clamp(0, self.height);
        let y1 = rc.y1.clamp(0, self.height);
        if y1 <= y0 || rc.x1 <= rc.x0 {
            return;
        }
        let r2 = r * r;
        for y in y0..y1 {
            let dy = if y < rc.y0 + r {
                (rc.y0 + r) - y - 1
            } else if y >= rc.y1 - r {
                y - (rc.y1 - r)
            } else {
                0
            };
            let inset = if dy > 0 {
                let mut dx = r;
                while dx > 0 && (dx - 1) * (dx - 1) + dy * dy >= r2 {
                    dx -= 1;
                }
                r - dx
            } else {
                0
            };
            let x0 = (rc.x0 + inset).clamp(0, self.width);
            let x1 = (rc.x1 - inset).clamp(0, self.width);
            if x1 > x0 {
                let span = (x1 - x0) as usize;
                let off = (y as usize) * (self.stride as usize) + (x0 as usize);
                if off + span <= self.pixels.len() {
                    fill_rgba_u32_asm(&mut self.pixels[off..off + span], color);
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, scale: i32, color: u32) {
        let mut cx = x;
        let step = 6 * scale;
        for ch in text.chars() {
            if cx + 5 * scale >= self.width {
                break;
            }
            let glyph = glyph_5x7(ch.to_ascii_uppercase());
            for (col_idx, &bits) in glyph.iter().enumerate() {
                for row_idx in 0..7 {
                    if ((bits >> row_idx) & 1) != 0 {
                        let px = cx + (col_idx as i32) * scale;
                        let py = y + row_idx * scale;
                        self.fill_rect(UiRect::new(px, py, px + scale, py + scale), color);
                    }
                }
            }
            cx += step;
        }
    }

    pub fn draw_text_centered(&mut self, rc: UiRect, text: &str, scale: i32, color: u32) {
        let char_count = text.chars().count() as i32;
        let text_w = (char_count * 6 - 1).max(0) * scale;
        let text_h = 7 * scale;
        let x = rc.x0 + ((rc.w() - text_w) / 2).max(4);
        let y = rc.y0 + ((rc.h() - text_h) / 2).max(2);
        self.draw_text(x, y, text, scale, color);
    }
}

/// Compact 5x7 column-bitmask ASCII font (bit 0 = top row, bit 6 = bottom row).
const fn glyph_5x7(c: char) -> [u8; 5] {
    match c {
        'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        'B' => [0x7F, 0x49, 0x49, 0x49, 0x36],
        'C' => [0x3E, 0x41, 0x41, 0x41, 0x22],
        'D' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
        'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        'F' => [0x7F, 0x09, 0x09, 0x09, 0x01],
        'G' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
        'H' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
        'I' => [0x00, 0x41, 0x7F, 0x41, 0x00],
        'J' => [0x20, 0x40, 0x41, 0x3F, 0x01],
        'K' => [0x7F, 0x08, 0x14, 0x22, 0x41],
        'L' => [0x7F, 0x40, 0x40, 0x40, 0x40],
        'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        'O' => [0x3E, 0x41, 0x41, 0x41, 0x3E],
        'P' => [0x7F, 0x09, 0x09, 0x09, 0x06],
        'Q' => [0x3E, 0x41, 0x51, 0x21, 0x5E],
        'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'T' => [0x01, 0x01, 0x7F, 0x01, 0x01],
        'U' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
        'V' => [0x07, 0x18, 0x60, 0x18, 0x07],
        'W' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
        'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
        'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        '0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        '1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        '2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
        '4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
        '7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
        '.' => [0x00, 0x60, 0x60, 0x00, 0x00],
        ':' => [0x00, 0x36, 0x36, 0x00, 0x00],
        '-' => [0x08, 0x08, 0x08, 0x08, 0x08],
        '+' => [0x08, 0x08, 0x3E, 0x08, 0x08],
        '/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        '%' => [0x23, 0x13, 0x08, 0x64, 0x62],
        '(' => [0x00, 0x1C, 0x22, 0x41, 0x00],
        ')' => [0x00, 0x41, 0x22, 0x1C, 0x00],
        '[' => [0x00, 0x7F, 0x41, 0x41, 0x00],
        ']' => [0x00, 0x41, 0x41, 0x7F, 0x00],
        '<' => [0x08, 0x14, 0x22, 0x41, 0x00],
        '>' => [0x00, 0x41, 0x22, 0x14, 0x08],
        '|' => [0x00, 0x00, 0x7F, 0x00, 0x00],
        '_' => [0x40, 0x40, 0x40, 0x40, 0x40],
        '!' => [0x00, 0x00, 0x5F, 0x00, 0x00],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00],
    }
}
