//! Real-time Zero-Dependency Speech Denoiser, Ambient Noise Suppressor & Keyboard Click Suppressor.
//!
//! Pure `#![no_std]` Rust (zero external crates, zero heap allocations per audio frame):
//! - 85 Hz 2nd-order Butterworth high-pass rumble/hum filter
//! - 512-point Radix-2 real FFT overlap-add (5.33 ms hop @ 48 kHz) grouped into 22 RNNoise-style
//!   perceptual Bark frequency bands
//! - Minima-Controlled Recursive Averaging (MCRA) environmental noise floor estimator
//! - Decision-Directed Ephraim-Malah / Soft Wiener speech gain estimator (zero musical noise)
//! - Dedicated 2.5 ms transient impulse detector & suppressor for mechanical keyboard typing & mouse clicks

use core::f32::consts::PI;

pub const FFT_SIZE: usize = 512;
pub const HOP_SIZE: usize = 256;
pub const SPEC_BINS: usize = FFT_SIZE / 2 + 1; // 257 bins (0 .. 24 kHz @ 48 kHz)
pub const NUM_BANDS: usize = 22;

/// RNNoise-aligned 22-band Bark frequency bin edges for 512-pt FFT @ 48 kHz (93.75 Hz / bin).
const BAND_EDGES: [usize; NUM_BANDS + 1] = [
    1, 2, 3, 4, 5, 6, 8, 10, 12, 15, 18, 22, 27, 33, 40, 49, 60, 74, 92, 115, 148, 196, 256,
];

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenoiseLevel {
    Off = 0,
    Balanced = 1,
    Strong = 2,
}

impl DenoiseLevel {
    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Balanced,
            2 => Self::Strong,
            _ => Self::Off,
        }
    }
}

/// Real-time 48 kHz mono speech enhancement engine (fits cleanly in ~18 KB static/heap struct).
pub struct SpeechEnhancer {
    // 85 Hz 2nd-order Butterworth HPF state (Direct Form II Transposed)
    hp_z1: f32,
    hp_z2: f32,

    // Dedicated micro-window keyboard typing / mouse click transient suppressor
    kb_env_fast: f32,
    kb_env_slow: f32,
    kb_voice_env: f32,
    kb_prev_sample: f32,
    kb_gain: f32,
    kb_hold_samples: u32,

    // 50% overlap-add buffers (512-pt window, 256-sample hop)
    in_ring: [f32; FFT_SIZE],
    out_ola: [f32; FFT_SIZE],
    out_ready: [f32; HOP_SIZE],
    hop_pos: usize,

    // Precomputed periodic Hann sqrt-window (analysis * synthesis = Hann -> exact COLA = 1.0!)
    win: [f32; FFT_SIZE],
    // Precomputed radix-2 FFT twiddle factors
    tw_re: [f32; FFT_SIZE / 2],
    tw_im: [f32; FFT_SIZE / 2],

    // 22-band perceptual noise floor & decision-directed SNR state
    noise_psd: [f32; NUM_BANDS],
    min_psd: [f32; NUM_BANDS],
    min_hold_psd: [f32; NUM_BANDS],
    prev_post_snr: [f32; NUM_BANDS],
    prev_gain: [f32; NUM_BANDS],
    frame_count: u32,
}

