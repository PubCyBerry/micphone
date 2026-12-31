//! Handwritten `x86_64` (AVX2 + SSE2 + `cpuid`/`xgetbv`) and `aarch64` (ARMv8-A NEON)
//! assembly audio DSP & framebuffer kernels.
//!
//! Designed for minimal CPU cycles, zero branches in SIMD inner loops, zero heap
//! allocations, and single-pass memory access to minimize cache traffic and battery drain.

#[cfg(target_arch = "x86_64")]
use core::sync::atomic::{AtomicU8, Ordering};

/// Detects `AVX2` + OS `YMM` state support on `x86_64` via raw `cpuid` and `xgetbv` assembly.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn has_x86_64_avx2() -> bool {
    static CACHED: AtomicU8 = AtomicU8::new(0);
    let c = CACHED.load(Ordering::Relaxed);
    if c != 0 {
        return c == 2;
    }
    let supported = unsafe {
        let max_leaf: u32;
        let ecx1: u32;
        core::arch::asm!(
            "push rbx",
            "xor eax, eax",
            "cpuid",
            "mov {max_leaf:e}, eax",
            "mov eax, 1",
            "cpuid",
            "mov {ecx1:e}, ecx",
            "pop rbx",
            max_leaf = out(reg) max_leaf,
            ecx1 = out(reg) ecx1,
            out("eax") _,
            out("ecx") _,
            out("edx") _,
            options(nomem),
        );
        // Check OSXSAVE (bit 27) and AVX (bit 28)
        let osxsave_avx = (ecx1 & ((1 << 27) | (1 << 28))) == ((1 << 27) | (1 << 28));
        if !osxsave_avx || max_leaf < 7 {
            false
        } else {
            let xcr0_eax: u32;
            let ebx7: u32;
            core::arch::asm!(
                "push rbx",
                "xor ecx, ecx",
                "xgetbv",
                "mov {xcr0:e}, eax",
                "mov eax, 7",
                "xor ecx, ecx",
                "cpuid",
                "mov {ebx7:e}, ebx",
                "pop rbx",
                xcr0 = out(reg) xcr0_eax,
                ebx7 = out(reg) ebx7,
                out("eax") _,
                out("ecx") _,
                out("edx") _,
                options(nomem),
            );
            // XCR0 bits 1 & 2 (XMM + YMM enabled by Windows 10+ kernel) and CPUID.7:EBX.AVX2 (bit 5)
            ((xcr0_eax & 0x6) == 0x6) && ((ebx7 & (1 << 5)) != 0)
        }
    };
    CACHED.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
    supported
}

/// Fast SIMD assembly 32-bit RGBA pixel fill for native UI framebuffers (`ANativeWindow` / GDI).
#[inline]
pub fn fill_rgba_u32_asm(dst: &mut [u32], color: u32) {
    if dst.is_empty() {
        return;
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let len = dst.len();
        let simd_len = len & !3usize;
        let ptr = dst.as_mut_ptr();
        if simd_len > 0 {
            let cur = ptr;
            let end = ptr.add(simd_len);
            core::arch::asm!(
                "dup v0.4s, {col:w}",
                "2:",
                "st1 {{v0.4s}}, [{p}], #16",
                "cmp {p}, {e}",
                "b.lo 2b",
                p = inout(reg) cur => _,
                e = in(reg) end,
                col = in(reg) color,
                out("v0") _,
                options(nostack),
            );
        }
        for i in simd_len..len {
            *ptr.add(i) = color;
        }
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    dst.fill(color);
}

/// Metrics computed in the same register pass as capture gain & saturation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameMetrics {
    /// Peak absolute amplitude in `[0, 32767]`.
    pub peak: u16,
    /// Exact 64-bit sum of squared post-gain samples (`sum(min(|s|, 32767)^2)`).
    pub energy_sum_sq: u64,
    /// Mean-square energy (`energy_sum_sq / len`), convenient for VAD thresholds.
    pub mean_square: u64,
    /// Whether the frame fell below the noise gate threshold and was zeroed.
    pub gated: bool,
}

