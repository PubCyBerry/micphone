//! Zero-dependency pure-Rust compile-time Windows `.ico` COFF `.rsrc` generator.
//!
//! Generates the official 2-color MicPhone "Beacon Mic" icon (#4C6EF5 Electric Indigo +
//! #F8FAFC Crisp White) using 4x4 supersampled SDF anti-aliasing at 256, 48, 32, and 16 px,
//! and links it directly into the Windows PE `.rsrc` section (Explorer, Start Menu, Taskbar,
//! Titlebar, and System Tray) without requiring `windres`, `rc.exe`, or any external crate.

use std::env;
use std::fs;
use std::path::PathBuf;

const BG_R: f32 = 76.0;
const BG_G: f32 = 110.0;
const BG_B: f32 = 245.0;

const FG_R: f32 = 248.0;
const FG_G: f32 = 250.0;
const FG_B: f32 = 252.0;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os != "windows" || target_arch != "x86_64" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));

    let sizes: [u32; 4] = [256, 48, 32, 16];
    let dibs: Vec<(u32, Vec<u8>)> = sizes
        .iter()
        .map(|&sz| (sz, build_icon_dib(sz, sz <= 20)))
        .collect();

    let coff = build_rsrc_coff(&dibs);
    let obj_path = out_dir.join("micphone_icon.obj");
    fs::write(&obj_path, &coff).expect("failed to write micphone_icon.obj");

    // Link the pure-COFF `.rsrc` object directly into the final PE binary (works on both MSVC link.exe & GNU ld)
    println!("cargo:rustc-link-arg={}", obj_path.display());
}

#[inline]
fn sdf_round_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn sdf_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

/// Exact SDF of a circular arc with round caps centered at (cx, cy), radius `rad`,
/// spanning clockwise from `a0_deg` to `a1_deg` in Y-down screen coordinates.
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
    let d_centerline = if (ang - mid).abs() <= half_span {
        ((dx * dx + dy * dy).sqrt() - rad).abs()
    } else {
        let r0 = a0_deg.to_radians();
        let r1 = a1_deg.to_radians();
        let d0 = ((px - (cx + rad * r0.cos())).powi(2) + (py - (cy + rad * r0.sin())).powi(2)).sqrt();
        let d1 = ((px - (cx + rad * r1.cos())).powi(2) + (py - (cy + rad * r1.sin())).powi(2)).sqrt();
        d0.min(d1)
    };
    d_centerline - half_w
}

/// Concept C ("Beacon Mic") foreground SDF in [0..108] normalized icon space.
fn beacon_mic_fg_sdf(x: f32, y: f32, compact: bool) -> f32 {
    let cx = 46.0f32;
    let cy = 54.5f32;
    let stroke_mic = if compact { 3.7 } else { 3.1 };
    let stroke_arc = if compact { 3.3 } else { 2.8 };

    // 1. Studio mic capsule (rounded pill)
    let mut d = sdf_round_box(x, y, cx, cy - 6.5, 10.0, 16.5, 10.0);

    // 2. U-cradle arc (10 deg .. 170 deg)
    d = d.min(sdf_arc(x, y, cx, cy, 18.5, 10.0, 170.0, stroke_mic));

    // 3. Stem & horizontal stand foot
    d = d.min(sdf_segment(x, y, cx, cy + 18.5, cx, cy + 27.5) - stroke_mic);
    d = d.min(sdf_segment(x, y, cx - 10.5, cy + 28.5, cx + 10.5, cy + 28.5) - stroke_mic);

    // 4. Two wireless IP broadcast arcs radiating upper-right
    let ox = 57.5f32;
    let oy = 42.5f32;
    d = d.min(sdf_arc(x, y, ox, oy, 15.5, -82.0, -8.0, stroke_arc));
    d = d.min(sdf_arc(x, y, ox, oy, 26.8, -84.0, -6.0, stroke_arc));

    d
}