impl SpeechEnhancer {
    pub fn new() -> Self {
        let mut win = [0.0f32; FFT_SIZE];
        for i in 0..FFT_SIZE {
            let phase = (2.0 * PI * (i as f32)) / (FFT_SIZE as f32);
            // sqrt(Hann) for both analysis and synthesis gives exact COLA sum = 1.0 at 50% overlap
            let h = 0.5 * (1.0 - cos_approx(phase));
            win[i] = sqrt_approx(h.max(0.0));
        }

        let mut tw_re = [0.0f32; FFT_SIZE / 2];
        let mut tw_im = [0.0f32; FFT_SIZE / 2];
        for k in 0..(FFT_SIZE / 2) {
            let ang = -2.0 * PI * (k as f32) / (FFT_SIZE as f32);
            tw_re[k] = cos_approx(ang);
            tw_im[k] = sin_approx(ang);
        }

        Self {
            hp_z1: 0.0,
            hp_z2: 0.0,
            kb_env_fast: 1e-4,
            kb_env_slow: 1e-4,
            kb_voice_env: 1e-4,
            kb_prev_sample: 0.0,
            kb_gain: 1.0,
            kb_hold_samples: 0,
            in_ring: [0.0; FFT_SIZE],
            out_ola: [0.0; FFT_SIZE],
            out_ready: [0.0; HOP_SIZE],
            hop_pos: 0,
            win,
            tw_re,
            tw_im,
            noise_psd: [1e-5; NUM_BANDS],
            min_psd: [1e-5; NUM_BANDS],
            min_hold_psd: [1e-5; NUM_BANDS],
            prev_post_snr: [1.0; NUM_BANDS],
            prev_gain: [1.0; NUM_BANDS],
            frame_count: 0,
        }
    }

    /// How much later than its input the output of `process_in_place` is, in samples.
    pub fn delay(denoise: DenoiseLevel) -> usize {
        // A block waits until the next one is complete and is played while the one after it arrives.
        if denoise == DenoiseLevel::Off { 0 } else { 2 * HOP_SIZE }
    }

    /// Drops the sound that has not come out yet, and keeps what is known about the noise.
    pub fn drop_sound(&mut self) {
        self.hp_z1 = 0.0;
        self.hp_z2 = 0.0;
        self.in_ring = [0.0; FFT_SIZE];
        self.out_ola = [0.0; FFT_SIZE];
        self.out_ready = [0.0; HOP_SIZE];
        self.hop_pos = 0;
    }

    pub fn reset(&mut self) {
        self.drop_sound();
        self.kb_env_fast = 1e-4;
        self.kb_env_slow = 1e-4;
        self.kb_voice_env = 1e-4;
        self.kb_prev_sample = 0.0;
        self.kb_gain = 1.0;
        self.kb_hold_samples = 0;
        self.noise_psd = [1e-5; NUM_BANDS];
        self.min_psd = [1e-5; NUM_BANDS];
        self.min_hold_psd = [1e-5; NUM_BANDS];
        self.prev_post_snr = [1.0; NUM_BANDS];
        self.prev_gain = [1.0; NUM_BANDS];
        self.frame_count = 0;
    }

    /// Processes a mono 48 kHz `f32` buffer (`-1.0..1.0`) in-place.
    /// Zero heap allocations; safe for real-time WASAPI / AAudio threads.
    pub fn process_in_place(
        &mut self,
        samples: &mut [f32],
        denoise: DenoiseLevel,
        keyboard_suppress: bool,
    ) {
        if denoise == DenoiseLevel::Off && !keyboard_suppress {
            return;
        }

        // 85 Hz 2nd-order Butterworth HPF @ 48 kHz
        const B0: f32 = 0.992166;
        const B1: f32 = -1.984332;
        const B2: f32 = 0.992166;
        const A1: f32 = -1.984270;
        const A2: f32 = 0.984394;

        for s in samples.iter_mut() {
            let raw = *s;
            // Stage 1: High-pass rumble & hum filter
            let y_hp = B0 * raw + self.hp_z1;
            self.hp_z1 = B1 * raw - A1 * y_hp + self.hp_z2;
            self.hp_z2 = B2 * raw - A2 * y_hp;

            // Stage 2: Dedicated Keyboard Typing & Mouse Click Transient Suppressor
            let x_after_kb = if keyboard_suppress {
                self.suppress_keyboard_sample(y_hp)
            } else {
                y_hp
            };

            // If spectral ambient denoiser is off, output immediately (0 ms added latency!)
            if denoise == DenoiseLevel::Off {
                *s = x_after_kb;
                continue;
            }

            // Stage 3: 512-pt 22-Band Bark Spectral Overlap-Add Denoiser (5.33 ms hop)
            let out_sample = self.out_ready[self.hop_pos];
            self.in_ring[HOP_SIZE + self.hop_pos] = x_after_kb;
            self.hop_pos += 1;

            if self.hop_pos == HOP_SIZE {
                self.process_spectral_frame(denoise, keyboard_suppress);
                self.hop_pos = 0;
            }
            *s = out_sample;
        }
    }

