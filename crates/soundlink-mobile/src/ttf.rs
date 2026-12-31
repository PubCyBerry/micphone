//! Zero-dependency TrueType (`.ttf`) quadratic Bézier outline rasterizer & glyph cache.
//!
//! Reads Android 13+'s built-in `/system/fonts/RobotoStatic-Regular.ttf` (or `Roboto-Regular.ttf`)
//! directly in pure Rust - zero external crates, zero bundled font blobs, crisp anti-aliased
//! proportional typography at any DPI/size.

use std::collections::HashMap;

#[derive(Clone)]
pub struct CachedGlyph {
    pub width: i32,
    pub height: i32,
    pub x_off: i32,
    pub y_off: i32, // offset downward from baseline (negative = above baseline)
    pub advance: i32,
    pub alpha: Vec<u8>,
}

pub type ExternalGlyphFn = fn(char, u16, bool) -> Option<CachedGlyph>;

pub struct TtfFont {
    data: Vec<u8>,
    units_per_em: f32,
    ascent: f32,
    descent: f32,
    index_to_loc_format: i16,
    num_glyphs: u16,
    num_hmetrics: u16,
    loca_off: usize,
    glyf_off: usize,
    hmtx_off: usize,
    cmap_fmt4_off: usize,
    external: Option<ExternalGlyphFn>,
    cache: HashMap<(char, u16, bool), CachedGlyph>,
}

#[inline]
fn be_u16(b: &[u8], off: usize) -> u16 {
    if off + 2 > b.len() {
        return 0;
    }
    u16::from_be_bytes([b[off], b[off + 1]])
}

#[inline]
fn be_i16(b: &[u8], off: usize) -> i16 {
    be_u16(b, off) as i16
}

