//! Functions of `f32` that `core` leaves to the operating system.

#[inline]
pub fn sqrt(v: f32) -> f32 {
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

/// Exact to about six digits.
pub fn exp(v: f32) -> f32 {
    use core::f32::consts::LN_2;
    let doublings = (v.clamp(-87.0, 87.0) / LN_2 + 0.5 * v.signum()) as i32;
    let r = v.clamp(-87.0, 87.0) - doublings as f32 * LN_2;
    let rest = 1.0 + r * (1.0 + r / 2.0 * (1.0 + r / 3.0 * (1.0 + r / 4.0 * (1.0 + r / 5.0 * (1.0 + r / 6.0)))));
    f32::from_bits(((doublings + 127) as u32) << 23) * rest
}

/// Exact to about six digits for angles up to 1 in either direction.
pub fn sin_cos(v: f32) -> (f32, f32) {
    let q = v * v;
    let sin = v * (1.0 - q / 6.0 * (1.0 - q / 20.0 * (1.0 - q / 42.0 * (1.0 - q / 72.0))));
    let cos = 1.0 - q / 2.0 * (1.0 - q / 12.0 * (1.0 - q / 30.0 * (1.0 - q / 56.0)));
    (sin, cos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_the_standard_library() {
        for i in -1000..=1000 {
            let (v, angle) = (i as f32 * 0.02, i as f32 * 0.001);
            assert!((exp(v) / v.exp() - 1.0).abs() < 4e-6, "exp {v}");
            let (sin, cos) = sin_cos(angle);
            assert!((sin - angle.sin()).abs() < 1e-6 && (cos - angle.cos()).abs() < 1e-6, "{angle}");
            assert_eq!(sqrt(v.abs()), v.abs().sqrt());
        }
        assert!(exp(-1000.0) < 1e-37);
    }
}