    #[inline]
    fn suppress_keyboard_sample(&mut self, x: f32) -> f32 {
        // High-frequency derivative emphasizes broadband clicks/clacks (>3 kHz)
        let hf = (x - self.kb_prev_sample).abs();
        // Low-frequency sum emphasizes vocal fundamentals (100-1500 Hz)
        let lf = (x + self.kb_prev_sample).abs() * 0.5;
        self.kb_prev_sample = x;

        // Fast attack (0.8 ms) vs slow baseline (60 ms) envelopes
        self.kb_env_fast += (hf - self.kb_env_fast) * 0.035;
        self.kb_env_slow += (hf - self.kb_env_slow) * 0.0008;
        self.kb_voice_env += (lf - self.kb_voice_env) * 0.004;

        // Keystroke signature: sharp impulsive HF jump (> 3.2x slow baseline) with weak voiced LF ratio
        let impulse_ratio = self.kb_env_fast / self.kb_env_slow.max(0.0015);
        let hf_over_lf = self.kb_env_fast / self.kb_voice_env.max(0.0015);
        let is_click = self.kb_env_fast > 0.012 && impulse_ratio > 3.0 && hf_over_lf > 0.72;

        if is_click {
            // Hold ducking briefly across the ~16 ms mechanical switch clack decay
            self.kb_hold_samples = 768; // 16 ms @ 48 kHz
        } else if self.kb_hold_samples > 0 {
            self.kb_hold_samples -= 1;
        }

        let target_gain = if self.kb_hold_samples > 0 { 0.08 } else { 1.0 }; // -22 dB ducking
        let rate = if target_gain < self.kb_gain { 0.08 } else { 0.0025 }; // ~0.5 ms attack, ~20 ms smooth release
        self.kb_gain += (target_gain - self.kb_gain) * rate;
        x * self.kb_gain
    }