/// Rasterize Concept C into a Win32 DIB (`BITMAPINFOHEADER` + bottom-up BGRA + bottom-up 1bpp AND mask).
fn build_icon_dib(size: u32, compact: bool) -> Vec<u8> {
    let sz = size as usize;
    let bgra_bytes = sz * sz * 4;
    let mask_stride = ((sz + 31) / 32) * 4;
    let mask_bytes = mask_stride * sz;

    let mut out = Vec::with_capacity(40 + bgra_bytes + mask_bytes);

    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    out.extend_from_slice(&((bgra_bytes + mask_bytes) as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let mut xor_buf = vec![0u8; bgra_bytes];
    let mut and_buf = vec![0u8; mask_bytes];

    // 4x4 stratified supersampling per output pixel for studio-grade edges at every DPI
    const SS: usize = 4;
    let inv_ss2 = 1.0 / ((SS * SS) as f32);
    let scale = 108.0 / (size as f32);
    let pad = if compact { 2.0 } else { 4.0 };
    let badge_h = 54.0 - pad;
    let badge_r = badge_h * 0.44; // sleek Win11 rounded square

    for y in 0..sz {
        // DIB rows are bottom-up
        let dib_y = sz - 1 - y;
        let row_off = dib_y * sz * 4;
        let mask_row = dib_y * mask_stride;

        for x in 0..sz {
            let mut sum_a = 0.0f32;
            let mut sum_r = 0.0f32;
            let mut sum_g = 0.0f32;
            let mut sum_b = 0.0f32;

            for sy in 0..SS {
                let uy = ((y as f32) + ((sy as f32) + 0.5) / (SS as f32)) * scale;
                for sx in 0..SS {
                    let ux = ((x as f32) + ((sx as f32) + 0.5) / (SS as f32)) * scale;
                    let d_bg = sdf_round_box(ux, uy, 54.0, 54.0, badge_h, badge_h, badge_r);
                    if d_bg <= 0.0 {
                        let d_fg = beacon_mic_fg_sdf(ux, uy, compact);
                        sum_a += 1.0;
                        if d_fg <= 0.0 {
                            sum_r += FG_R;
                            sum_g += FG_G;
                            sum_b += FG_B;
                        } else {
                            sum_r += BG_R;
                            sum_g += BG_G;
                            sum_b += BG_B;
                        }
                    }
                }
            }

            let alpha_f = (sum_a * inv_ss2).clamp(0.0, 1.0);
            let a_u8 = (alpha_f * 255.0 + 0.5) as u8;
            let (r_u8, g_u8, b_u8) = if sum_a > 0.0 {
                (
                    (sum_r / sum_a + 0.5).clamp(0.0, 255.0) as u8,
                    (sum_g / sum_a + 0.5).clamp(0.0, 255.0) as u8,
                    (sum_b / sum_a + 0.5).clamp(0.0, 255.0) as u8,
                )
            } else {
                (0, 0, 0)
            };

            let px_off = row_off + x * 4;
            xor_buf[px_off] = b_u8;
            xor_buf[px_off + 1] = g_u8;
            xor_buf[px_off + 2] = r_u8;
            xor_buf[px_off + 3] = a_u8;

            if a_u8 < 128 {
                and_buf[mask_row + (x >> 3)] |= 0x80 >> (x & 7);
            }
        }
    }

    out.extend_from_slice(&xor_buf);
    out.extend_from_slice(&and_buf);
    out
}

fn push_dir(buf: &mut Vec<u8>, entries: &[(u32, u32)]) {
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    buf.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    buf.extend_from_slice(&(entries.len() as u16).to_le_bytes()); // NumberOfIdEntries
    for &(id, offset) in entries {
        buf.extend_from_slice(&id.to_le_bytes());
        buf.extend_from_slice(&offset.to_le_bytes());
    }
}

/// Builds a valid x86_64 Windows COFF `.o` containing `.rsrc` with `RT_ICON` (3) and `RT_GROUP_ICON` (14).
fn build_rsrc_coff(dibs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let n_icons = dibs.len();
    let n_leaves = n_icons + 1;

    // Build RT_GROUP_ICON payload: GRPICONDIR (6 bytes) + n_icons * GRPICONDIRENTRY (14 bytes)
    let mut group_icon = Vec::with_capacity(6 + n_icons * 14);
    group_icon.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group_icon.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (icon)
    group_icon.extend_from_slice(&(n_icons as u16).to_le_bytes()); // idCount
    for (idx, (sz, blob)) in dibs.iter().enumerate() {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        group_icon.push(dim); // bWidth
        group_icon.push(dim); // bHeight
        group_icon.push(0); // bColorCount
        group_icon.push(0); // bReserved
        group_icon.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        group_icon.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        group_icon.extend_from_slice(&(blob.len() as u32).to_le_bytes()); // dwBytesInRes
        group_icon.extend_from_slice(&((idx + 1) as u16).to_le_bytes()); // nID (matches RT_ICON ID)
    }

    // Compute exact layout of `.rsrc` directories and data entries:
    // Root dir: 16 + 2*8 = 32 bytes
    // L2 RT_ICON dir: 16 + n_icons*8 bytes
    // L2 RT_GROUP_ICON dir: 16 + 1*8 = 24 bytes
    // L3 Lang dirs: n_leaves * (16 + 8) = n_leaves * 24 bytes
    // Data entries: n_leaves * 16 bytes
    let off_root = 0u32;
    let off_l2_icon = off_root + 32;
    let off_l2_group = off_l2_icon + 16 + (n_icons as u32) * 8;
    let off_l3_base = off_l2_group + 24;
    let off_data_entry_base = off_l3_base + (n_leaves as u32) * 24;
    let mut cursor = off_data_entry_base + (n_leaves as u32) * 16;

    // Collect payload offsets (4-byte aligned)
    let mut payload_offsets = Vec::with_capacity(n_leaves);
    let mut payload_sizes = Vec::with_capacity(n_leaves);
    for (_, blob) in dibs {
        cursor = (cursor + 3) & !3;
        payload_offsets.push(cursor);
        payload_sizes.push(blob.len() as u32);
        cursor += blob.len() as u32;
    }
    cursor = (cursor + 3) & !3;
    payload_offsets.push(cursor);
    payload_sizes.push(group_icon.len() as u32);

    let mut rsrc = Vec::new();
    const SUBDIR: u32 = 0x8000_0000;

    // Level 1: Root (Type 3 = RT_ICON, Type 14 = RT_GROUP_ICON)
    push_dir(&mut rsrc, &[(3, SUBDIR | off_l2_icon), (14, SUBDIR | off_l2_group)]);
    assert_eq!(rsrc.len() as u32, off_l2_icon);

    // Level 2: RT_ICON IDs 1..=n_icons
    let icon_entries: Vec<(u32, u32)> = (0..n_icons)
        .map(|i| ((i + 1) as u32, SUBDIR | (off_l3_base + (i as u32) * 24)))
        .collect();
    push_dir(&mut rsrc, &icon_entries);
    assert_eq!(rsrc.len() as u32, off_l2_group);

    // Level 2: RT_GROUP_ICON ID 1
    push_dir(
        &mut rsrc,
        &[(1, SUBDIR | (off_l3_base + (n_icons as u32) * 24))],
    );
    assert_eq!(rsrc.len() as u32, off_l3_base);

    // Level 3: Language directories (en-US = 0x0409) pointing to leaf Data Entries
    for i in 0..n_leaves {
        push_dir(&mut rsrc, &[(0x0409, off_data_entry_base + (i as u32) * 16)]);
    }
    assert_eq!(rsrc.len() as u32, off_data_entry_base);

    // Leaf IMAGE_RESOURCE_DATA_ENTRY entries (remember each OffsetToData offset for COFF relocation!)
    let mut reloc_vaddrs = Vec::with_capacity(n_leaves);
    for i in 0..n_leaves {
        reloc_vaddrs.push(rsrc.len() as u32);
        rsrc.extend_from_slice(&payload_offsets[i].to_le_bytes()); // OffsetToData (relocated via ADDR32NB)
        rsrc.extend_from_slice(&payload_sizes[i].to_le_bytes()); // Size
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // CodePage
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // Reserved
    }

    // Payloads
    for (i, (_, blob)) in dibs.iter().enumerate() {
        while (rsrc.len() as u32) < payload_offsets[i] {
            rsrc.push(0);
        }
        rsrc.extend_from_slice(blob);
    }
    while (rsrc.len() as u32) < payload_offsets[n_icons] {
        rsrc.push(0);
    }
    rsrc.extend_from_slice(&group_icon);
    while rsrc.len() % 4 != 0 {
        rsrc.push(0);
    }

    // Assemble x86_64 COFF file
    let raw_ptr = 20u32 + 40u32;
    let reloc_ptr = raw_ptr + (rsrc.len() as u32);
    let symtab_ptr = reloc_ptr + (reloc_vaddrs.len() as u32) * 10;

    let mut coff = Vec::with_capacity(symtab_ptr as usize + 22);

    // COFF File Header (20 bytes)
    coff.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine = AMD64
    coff.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    coff.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    coff.extend_from_slice(&symtab_ptr.to_le_bytes()); // PointerToSymbolTable
    coff.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols
    coff.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    coff.extend_from_slice(&0u16.to_le_bytes()); // Characteristics

    // Section Header `.rsrc` (40 bytes)
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    coff.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    coff.extend_from_slice(&raw_ptr.to_le_bytes()); // PointerToRawData
    coff.extend_from_slice(&reloc_ptr.to_le_bytes()); // PointerToRelocations
    coff.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    coff.extend_from_slice(&(reloc_vaddrs.len() as u16).to_le_bytes()); // NumberOfRelocations
    coff.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    coff.extend_from_slice(&0x4030_0040u32.to_le_bytes()); // INITIALIZED_DATA | MEM_READ | ALIGN_4BYTES

    // Section Raw Data
    coff.extend_from_slice(&rsrc);

    // Relocations (IMAGE_REL_AMD64_ADDR32NB = 3 against Symbol 0 `.rsrc`)
    for va in reloc_vaddrs {
        coff.extend_from_slice(&va.to_le_bytes());
        coff.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex = 0 (.rsrc)
        coff.extend_from_slice(&3u16.to_le_bytes()); // IMAGE_REL_AMD64_ADDR32NB
    }

    // Symbol Table (1 entry = 18 bytes): `.rsrc` static section symbol
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // Value
    coff.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber (1-based)
    coff.extend_from_slice(&0u16.to_le_bytes()); // Type
    coff.push(3u8); // StorageClass = IMAGE_SYM_CLASS_STATIC
    coff.push(0u8); // NumberOfAuxSymbols

    // Empty COFF String Table (4-byte size field = 4)
    coff.extend_from_slice(&4u32.to_le_bytes());

    coff
}