#[inline]
fn be_u32(b: &[u8], off: usize) -> u32 {
    if off + 4 > b.len() {
        return 0;
    }
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

impl TtfFont {
    /// Creates a lightweight font cache backed by an OS-native glyph rasterizer
    /// (supports full Korean Hangul, Latin, and native variable weights with minimal RAM).
    pub fn from_external(rasterizer: ExternalGlyphFn) -> Self {
        Self {
            data: Vec::new(),
            units_per_em: 1000.0,
            ascent: 920.0,
            descent: -240.0,
            index_to_loc_format: 0,
            num_glyphs: 0,
            num_hmetrics: 0,
            loca_off: 0,
            glyf_off: 0,
            hmtx_off: 0,
            cmap_fmt4_off: 0,
            external: Some(rasterizer),
            cache: HashMap::with_capacity(256),
        }
    }

    pub fn load_system_font() -> Option<Self> {
        let candidates = [
            "/system/fonts/RobotoStatic-Regular.ttf",
            "/system/fonts/Roboto-Regular.ttf",
            "/system/fonts/DroidSans.ttf",
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\arial.ttf",
        ];
        for path in candidates {
            if let Ok(bytes) = std::fs::read(path) {
                if let Some(font) = Self::from_bytes(bytes) {
                    return Some(font);
                }
            }
        }
        None
    }

    pub fn from_bytes(data: Vec<u8>) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let num_tables = be_u16(&data, 4) as usize;
        let mut head_off = 0usize;
        let mut maxp_off = 0usize;
        let mut hhea_off = 0usize;
        let mut hmtx_off = 0usize;
        let mut loca_off = 0usize;
        let mut glyf_off = 0usize;
        let mut cmap_off = 0usize;

        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if rec + 16 > data.len() {
                break;
            }
            let tag = &data[rec..rec + 4];
            let off = be_u32(&data, rec + 8) as usize;
            match tag {
                b"head" => head_off = off,
                b"maxp" => maxp_off = off,
                b"hhea" => hhea_off = off,
                b"hmtx" => hmtx_off = off,
                b"loca" => loca_off = off,
                b"glyf" => glyf_off = off,
                b"cmap" => cmap_off = off,
                _ => {}
            }
        }
        if head_off == 0 || maxp_off == 0 || hhea_off == 0 || hmtx_off == 0 || loca_off == 0 || glyf_off == 0 || cmap_off == 0 {
            return None;
        }

        let units_per_em = be_u16(&data, head_off + 18) as f32;
        if units_per_em <= 0.0 {
            return None;
        }
        let index_to_loc_format = be_i16(&data, head_off + 50);
        let num_glyphs = be_u16(&data, maxp_off + 4);
        let ascent = be_i16(&data, hhea_off + 4) as f32;
        let descent = be_i16(&data, hhea_off + 6) as f32;
        let num_hmetrics = be_u16(&data, hhea_off + 34);

        // Locate Unicode BMP cmap format 4 subtable
        let cmap_count = be_u16(&data, cmap_off + 2) as usize;
        let mut cmap_fmt4_off = 0usize;
        for i in 0..cmap_count {
            let r = cmap_off + 4 + i * 8;
            let pid = be_u16(&data, r);
            let eid = be_u16(&data, r + 2);
            let sub = cmap_off + (be_u32(&data, r + 4) as usize);
            if sub + 14 <= data.len() && be_u16(&data, sub) == 4 {
                if (pid == 3 && eid == 1) || pid == 0 {
                    cmap_fmt4_off = sub;
                    break;
                }
                if cmap_fmt4_off == 0 {
                    cmap_fmt4_off = sub;
                }
            }
        }
        if cmap_fmt4_off == 0 {
            return None;
        }

        Some(Self {
            data,
            units_per_em,
            ascent,
            descent,
            index_to_loc_format,
            num_glyphs,
            num_hmetrics,
            loca_off,
            glyf_off,
            hmtx_off,
            cmap_fmt4_off,
            external: None,
            cache: HashMap::with_capacity(256),
        })
    }

    pub fn line_ascent(&self, px_size: u16) -> i32 {
        ((self.ascent * (px_size as f32)) / self.units_per_em).ceil() as i32
    }

    pub fn cap_height(&self, px_size: u16) -> i32 {
        // Roboto optical cap height is ~0.72 * ascent
        ((self.ascent * 0.72 * (px_size as f32)) / self.units_per_em).round() as i32
    }

    pub fn line_height(&self, px_size: u16) -> i32 {
        (((self.ascent - self.descent) * (px_size as f32)) / self.units_per_em).ceil() as i32
    }

    fn glyph_index(&self, ch: char) -> u16 {
        let code = ch as u32;
        if code > 0xFFFF {
            return 0;
        }
        let c = code as u16;
        let base = self.cmap_fmt4_off;
        let seg_count = (be_u16(&self.data, base + 6) / 2) as usize;
        let end_off = base + 14;
        let start_off = end_off + seg_count * 2 + 2;
        let delta_off = start_off + seg_count * 2;
        let range_off = delta_off + seg_count * 2;

        for i in 0..seg_count {
            let end_c = be_u16(&self.data, end_off + i * 2);
            if c <= end_c {
                let start_c = be_u16(&self.data, start_off + i * 2);
                if c < start_c {
                    return 0;
                }
                let r_off_pos = range_off + i * 2;
                let r_val = be_u16(&self.data, r_off_pos) as usize;
                let delta = be_i16(&self.data, delta_off + i * 2);
                if r_val == 0 {
                    return (c as i32 + delta as i32) as u16;
                } else {
                    let g_pos = r_off_pos + r_val + ((c - start_c) as usize) * 2;
                    let g = be_u16(&self.data, g_pos);
                    if g == 0 {
                        return 0;
                    }
                    return (g as i32 + delta as i32) as u16;
                }
            }
        }
        0
    }

    fn advance_units(&self, gid: u16) -> u16 {
        let idx = (gid as usize).min(self.num_hmetrics.saturating_sub(1) as usize);
        be_u16(&self.data, self.hmtx_off + idx * 4)
    }

    fn glyph_byte_range(&self, gid: u16) -> Option<(usize, usize)> {
        if gid >= self.num_glyphs {
            return None;
        }
        let g = gid as usize;
        let (a, b) = if self.index_to_loc_format == 0 {
            let o1 = (be_u16(&self.data, self.loca_off + g * 2) as usize) * 2;
            let o2 = (be_u16(&self.data, self.loca_off + (g + 1) * 2) as usize) * 2;
            (o1, o2)
        } else {
            let o1 = be_u32(&self.data, self.loca_off + g * 4) as usize;
            let o2 = be_u32(&self.data, self.loca_off + (g + 1) * 4) as usize;
            (o1, o2)
        };
        if b <= a || self.glyf_off + b > self.data.len() {
            return None;
        }
        Some((self.glyf_off + a, self.glyf_off + b))
    }

    fn extract_contours(&self, gid: u16, depth: u8, out_edges: &mut Vec<(f32, f32, f32, f32)>) {
        if depth > 4 {
            return;
        }
        let Some((start, end)) = self.glyph_byte_range(gid) else {
            return;
        };
        if end - start < 10 {
            return;
        }
        let num_contours = be_i16(&self.data, start);
        if num_contours == 0 {
            return;
        }
        if num_contours < 0 {
            // Compound glyph: recursively compose components with translation offset
            let mut pos = start + 10;
            loop {
                if pos + 4 > end {
                    break;
                }
                let flags = be_u16(&self.data, pos);
                let comp_gid = be_u16(&self.data, pos + 2);
                pos += 4;
                let (dx, dy) = if (flags & 0x0001) != 0 {
                    let x = be_i16(&self.data, pos) as f32;
                    let y = be_i16(&self.data, pos + 2) as f32;
                    pos += 4;
                    (x, y)
                } else {
                    let x = self.data[pos] as i8 as f32;
                    let y = self.data[pos + 1] as i8 as f32;
                    pos += 2;
                    (x, y)
                };
                if (flags & 0x0008) != 0 {
                    pos += 2;
                } else if (flags & 0x0040) != 0 {
                    pos += 4;
                } else if (flags & 0x0080) != 0 {
                    pos += 8;
                }
                let before = out_edges.len();
                self.extract_contours(comp_gid, depth + 1, out_edges);
                if (flags & 0x0002) != 0 {
                    for e in &mut out_edges[before..] {
                        e.0 += dx;
                        e.1 += dy;
                        e.2 += dx;
                        e.3 += dy;
                    }
                }
                if (flags & 0x0020) == 0 {
                    break;
                }
            }
            return;
        }

        let nc = num_contours as usize;
        let mut end_pts = Vec::with_capacity(nc);
        for i in 0..nc {
            end_pts.push(be_u16(&self.data, start + 10 + i * 2) as usize);
        }
        let num_pts = end_pts.last().copied().unwrap_or(0) + 1;
        let instr_pos = start + 10 + nc * 2;
        let instr_len = be_u16(&self.data, instr_pos) as usize;
        let mut pos = instr_pos + 2 + instr_len;
        if pos >= end {
            return;
        }

        let mut flags = Vec::with_capacity(num_pts);
        while flags.len() < num_pts && pos < end {
            let f = self.data[pos];
            pos += 1;
            flags.push(f);
            if (f & 0x08) != 0 && pos < end {
                let rep = self.data[pos] as usize;
                pos += 1;
                for _ in 0..rep {
                    if flags.len() < num_pts {
                        flags.push(f);
                    }
                }
            }
        }
        if flags.len() < num_pts {
            return;
        }

        let mut xs = vec![0i32; num_pts];
        let mut cur_x = 0i32;
        for i in 0..num_pts {
            let f = flags[i];
            if (f & 0x02) != 0 {
                let d = self.data.get(pos).copied().unwrap_or(0) as i32;
                pos += 1;
                cur_x += if (f & 0x10) != 0 { d } else { -d };
            } else if (f & 0x10) == 0 {
                cur_x += be_i16(&self.data, pos) as i32;
                pos += 2;
            }
            xs[i] = cur_x;
        }

        let mut ys = vec![0i32; num_pts];
        let mut cur_y = 0i32;
        for i in 0..num_pts {
            let f = flags[i];
            if (f & 0x04) != 0 {
                let d = self.data.get(pos).copied().unwrap_or(0) as i32;
                pos += 1;
                cur_y += if (f & 0x20) != 0 { d } else { -d };
            } else if (f & 0x20) == 0 {
                cur_y += be_i16(&self.data, pos) as i32;
                pos += 2;
            }
            ys[i] = cur_y;
        }

        // Expand each contour's TrueType quadratic curves into flattened line segments
        let mut c_start = 0usize;
        for &c_end in &end_pts {
            if c_end < c_start || c_end >= num_pts {
                continue;
            }
            let len = c_end - c_start + 1;
            if len < 2 {
                c_start = c_end + 1;
                continue;
            }

            let pt = |k: usize| -> (f32, f32, bool) {
                let idx = c_start + (k % len);
                (xs[idx] as f32, ys[idx] as f32, (flags[idx] & 1) != 0)
            };

            let (p0x, p0y, on0) = pt(0);
            let (plast_x, plast_y, on_last) = pt(len - 1);
            let (mut cur_px, mut cur_py, start_k) = if on0 {
                (p0x, p0y, 1usize)
            } else if on_last {
                (plast_x, plast_y, 0usize)
            } else {
                ((plast_x + p0x) * 0.5, (plast_y + p0y) * 0.5, 0usize)
            };
            let first_px = cur_px;
            let first_py = cur_py;

            let mut k = start_k;
            let end_k = start_k + len;
            while k < end_k {
                let (ax, ay, on_a) = pt(k);
                if on_a {
                    out_edges.push((cur_px, cur_py, ax, ay));
                    cur_px = ax;
                    cur_py = ay;
                    k += 1;
                } else {
                    let (bx, by, on_b) = if k + 1 < end_k {
                        pt(k + 1)
                    } else {
                        (first_px, first_py, true)
                    };
                    let (end_x, end_y) = if on_b {
                        k += 2;
                        (bx, by)
                    } else {
                        k += 1;
                        ((ax + bx) * 0.5, (ay + by) * 0.5)
                    };
                    // 6-step quadratic Bézier subdivision
                    let mut px = cur_px;
                    let mut py = cur_py;
                    for step in 1..=6 {
                        let t = (step as f32) / 6.0;
                        let inv = 1.0 - t;
                        let nx = inv * inv * cur_px + 2.0 * inv * t * ax + t * t * end_x;
                        let ny = inv * inv * cur_py + 2.0 * inv * t * ay + t * t * end_y;
                        out_edges.push((px, py, nx, ny));
                        px = nx;
                        py = ny;
                    }
                    cur_px = end_x;
                    cur_py = end_y;
                }
            }
            if (cur_px - first_px).abs() > 0.01 || (cur_py - first_py).abs() > 0.01 {
                out_edges.push((cur_px, cur_py, first_px, first_py));
            }
            c_start = c_end + 1;
        }
    }

    pub fn measure_width(&mut self, text: &str, px_size: u16, bold: bool) -> i32 {
        let mut total = 0i32;
        for ch in text.chars() {
            total += self.get_glyph(ch, px_size, bold).advance;
        }
        total
    }

    pub fn get_glyph(&mut self, ch: char, px_size: u16, bold: bool) -> &CachedGlyph {
        let key = (ch, px_size, bold);
        if !self.cache.contains_key(&key) {
            let g = if let Some(ext) = self.external {
                ext(ch, px_size, bold).unwrap_or_else(|| CachedGlyph {
                    width: 0,
                    height: 0,
                    x_off: 0,
                    y_off: 0,
                    advance: (px_size as i32) / 3,
                    alpha: Vec::new(),
                })
            } else {
                self.rasterize_glyph(ch, px_size, bold)
            };
            self.cache.insert(key, g);
        }
        self.cache.get(&key).unwrap()
    }

    fn rasterize_glyph(&self, ch: char, px_size: u16, bold: bool) -> CachedGlyph {
        let gid = self.glyph_index(ch);
        let scale = (px_size as f32) / self.units_per_em;
        let adv = ((self.advance_units(gid) as f32) * scale + if bold { 1.0 } else { 0.5 }) as i32;

        let mut edges = Vec::new();
        self.extract_contours(gid, 0, &mut edges);
        if edges.is_empty() {
            return CachedGlyph {
                width: 0,
                height: 0,
                x_off: 0,
                y_off: 0,
                advance: adv.max((px_size as i32) / 3),
                alpha: Vec::new(),
            };
        }

        // Scale to pixel space with Y pointing downward (negating font Y)
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for e in &mut edges {
            e.0 *= scale;
            e.1 = -e.1 * scale;
            e.2 *= scale;
            e.3 = -e.3 * scale;
            min_x = min_x.min(e.0).min(e.2);
            max_x = max_x.max(e.0).max(e.2);
            min_y = min_y.min(e.1).min(e.3);
            max_y = max_y.max(e.1).max(e.3);
        }

        let ix0 = min_x.floor() as i32 - 1;
        let iy0 = min_y.floor() as i32 - 1;
        let extra_x = if bold { 2 } else { 1 };
        let w = ((max_x.ceil() as i32) - ix0 + extra_x).clamp(1, 256);
        let h = ((max_y.ceil() as i32) - iy0 + 1).clamp(1, 256);

        // 4x vertical supersampled analytical scanline coverage (crisp anti-aliasing!)
        const SUB_Y: usize = 4;
        let mut accum = vec![0.0f32; (w as usize) * (h as usize)];
        let mut xs_buf: Vec<(f32, i32)> = Vec::with_capacity(32);

        for row in 0..h {
            for sy in 0..SUB_Y {
                let sample_y = (iy0 + row) as f32 + (sy as f32 + 0.5) / (SUB_Y as f32);
                xs_buf.clear();
                for &(x0, y0, x1, y1) in &edges {
                    let (lo, hi, dir) = if y0 < y1 {
                        (y0, y1, 1)
                    } else if y1 < y0 {
                        (y1, y0, -1)
                    } else {
                        continue;
                    };
                    if sample_y >= lo && sample_y < hi {
                        let t = (sample_y - y0) / (y1 - y0);
                        let ix = x0 + t * (x1 - x0);
                        xs_buf.push((ix, dir));
                    }
                }
                if xs_buf.len() < 2 {
                    continue;
                }
                xs_buf.sort_by(|a, b| a.0.total_cmp(&b.0));

                // Non-zero winding fill across scanline with subpixel horizontal coverage
                let mut winding = 0i32;
                let mut span_start = 0.0f32;
                let row_off = (row as usize) * (w as usize);
                for &(x_hit, dir) in &xs_buf {
                    let prev_w = winding;
                    winding += dir;
                    if prev_w == 0 && winding != 0 {
                        span_start = x_hit;
                    } else if prev_w != 0 && winding == 0 {
                        let sx0 = (span_start - ix0 as f32).max(0.0);
                        let sx1 = (x_hit - ix0 as f32).min(w as f32);
                        if sx1 > sx0 {
                            let c0 = sx0.floor() as i32;
                            let c1 = (sx1.ceil() as i32).min(w);
                            for c in c0..c1 {
                                let left = (c as f32).max(sx0);
                                let right = ((c + 1) as f32).min(sx1);
                                let cov = (right - left).clamp(0.0, 1.0);
                                accum[row_off + (c as usize)] += cov / (SUB_Y as f32);
                            }
                        }
                    }
                }
            }
        }

        let mut alpha = vec![0u8; (w as usize) * (h as usize)];
        for i in 0..alpha.len() {
            // Subtle gamma boost for crisp light-on-dark readability
            let a = accum[i].clamp(0.0, 1.0).powf(0.85);
            alpha[i] = (a * 255.0 + 0.5) as u8;
        }

        // Crisp synthetic SemiBold weight via subpixel horizontal stem thickening
        if bold && w > 2 {
            let mut bold_a = alpha.clone();
            let weight: u16 = if px_size >= 40 { 242 } else { 228 };
            for r in 0..(h as usize) {
                let off = r * (w as usize);
                for c in 1..(w as usize) {
                    let prev = ((alpha[off + c - 1] as u16) * weight) / 255;
                    let boosted = (alpha[off + c] as u16).max(prev).min(255) as u8;
                    bold_a[off + c] = boosted;
                }
            }
            alpha = bold_a;
        }

        CachedGlyph {
            width: w,
            height: h,
            x_off: ix0,
            y_off: iy0,
            advance: adv,
            alpha,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttf_rasterizer_loads_and_renders_system_font() {
        let Some(mut font) = TtfFont::load_system_font() else {
            return; // skip only on headless containers with no system fonts
        };
        let g = font.get_glyph('A', 32, true);
        assert!(g.width > 8 && g.height > 12);
        assert!(g.advance > 10);
        assert!(g.alpha.iter().any(|&a| a > 200));
        assert!(font.measure_width("Soundlink 192.168.0.1", 28, false) > 150);
    }
}