    fn process_spectral_frame(&mut self, denoise: DenoiseLevel, keyboard_suppress: bool) {
        self.frame_count = self.frame_count.wrapping_add(1);

        let mut re = [0.0f32; FFT_SIZE];
        let mut im = [0.0f32; FFT_SIZE];
        for i in 0..FFT_SIZE {
            re[i] = self.in_ring[i] * self.win[i];
        }

        // Shift input ring left by HOP_SIZE for next overlap window
        self.in_ring.copy_within(HOP_SIZE..FFT_SIZE, 0);

        self.fft_radix2(&mut re, &mut im, false);

        // Compute power in each of the 22 perceptual Bark bands
        let mut band_energy = [0.0f32; NUM_BANDS];
        for b in 0..NUM_BANDS {
            let lo = BAND_EDGES[b];
            let hi = BAND_EDGES[b + 1];
            let mut sum = 0.0f32;
            for k in lo..hi {
                sum += re[k] * re[k] + im[k] * im[k];
            }
            band_energy[b] = sum / ((hi - lo).max(1) as f32);
        }

        // Detect broadband impulsive click in FFT domain too (extra guard for keyboard clicks)
        let mut vocal_e = 0.0f32;
        for b in 2..11 {
            vocal_e += band_energy[b];
        }
        let mut hi_e = 0.0f32;
        for b in 13..21 {
            hi_e += band_energy[b];
        }
        let spectral_click = keyboard_suppress && hi_e > vocal_e * 1.15 && hi_e > 0.02;

        // Bootstrap noise floor quickly during the initial ~160 ms (30 frames)
        if self.frame_count <= 30 {
            let a = 1.0 / (self.frame_count as f32);
            for b in 0..NUM_BANDS {
                if self.frame_count == 1 {
                    self.noise_psd[b] = band_energy[b].max(1e-7);
                    self.min_psd[b] = self.noise_psd[b];
                    self.min_hold_psd[b] = self.noise_psd[b];
                } else {
                    self.noise_psd[b] = self.noise_psd[b] * (1.0 - a) + band_energy[b] * a;
                    self.min_psd[b] = self.min_psd[b].min(band_energy[b]).max(1e-8);
                    self.min_hold_psd[b] = self.min_psd[b];
                }
            }
        } else {
            // MCRA: Track sliding minimum every 180 frames (~0.96 s) to follow changing ambient noise
            let reset_min = (self.frame_count % 180) == 0;
            for b in 0..NUM_BANDS {
                let e = band_energy[b];
                if e < self.min_hold_psd[b] {
                    self.min_hold_psd[b] = e.max(1e-8);
                }
                if reset_min {
                    self.min_psd[b] = self.min_hold_psd[b];
                    self.min_hold_psd[b] = e.max(1e-8);
                } else if e < self.min_psd[b] {
                    self.min_psd[b] = e.max(1e-8);
                }

                // Estimate speech presence ratio vs local minimum
                let ratio = e / self.min_psd[b].max(1e-8);
                let speech_prob = ((ratio - 1.6) / 3.2).clamp(0.0, 1.0);
                // Freeze noise adaptation when speech is present; adapt smoothly on ambient noise
                let alpha_n = 0.94 + 0.058 * speech_prob;
                let clamped_e = e.min(self.noise_psd[b] * 2.5);
                self.noise_psd[b] = (alpha_n * self.noise_psd[b] + (1.0 - alpha_n) * clamped_e).max(1e-8);
            }
        }

        // Compute Ephraim-Malah Decision-Directed perceptual Wiener gains
        let (over_sub, gain_floor) = match denoise {
            DenoiseLevel::Strong => (1.85f32, 0.045f32),   // ~ -27 dB floor
            DenoiseLevel::Balanced => (1.35f32, 0.14f32),  // ~ -17 dB floor
            DenoiseLevel::Off => (0.0, 1.0),
        };

        let mut band_gain = [1.0f32; NUM_BANDS];
        for b in 0..NUM_BANDS {
            let noise = (self.noise_psd[b] * over_sub).max(1e-8);
            let post_snr = (band_energy[b] / noise).min(100.0);
            let prev_g = self.prev_gain[b];
            // Decision-Directed a priori SNR (alpha_dd = 0.92 suppresses musical noise!)
            let prior_snr =
                (0.92 * prev_g * prev_g * self.prev_post_snr[b] + 0.08 * (post_snr - 1.0).max(0.0))
                    .max(0.0);

            let wiener = prior_snr / (1.0 + prior_snr);
            // Soft speech presence weighting
            let spp = (prior_snr / (prior_snr + 0.55)).clamp(0.0, 1.0);
            let mut g = (wiener * (0.25 + 0.75 * spp)).max(gain_floor);

            if spectral_click && b >= 12 {
                g *= 0.25; // extra high-band attenuation during impulsive keyboard strikes
            }

            // Smooth temporal gain transition (fast attack, smooth release)
            let smooth = if g > prev_g { 0.45 } else { 0.72 };
            g = smooth * prev_g + (1.0 - smooth) * g;

            self.prev_post_snr[b] = post_snr;
            self.prev_gain[b] = g;
            band_gain[b] = g;
        }

        // Slight 3-tap inter-band smoothing to eliminate any frequency-edge harshness
        let mut smooth_gain = band_gain;
        for b in 1..(NUM_BANDS - 1) {
            smooth_gain[b] = 0.2 * band_gain[b - 1] + 0.6 * band_gain[b] + 0.2 * band_gain[b + 1];
        }

        // Apply gains to positive & conjugate-symmetric negative FFT bins
        re[0] *= gain_floor;
        im[0] = 0.0;
        for b in 0..NUM_BANDS {
            let g = smooth_gain[b];
            for k in BAND_EDGES[b]..BAND_EDGES[b + 1] {
                re[k] *= g;
                im[k] *= g;
                if k > 0 && k < FFT_SIZE / 2 {
                    let mirror = FFT_SIZE - k;
                    re[mirror] *= g;
                    im[mirror] *= g;
                }
            }
        }
        re[FFT_SIZE / 2] *= smooth_gain[NUM_BANDS - 1];
        im[FFT_SIZE / 2] = 0.0;

        self.fft_radix2(&mut re, &mut im, true);

        // Synthesis window + Overlap-Add
        let inv_n = 1.0 / (FFT_SIZE as f32);
        for i in 0..FFT_SIZE {
            self.out_ola[i] += re[i] * inv_n * self.win[i];
        }
        self.out_ready.copy_from_slice(&self.out_ola[..HOP_SIZE]);
        self.out_ola.copy_within(HOP_SIZE..FFT_SIZE, 0);
        self.out_ola[HOP_SIZE..FFT_SIZE].fill(0.0);
    }