/// Scalar reference implementation of in-place Q12 gain (`4096 == 1.0x`, clamped to `[0, 16384]`)
/// with rounding, signed 16-bit saturation, peak detection, and exact 64-bit sum-of-squares energy.
#[inline]
pub fn process_i16_capture_scalar(
    samples: &mut [i16],
    gain_q12: i32,
    gate_peak_thresh: u16,
) -> FrameMetrics {
    if samples.is_empty() {
        return FrameMetrics::default();
    }
    let g = gain_q12.clamp(0, 16384);
    let mut peak: u16 = 0;
    let mut sum_sq: u64 = 0;

    for s in samples.iter_mut() {
        let scaled = ((*s as i32) * g + 2048) >> 12;
        let sat = scaled.clamp(-32768, 32767) as i16;
        *s = sat;
        let abs_sat = if sat == i16::MIN { 32767u16 } else { sat.unsigned_abs() };
        if abs_sat > peak {
            peak = abs_sat;
        }
        let a = abs_sat as u64;
        sum_sq += a * a;
    }

    let gated = gate_peak_thresh > 0 && peak < gate_peak_thresh;
    if gated {
        for s in samples.iter_mut() {
            *s = 0;
        }
        return FrameMetrics {
            peak: 0,
            energy_sum_sq: 0,
            mean_square: 0,
            gated: true,
        };
    }

    FrameMetrics {
        peak,
        energy_sum_sq: sum_sq,
        mean_square: sum_sq / (samples.len() as u64),
        gated: false,
    }
}