    fn fft_radix2(&self, re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], inverse: bool) {
        // Bit-reversal permutation
        let mut j = 0usize;
        for i in 1..FFT_SIZE {
            let mut bit = FFT_SIZE >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j ^= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }

        // Cooley-Tukey butterflies using precomputed twiddles
        let mut len = 2usize;
        while len <= FFT_SIZE {
            let half = len >> 1;
            let step = FFT_SIZE / len;
            let mut start = 0usize;
            while start < FFT_SIZE {
                for k in 0..half {
                    let tw_idx = k * step;
                    let wr = self.tw_re[tw_idx];
                    let wi = if inverse { -self.tw_im[tw_idx] } else { self.tw_im[tw_idx] };
                    let a = start + k;
                    let b = a + half;
                    let tr = wr * re[b] - wi * im[b];
                    let ti = wr * im[b] + wi * re[b];
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
                start += len;
            }
            len <<= 1;
        }
    }
}

impl Default for SpeechEnhancer {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Pure `#![no_std]` Fast Math Helpers (zero libm / external crate dependencies!)
// ============================================================================

#[inline]
fn sqrt_approx(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = f32::from_bits(0x1fbd_1df5 + (x.to_bits() >> 1));
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    y
}

#[inline]
fn sin_approx(mut x: f32) -> f32 {
    const TWO_PI: f32 = 2.0 * PI;
    while x > PI {
        x -= TWO_PI;
    }
    while x < -PI {
        x += TWO_PI;
    }
    // Fold into [-PI/2, PI/2]
    if x > PI * 0.5 {
        x = PI - x;
    } else if x < -PI * 0.5 {
        x = -PI - x;
    }
    let x2 = x * x;
    x * (1.0 - x2 * (1.0 / 6.0 - x2 * (1.0 / 120.0 - x2 * (1.0 / 5040.0))))
}

#[inline]
fn cos_approx(x: f32) -> f32 {
    sin_approx(x + PI * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prng_noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let u = ((*seed >> 8) as f32) / 16_777_216.0;
        (u * 2.0 - 1.0) * 0.05
    }

    #[test]
    fn dropped_sound_does_not_come_out_later() {
        let mut enh = SpeechEnhancer::new();
        let mut pass = |drop: bool| {
            let mut tone: [f32; 480] = core::array::from_fn(|i| 0.5 * sin_approx(2.0 * PI * ((i % 48) as f32) / 48.0));
            enh.process_in_place(&mut tone, DenoiseLevel::Balanced, true);
            if drop {
                enh.drop_sound();
            }
            let mut silence = [0.0f32; 960];
            enh.process_in_place(&mut silence, DenoiseLevel::Balanced, true);
            silence.iter().fold(0.0f32, |peak, x| peak.max(x.abs()))
        };
        assert!(pass(false) > 0.05);
        assert_eq!(pass(true), 0.0);
    }

    #[test]
    fn denoise_reduces_ambient_noise_and_preserves_voice() {
        let mut enh = SpeechEnhancer::new();
        let mut seed = 0x1234_5678u32;

        // 1. Feed 0.6 s of stationary ambient noise so MCRA converges
        let mut noise_buf = [0.0f32; 480];
        let mut in_noise_pow = 0.0f32;
        let mut out_noise_pow = 0.0f32;
        for f in 0..60 {
            for s in &mut noise_buf {
                *s = prng_noise(&mut seed);
            }
            let e_in: f32 = noise_buf.iter().map(|x| x * x).sum();
            enh.process_in_place(&mut noise_buf, DenoiseLevel::Strong, false);
            let e_out: f32 = noise_buf.iter().map(|x| x * x).sum();
            if f >= 40 {
                in_noise_pow += e_in;
                out_noise_pow += e_out;
            }
        }
        let noise_reduction_db = 10.0 * (in_noise_pow / out_noise_pow.max(1e-12)).log10();
        assert!(
            noise_reduction_db > 12.0,
            "expected >12 dB ambient noise reduction, got {noise_reduction_db:.1} dB"
        );

        // 2. Now feed strong voice harmonic complex + ambient noise -> voice should pass cleanly
        let mut voice_in_pow = 0.0f32;
        let mut voice_out_pow = 0.0f32;
        for f in 0..25 {
            for (i, s) in noise_buf.iter_mut().enumerate() {
                let t = ((f * 480 + i) as f32) / 48_000.0;
                let voice = 0.28 * (2.0 * PI * 220.0 * t).sin()
                    + 0.18 * (2.0 * PI * 440.0 * t).sin()
                    + 0.12 * (2.0 * PI * 880.0 * t).sin();
                *s = voice + prng_noise(&mut seed);
            }
            let e_in: f32 = noise_buf.iter().map(|x| x * x).sum();
            enh.process_in_place(&mut noise_buf, DenoiseLevel::Strong, false);
            let e_out: f32 = noise_buf.iter().map(|x| x * x).sum();
            if f >= 5 {
                voice_in_pow += e_in;
                voice_out_pow += e_out;
            }
        }
        let ratio = voice_out_pow / voice_in_pow.max(1e-9);
        assert!(
            ratio > 0.65,
            "voice was over-attenuated (retained ratio = {ratio:.2})"
        );
    }

    #[test]
    fn keyboard_suppressor_attenuates_clicks_and_preserves_voice() {
        let mut enh = SpeechEnhancer::new();
        let mut buf = [0.0f32; 480];

        // Warm up quiet baseline
        for _ in 0..10 {
            buf.fill(0.0);
            enh.process_in_place(&mut buf, DenoiseLevel::Off, true);
        }

        // Inject a sharp 5 ms high-frequency mechanical keyboard click (alternating +/-0.65)
        let mut click = [0.0f32; 480];
        for i in 40..280 {
            let decay = 1.0 - ((i - 40) as f32 / 240.0);
            let sign = if (i % 2) == 0 { 1.0 } else { -1.0 };
            click[i] = sign * 0.65 * decay;
        }
        let click_in: f32 = click.iter().map(|x| x * x).sum();
        enh.process_in_place(&mut click, DenoiseLevel::Off, true);
        let click_out: f32 = click.iter().map(|x| x * x).sum();
        let click_db = 10.0 * (click_in / click_out.max(1e-12)).log10();
        assert!(
            click_db > 10.0,
            "expected >10 dB keyboard click suppression, got {click_db:.1} dB"
        );

        // Now verify steady vocal sine passes cleanly once click hold releases
        let mut voice_in = 0.0f32;
        let mut voice_out = 0.0f32;
        for f in 0..20 {
            for (i, s) in buf.iter_mut().enumerate() {
                let t = ((f * 480 + i) as f32) / 48_000.0;
                *s = 0.35 * (2.0 * PI * 300.0 * t).sin();
            }
            let ei: f32 = buf.iter().map(|x| x * x).sum();
            enh.process_in_place(&mut buf, DenoiseLevel::Off, true);
            let eo: f32 = buf.iter().map(|x| x * x).sum();
            if f >= 8 {
                voice_in += ei;
                voice_out += eo;
            }
        }
        assert!(
            voice_out / voice_in.max(1e-9) > 0.85,
            "keyboard suppressor attenuated clean voice!"
        );
    }
}