/// Single-pass SIMD assembly capture processor:
/// applies Q12 fixed-point gain (`4096 = 1.0x`, up to `16384 = 4.0x`), saturates to `i16`,
/// tracks peak amplitude, and computes exact 64-bit sum-of-squares VAD energy.
#[inline]
pub fn process_i16_capture_asm(
    samples: &mut [i16],
    gain_q12: i32,
    gate_peak_thresh: u16,
) -> FrameMetrics {
    if samples.is_empty() {
        return FrameMetrics::default();
    }
    let g = gain_q12.clamp(0, 16384);

    #[cfg(target_arch = "x86_64")]
    let (peak, sum_sq) = unsafe {
        if has_x86_64_avx2() && samples.len() >= 16 {
            process_i16_x86_64_avx2(samples, g)
        } else {
            process_i16_x86_64_sse2(samples, g)
        }
    };

    #[cfg(target_arch = "aarch64")]
    let (peak, sum_sq) = unsafe { process_i16_aarch64_neon(samples, g) };

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    return process_i16_capture_scalar(samples, g, gate_peak_thresh);

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let gated = gate_peak_thresh > 0 && peak < gate_peak_thresh;
        if gated {
            unsafe { zero_i16_slice_fast(samples) };
            return FrameMetrics {
                peak: 0,
                energy_sum_sq: 0,
                mean_square: 0,
                gated: true,
            };
        }
        FrameMetrics {
            peak,
            energy_sum_sq: sum_sq,
            mean_square: sum_sq / (samples.len() as u64),
            gated: false,
        }
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline]
unsafe fn zero_i16_slice_fast(samples: &mut [i16]) {
    core::ptr::write_bytes(samples.as_mut_ptr(), 0, samples.len());
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn process_i16_x86_64_avx2(samples: &mut [i16], gain_q12: i32) -> (u16, u64) {
    let len = samples.len();
    let simd_len = len & !15usize; // 16 i16 samples (32 bytes) per YMM iteration!
    let ptr = samples.as_mut_ptr();

    let mut peak_lanes = [0i16; 16];
    let mut energy_lanes = [0u64; 4];

    if simd_len > 0 {
        let cur_ptr = ptr;
        let end_ptr = ptr.add(simd_len);
        let gain_u32 = (gain_q12 as u16 as u32) | ((gain_q12 as u16 as u32) << 16);
        let bias_i32: i32 = 2048;

        core::arch::asm!(
            "vmovd {xg:x}, {gain:e}",
            "vpbroadcastd {yg:y}, {xg:x}",
            "vmovd {xb:x}, {bias:e}",
            "vpbroadcastd {yb:y}, {xb:x}",
            "vpxor {ye:y}, {ye:y}, {ye:y}",
            "vpxor {yp:y}, {yp:y}, {yp:y}",
            "2:",
            "vmovdqu {y0:y}, [{ptr}]",
            "vpmullw {y1:y}, {y0:y}, {yg:y}",
            "vpmulhw {y0:y}, {y0:y}, {yg:y}",
            "vpunpcklwd {y2:y}, {y1:y}, {y0:y}",
            "vpunpckhwd {y1:y}, {y1:y}, {y0:y}",
            "vpaddd {y2:y}, {y2:y}, {yb:y}",
            "vpaddd {y1:y}, {y1:y}, {yb:y}",
            "vpsrad {y2:y}, {y2:y}, 12",
            "vpsrad {y1:y}, {y1:y}, 12",
            "vpackssdw {y1:y}, {y2:y}, {y1:y}",
            "vmovdqu [{ptr}], {y1:y}",
            // Saturating abs across 16x i16 lanes
            "vpxor {y3:y}, {y3:y}, {y3:y}",
            "vpsubsw {y3:y}, {y3:y}, {y1:y}",
            "vpmaxsw {y3:y}, {y3:y}, {y1:y}",
            "vpmaxsw {yp:y}, {yp:y}, {y3:y}",
            // 16x i16 -> 8x i32 pairwise squares -> widen to 4x u64 energy accumulators
            "vpmaddwd {y3:y}, {y3:y}, {y3:y}",
            "vpxor {y0:y}, {y0:y}, {y0:y}",
            "vpunpckldq {y2:y}, {y3:y}, {y0:y}",
            "vpunpckhdq {y3:y}, {y3:y}, {y0:y}",
            "vpaddq {ye:y}, {ye:y}, {y2:y}",
            "vpaddq {ye:y}, {ye:y}, {y3:y}",
            "add {ptr}, 32",
            "cmp {ptr}, {end}",
            "jb 2b",
            "vmovdqu [{peak_out}], {yp:y}",
            "vmovdqu [{energy_out}], {ye:y}",
            "vzeroupper",
            ptr = inout(reg) cur_ptr => _,
            end = in(reg) end_ptr,
            gain = in(reg) gain_u32,
            bias = in(reg) bias_i32,
            peak_out = in(reg) peak_lanes.as_mut_ptr(),
            energy_out = in(reg) energy_lanes.as_mut_ptr(),
            y0 = out(ymm_reg) _,
            y1 = out(ymm_reg) _,
            y2 = out(ymm_reg) _,
            y3 = out(ymm_reg) _,
            xg = out(xmm_reg) _,
            yg = out(ymm_reg) _,
            xb = out(xmm_reg) _,
            yb = out(ymm_reg) _,
            ye = out(ymm_reg) _,
            yp = out(ymm_reg) _,
            options(nostack),
        );
    }

    let mut peak: u16 = 0;
    for &p in &peak_lanes {
        let up = p as u16;
        if up > peak {
            peak = up;
        }
    }
    let mut sum_sq: u64 = energy_lanes[0] + energy_lanes[1] + energy_lanes[2] + energy_lanes[3];

    for i in simd_len..len {
        let s = *ptr.add(i);
        let scaled = ((s as i32) * gain_q12 + 2048) >> 12;
        let sat = scaled.clamp(-32768, 32767) as i16;
        *ptr.add(i) = sat;
        let abs_sat = if sat == i16::MIN { 32767u16 } else { sat.unsigned_abs() };
        if abs_sat > peak {
            peak = abs_sat;
        }
        let a = abs_sat as u64;
        sum_sq += a * a;
    }

    (peak, sum_sq)
}

#[cfg(target_arch = "x86_64")]
unsafe fn process_i16_x86_64_sse2(samples: &mut [i16], gain_q12: i32) -> (u16, u64) {
    let len = samples.len();
    let simd_len = len & !7usize;
    let ptr = samples.as_mut_ptr();

    let mut peak_lanes = [0i16; 8];
    let mut energy_lanes = [0u64; 2];

    if simd_len > 0 {
        let cur_ptr = ptr;
        let end_ptr = ptr.add(simd_len);
        let gain_u32 = (gain_q12 as u16 as u32) | ((gain_q12 as u16 as u32) << 16);
        let bias_i32: i32 = 2048;

        core::arch::asm!(
            // Broadcast gain_u32 (packed pair of i16 gain) across xmm4
            "movd {xmm_gain}, {gain:e}",
            "pshufd {xmm_gain}, {xmm_gain}, 0x00",
            // Broadcast rounding bias 2048 (i32) across xmm5
            "movd {xmm_bias}, {bias:e}",
            "pshufd {xmm_bias}, {xmm_bias}, 0x00",
            // Zero accumulators: xmm6 = 2x u64 energy, xmm7 = 8x i16 peak
            "pxor {xmm_energy}, {xmm_energy}",
            "pxor {xmm_peak}, {xmm_peak}",
            "2:",
            "movdqu {x0}, [{ptr}]",
            // 16x16 -> 32 signed multiply for 8 lanes using pmullw + pmulhw + unpack
            "movdqa {x1}, {x0}",
            "pmullw {x1}, {xmm_gain}",
            "pmulhw {x0}, {xmm_gain}",
            "movdqa {x2}, {x1}",
            "punpcklwd {x1}, {x0}",
            "punpckhwd {x2}, {x0}",
            // Add rounding bias (+2048) and arithmetic shift right by 12
            "paddd {x1}, {xmm_bias}",
            "paddd {x2}, {xmm_bias}",
            "psrad {x1}, 12",
            "psrad {x2}, 12",
            // Signed saturate 8x i32 -> 8x i16 and store back in-place
            "packssdw {x1}, {x2}",
            "movdqu [{ptr}], {x1}",
            // Saturating abs: max(x1, -_{sat} x1) clamps |-32768| to +32767
            "pxor {x3}, {x3}",
            "psubsw {x3}, {x1}",
            "pmaxsw {x3}, {x1}",
            // Track lane-wise peak
            "pmaxsw {xmm_peak}, {x3}",
            // Exact sum-of-squares: pmaddwd on <=32767 never overflows signed i32
            "pmaddwd {x3}, {x3}",
            "pxor {x0}, {x0}",
            "movdqa {x2}, {x3}",
            "punpckldq {x3}, {x0}",
            "punpckhdq {x2}, {x0}",
            "paddq {xmm_energy}, {x3}",
            "paddq {xmm_energy}, {x2}",
            "add {ptr}, 16",
            "cmp {ptr}, {end}",
            "jb 2b",
            "movdqu [{peak_out}], {xmm_peak}",
            "movdqu [{energy_out}], {xmm_energy}",
            ptr = inout(reg) cur_ptr => _,
            end = in(reg) end_ptr,
            gain = in(reg) gain_u32,
            bias = in(reg) bias_i32,
            peak_out = in(reg) peak_lanes.as_mut_ptr(),
            energy_out = in(reg) energy_lanes.as_mut_ptr(),
            x0 = out(xmm_reg) _,
            x1 = out(xmm_reg) _,
            x2 = out(xmm_reg) _,
            x3 = out(xmm_reg) _,
            xmm_gain = out(xmm_reg) _,
            xmm_bias = out(xmm_reg) _,
            xmm_energy = out(xmm_reg) _,
            xmm_peak = out(xmm_reg) _,
            options(nostack),
        );
    }

    let mut peak: u16 = 0;
    for &p in &peak_lanes {
        let up = p as u16;
        if up > peak {
            peak = up;
        }
    }
    let mut sum_sq: u64 = energy_lanes[0] + energy_lanes[1];

    // Scalar tail for remaining 0..7 samples
    for i in simd_len..len {
        let s = *ptr.add(i);
        let scaled = ((s as i32) * gain_q12 + 2048) >> 12;
        let sat = scaled.clamp(-32768, 32767) as i16;
        *ptr.add(i) = sat;
        let abs_sat = if sat == i16::MIN { 32767u16 } else { sat.unsigned_abs() };
        if abs_sat > peak {
            peak = abs_sat;
        }
        let a = abs_sat as u64;
        sum_sq += a * a;
    }

    (peak, sum_sq)
}

#[cfg(target_arch = "aarch64")]
unsafe fn process_i16_aarch64_neon(samples: &mut [i16], gain_q12: i32) -> (u16, u64) {
    let len = samples.len();
    let simd_len = len & !7usize;
    let ptr = samples.as_mut_ptr();

    let mut peak_u32: u32 = 0;
    let mut sum_sq: u64 = 0;

    if simd_len > 0 {
        let cur_ptr = ptr;
        let end_ptr = ptr.add(simd_len);
        let bias_i32: i32 = 2048;

        core::arch::asm!(
            "dup v4.8h, {gain:w}",
            "dup v5.4s, {bias:w}",
            "movi v6.2d, #0",
            "movi v7.8h, #0",
            "2:",
            "ld1 {{v0.8h}}, [{ptr}]",
            // Widening signed multiply 8x i16 * gain_q12 -> two 4x i32 vectors
            "smull v1.4s, v0.4h, v4.4h",
            "smull2 v2.4s, v0.8h, v4.8h",
            // Add rounding bias (+2048) and arithmetic shift right by 12
            "add v1.4s, v1.4s, v5.4s",
            "add v2.4s, v2.4s, v5.4s",
            "sshr v1.4s, v1.4s, #12",
            "sshr v2.4s, v2.4s, #12",
            // Signed saturating narrow 8x i32 -> 8x i16 and store with post-increment
            "sqxtn v0.4h, v1.4s",
            "sqxtn2 v0.8h, v2.4s",
            "st1 {{v0.8h}}, [{ptr}], #16",
            // Saturating absolute value (clamps |-32768| -> 32767) + peak tracking
            "sqabs v3.8h, v0.8h",
            "smax v7.8h, v7.8h, v3.8h",
            // Exact 64-bit sum-of-squares energy accumulation
            "umull v1.4s, v3.4h, v3.4h",
            "umlal2 v1.4s, v3.8h, v3.8h",
            "uadalp v6.2d, v1.4s",
            "cmp {ptr}, {end}",
            "b.lo 2b",
            // Horizontal reductions
            "smaxv h7, v7.8h",
            "umov {peak_out:w}, v7.h[0]",
            "addp d6, v6.2d",
            "fmov {sum_out:x}, d6",
            ptr = inout(reg) cur_ptr => _,
            end = in(reg) end_ptr,
            gain = in(reg) gain_q12,
            bias = in(reg) bias_i32,
            peak_out = out(reg) peak_u32,
            sum_out = out(reg) sum_sq,
            out("v0") _,
            out("v1") _,
            out("v2") _,
            out("v3") _,
            out("v4") _,
            out("v5") _,
            out("v6") _,
            out("v7") _,
            options(nostack),
        );
    }

    let mut peak = peak_u32 as u16;

    for i in simd_len..len {
        let s = *ptr.add(i);
        let scaled = ((s as i32) * gain_q12 + 2048) >> 12;
        let sat = scaled.clamp(-32768, 32767) as i16;
        *ptr.add(i) = sat;
        let abs_sat = if sat == i16::MIN { 32767u16 } else { sat.unsigned_abs() };
        if abs_sat > peak {
            peak = abs_sat;
        }
        let a = abs_sat as u64;
        sum_sq += a * a;
    }

    (peak, sum_sq)
}

/// Scalar reference implementation: converts mono `i16` samples into interleaved
/// stereo `f32` (`[L0, R0, L1, R1, ...]`) with gain and `[-1.0, 1.0]` clamping,
/// returning peak output amplitude.
#[inline]
pub fn pcm_i16_to_f32_stereo_scalar(
    src_mono: &[i16],
    dst_stereo: &mut [f32],
    gain: f32,
) -> f32 {
    let n = src_mono.len().min(dst_stereo.len() / 2);
    let scale = gain * (1.0 / 32768.0);
    let mut peak: f32 = 0.0;

    for i in 0..n {
        let v = ((src_mono[i] as f32) * scale).clamp(-1.0, 1.0);
        let av = if v < 0.0 { -v } else { v };
        if av > peak {
            peak = av;
        }
        dst_stereo[i * 2] = v;
        dst_stereo[i * 2 + 1] = v;
    }
    peak
}

/// SIMD assembly WASAPI output converter: converts mono `i16` samples directly into
/// interleaved stereo `f32` (`[L, R]`) with gain, hard clamp `[-1.0, 1.0]`, and peak tracking.
#[inline]
pub fn pcm_i16_to_f32_stereo_asm(
    src_mono: &[i16],
    dst_stereo: &mut [f32],
    gain: f32,
) -> f32 {
    let n = src_mono.len().min(dst_stereo.len() / 2);
    if n == 0 {
        return 0.0;
    }

    #[cfg(target_arch = "x86_64")]
    return unsafe { pcm_i16_to_f32_stereo_x86_64_sse2(&src_mono[..n], &mut dst_stereo[..n * 2], gain) };

    #[cfg(target_arch = "aarch64")]
    return unsafe { pcm_i16_to_f32_stereo_aarch64_neon(&src_mono[..n], &mut dst_stereo[..n * 2], gain) };

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    pcm_i16_to_f32_stereo_scalar(&src_mono[..n], &mut dst_stereo[..n * 2], gain)
}

#[cfg(target_arch = "x86_64")]
unsafe fn pcm_i16_to_f32_stereo_x86_64_sse2(
    src_mono: &[i16],
    dst_stereo: &mut [f32],
    gain: f32,
) -> f32 {
    let n = src_mono.len();
    let simd_len = n & !7usize;
    let src_ptr = src_mono.as_ptr();
    let dst_ptr = dst_stereo.as_mut_ptr();
    let scale = gain * (1.0 / 32768.0);
    let mut peak_lanes = [0.0f32; 4];

    if simd_len > 0 {
        let s_cur = src_ptr;
        let s_end = src_ptr.add(simd_len);
        let d_cur = dst_ptr;
        let scale_bits: u32 = scale.to_bits();
        let pos_one_bits: u32 = 1.0f32.to_bits();
        let neg_one_bits: u32 = (-1.0f32).to_bits();
        let abs_mask_bits: u32 = 0x7FFF_FFFF;

        core::arch::asm!(
            "movd {x_scale}, {scale:e}",
            "pshufd {x_scale}, {x_scale}, 0x00",
            "movd {x_max}, {one:e}",
            "pshufd {x_max}, {x_max}, 0x00",
            "movd {x_min}, {neg_one:e}",
            "pshufd {x_min}, {x_min}, 0x00",
            "movd {x_abs}, {amask:e}",
            "pshufd {x_abs}, {x_abs}, 0x00",
            "xorps {x_peak}, {x_peak}",
            "2:",
            "movdqu {x0}, [{src}]",
            // Sign-extend low 4 i16 -> i32 and high 4 i16 -> i32
            "movdqa {x1}, {x0}",
            "punpcklwd {x1}, {x1}",
            "psrad {x1}, 16",
            "punpckhwd {x0}, {x0}",
            "psrad {x0}, 16",
            // Convert to f32, scale, and clamp [-1.0, 1.0]
            "cvtdq2ps {x1}, {x1}",
            "cvtdq2ps {x0}, {x0}",
            "mulps {x1}, {x_scale}",
            "mulps {x0}, {x_scale}",
            "maxps {x1}, {x_min}",
            "minps {x1}, {x_max}",
            "maxps {x0}, {x_min}",
            "minps {x0}, {x_max}",
            // Track peak
            "movaps {x2}, {x1}",
            "andps {x2}, {x_abs}",
            "maxps {x_peak}, {x2}",
            "movaps {x3}, {x0}",
            "andps {x3}, {x_abs}",
            "maxps {x_peak}, {x3}",
            // Duplicate mono -> stereo [L0, R0, L1, R1]
            "movaps {x2}, {x1}",
            "unpcklps {x1}, {x1}",
            "unpckhps {x2}, {x2}",
            "movups [{dst}], {x1}",
            "movups [{dst} + 16], {x2}",
            "movaps {x3}, {x0}",
            "unpcklps {x0}, {x0}",
            "unpckhps {x3}, {x3}",
            "movups [{dst} + 32], {x0}",
            "movups [{dst} + 48], {x3}",
            "add {src}, 16",
            "add {dst}, 64",
            "cmp {src}, {end}",
            "jb 2b",
            "movups [{peak_out}], {x_peak}",
            src = inout(reg) s_cur => _,
            end = in(reg) s_end,
            dst = inout(reg) d_cur => _,
            scale = in(reg) scale_bits,
            one = in(reg) pos_one_bits,
            neg_one = in(reg) neg_one_bits,
            amask = in(reg) abs_mask_bits,
            peak_out = in(reg) peak_lanes.as_mut_ptr(),
            x0 = out(xmm_reg) _,
            x1 = out(xmm_reg) _,
            x2 = out(xmm_reg) _,
            x3 = out(xmm_reg) _,
            x_scale = out(xmm_reg) _,
            x_max = out(xmm_reg) _,
            x_min = out(xmm_reg) _,
            x_abs = out(xmm_reg) _,
            x_peak = out(xmm_reg) _,
            options(nostack),
        );
    }

    let mut peak = 0.0f32;
    for &p in &peak_lanes {
        if p > peak {
            peak = p;
        }
    }

    for i in simd_len..n {
        let v = ((*src_ptr.add(i) as f32) * scale).clamp(-1.0, 1.0);
        let av = if v < 0.0 { -v } else { v };
        if av > peak {
            peak = av;
        }
        *dst_ptr.add(i * 2) = v;
        *dst_ptr.add(i * 2 + 1) = v;
    }

    peak
}

#[cfg(target_arch = "aarch64")]
unsafe fn pcm_i16_to_f32_stereo_aarch64_neon(
    src_mono: &[i16],
    dst_stereo: &mut [f32],
    gain: f32,
) -> f32 {
    let n = src_mono.len();
    let simd_len = n & !7usize;
    let src_ptr = src_mono.as_ptr();
    let dst_ptr = dst_stereo.as_mut_ptr();
    let scale = gain * (1.0 / 32768.0);
    let mut peak_bits: u32 = 0;

    if simd_len > 0 {
        let s_cur = src_ptr;
        let s_end = src_ptr.add(simd_len);
        let d_cur = dst_ptr;

        core::arch::asm!(
            "dup v5.4s, {scale:w}",
            "fmov v6.4s, #1.0",
            "fmov v7.4s, #-1.0",
            "movi v16.4s, #0",
            "2:",
            "ld1 {{v0.8h}}, [{src}], #16",
            "sshll v1.4s, v0.4h, #0",
            "sshll2 v2.4s, v0.8h, #0",
            "scvtf v1.4s, v1.4s",
            "scvtf v2.4s, v2.4s",
            "fmul v1.4s, v1.4s, v5.4s",
            "fmul v2.4s, v2.4s, v5.4s",
            "fmax v1.4s, v1.4s, v7.4s",
            "fmin v1.4s, v1.4s, v6.4s",
            "fmax v2.4s, v2.4s, v7.4s",
            "fmin v2.4s, v2.4s, v6.4s",
            "fabs v3.4s, v1.4s",
            "fmax v16.4s, v16.4s, v3.4s",
            "fabs v4.4s, v2.4s",
            "fmax v16.4s, v16.4s, v4.4s",
            "zip1 v3.4s, v1.4s, v1.4s",
            "zip2 v4.4s, v1.4s, v1.4s",
            "st1 {{v3.4s, v4.4s}}, [{dst}], #32",
            "zip1 v3.4s, v2.4s, v2.4s",
            "zip2 v4.4s, v2.4s, v2.4s",
            "st1 {{v3.4s, v4.4s}}, [{dst}], #32",
            "cmp {src}, {end}",
            "b.lo 2b",
            "fmaxv s16, v16.4s",
            "fmov {peak_out:w}, s16",
            src = inout(reg) s_cur => _,
            end = in(reg) s_end,
            dst = inout(reg) d_cur => _,
            scale = in(reg) scale.to_bits(),
            peak_out = out(reg) peak_bits,
            out("v0") _,
            out("v1") _,
            out("v2") _,
            out("v3") _,
            out("v4") _,
            out("v5") _,
            out("v6") _,
            out("v7") _,
            out("v16") _,
            options(nostack),
        );
    }

    let mut peak = f32::from_bits(peak_bits);

    for i in simd_len..n {
        let v = ((*src_ptr.add(i) as f32) * scale).clamp(-1.0, 1.0);
        let av = if v < 0.0 { -v } else { v };
        if av > peak {
            peak = av;
        }
        *dst_ptr.add(i * 2) = v;
        *dst_ptr.add(i * 2 + 1) = v;
    }

    peak
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_asm_matches_scalar_exact() {
        let mut a = [0i16; 133];
        for (idx, item) in a.iter_mut().enumerate() {
            *item = match idx % 7 {
                0 => -32768,
                1 => 32767,
                2 => -12345,
                3 => 8191,
                4 => 0,
                5 => -1,
                _ => ((idx as i32 * 517) - 15000) as i16,
            };
        }
        let mut b = a;

        for &gain in &[0, 2048, 4096, 6144, 16384] {
            let mut sa = a;
            let mut sb = b;
            let ma = process_i16_capture_asm(&mut sa, gain, 0);
            let mb = process_i16_capture_scalar(&mut sb, gain, 0);
            assert_eq!(sa, sb, "sample mismatch at gain_q12={gain}");
            assert_eq!(ma, mb, "metrics mismatch at gain_q12={gain}");
        }

        // Verify noise gate zeros frame cleanly when peak < gate_peak_thresh
        for item in b.iter_mut() {
            *item = 42;
        }
        let m_gated = process_i16_capture_asm(&mut b, 4096, 100);
        assert!(m_gated.gated);
        assert_eq!(m_gated.peak, 0);
        assert!(b.iter().all(|&x| x == 0));
    }

    #[test]
    fn i16_to_f32_stereo_asm_matches_scalar() {
        let mut src = [0i16; 99];
        for (i, s) in src.iter_mut().enumerate() {
            *s = if i == 0 {
                -32768
            } else if i == 1 {
                32767
            } else {
                ((i as i32 * 631) - 30000) as i16
            };
        }

        let mut dst_asm = [0.0f32; 198];
        let mut dst_ref = [0.0f32; 198];

        for &gain in &[0.0f32, 0.5, 1.0, 1.75] {
            let p_asm = pcm_i16_to_f32_stereo_asm(&src, &mut dst_asm, gain);
            let p_ref = pcm_i16_to_f32_stereo_scalar(&src, &mut dst_ref, gain);
            assert!((p_asm - p_ref).abs() < 1e-6, "peak diff: {p_asm} vs {p_ref}");
            for i in 0..dst_asm.len() {
                assert!(
                    (dst_asm[i] - dst_ref[i]).abs() < 1e-6,
                    "idx {i}: {} vs {}",
                    dst_asm[i],
                    dst_ref[i]
                );
            }
        }
    }
}
