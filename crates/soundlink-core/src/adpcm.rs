//! Stateless-per-packet 4:1 IMA ADPCM low-power audio codec from scratch.
//!
//! Compresses 16-bit PCM down to 4 bits per sample (75% smaller packets),
//! cutting mobile Wi-Fi/cellular radio transmit airtime by 4x in Eco Mode.
//! Every encoded packet carries its own 4-byte state header (`predictor`, `step_index`)
//! so packet loss never corrupts subsequent packets.

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];

const INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Clone, Copy, Debug, Default)]
pub struct AdpcmState {
    pub predictor: i32,
    pub step_index: u8,
}

#[inline]
fn encode_nibble(sample: i16, state: &mut AdpcmState) -> u8 {
    let step = STEP_TABLE[state.step_index as usize];
    let mut diff = (sample as i32) - state.predictor;
    let mut nibble: u8 = 0;
    if diff < 0 {
        nibble = 8;
        diff = -diff;
    }

    let mut vpdiff = step >> 3;
    if diff >= step {
        nibble |= 4;
        diff -= step;
        vpdiff += step;
    }
    let s1 = step >> 1;
    if diff >= s1 {
        nibble |= 2;
        diff -= s1;
        vpdiff += s1;
    }
    let s2 = step >> 2;
    if diff >= s2 {
        nibble |= 1;
        vpdiff += s2;
    }

    if (nibble & 8) != 0 {
        state.predictor -= vpdiff;
    } else {
        state.predictor += vpdiff;
    }
    state.predictor = state.predictor.clamp(-32768, 32767);

    let next_idx = (state.step_index as i32) + (INDEX_TABLE[nibble as usize] as i32);
    state.step_index = next_idx.clamp(0, 88) as u8;
    nibble
}

#[inline]
fn decode_nibble(nibble: u8, state: &mut AdpcmState) -> i16 {
    let step = STEP_TABLE[state.step_index as usize];
    let mut vpdiff = step >> 3;
    if (nibble & 4) != 0 {
        vpdiff += step;
    }
    if (nibble & 2) != 0 {
        vpdiff += step >> 1;
    }
    if (nibble & 1) != 0 {
        vpdiff += step >> 2;
    }

    if (nibble & 8) != 0 {
        state.predictor -= vpdiff;
    } else {
        state.predictor += vpdiff;
    }
    state.predictor = state.predictor.clamp(-32768, 32767);

    let next_idx = (state.step_index as i32) + (INDEX_TABLE[(nibble & 0x0F) as usize] as i32);
    state.step_index = next_idx.clamp(0, 88) as u8;
    state.predictor as i16
}

/// Encodes `samples` into `out` with a 4-byte self-synchronizing block header.
/// Returns the number of bytes written (`4 + (samples.len() + 1) / 2`), or `0` if `out` is too small.
pub fn encode_block(samples: &[i16], state: &mut AdpcmState, out: &mut [u8]) -> usize {
    if samples.is_empty() {
        return 0;
    }
    // Anchor block header on actual first sample so lost packets self-heal immediately
    state.predictor = samples[0] as i32;
    state.step_index = state.step_index.min(88);
    if samples.len() >= 2 {
        let init_diff = ((samples[1] as i32) - (samples[0] as i32)).abs();
        while (state.step_index as usize) < 88
            && STEP_TABLE[state.step_index as usize] * 2 < init_diff
        {
            state.step_index += 1;
        }
    }

    let rem_samples = samples.len() - 1;
    let packed_bytes = (rem_samples + 1) / 2;
    let needed = 4 + packed_bytes;
    if out.len() < needed {
        return 0;
    }

    let pred_bytes = (state.predictor as i16).to_le_bytes();
    out[0] = pred_bytes[0];
    out[1] = pred_bytes[1];
    out[2] = state.step_index;
    out[3] = 0;

    let mut out_idx = 4;
    let mut i = 1;
    while i < samples.len() {
        let lo = encode_nibble(samples[i], state);
        let hi = if i + 1 < samples.len() {
            encode_nibble(samples[i + 1], state)
        } else {
            0
        };
        out[out_idx] = lo | (hi << 4);
        out_idx += 1;
        i += 2;
    }
    out_idx
}

/// Decodes an IMA ADPCM block of `sample_count` samples into `out_samples`.
/// Returns the number of samples written.
pub fn decode_block(payload: &[u8], sample_count: usize, out_samples: &mut [i16]) -> usize {
    if sample_count == 0 || payload.len() < 4 || out_samples.len() < sample_count {
        return 0;
    }
    let needed_bytes = 4 + ((sample_count - 1) + 1) / 2;
    if payload.len() < needed_bytes {
        return 0;
    }

    let predictor = i16::from_le_bytes([payload[0], payload[1]]) as i32;
    let step_index = payload[2].min(88);
    let mut state = AdpcmState {
        predictor,
        step_index,
    };

    out_samples[0] = predictor as i16;
    let mut s_idx = 1;
    let mut b_idx = 4;
    while s_idx < sample_count {
        let byte = payload[b_idx];
        b_idx += 1;
        out_samples[s_idx] = decode_nibble(byte & 0x0F, &mut state);
        s_idx += 1;
        if s_idx < sample_count {
            out_samples[s_idx] = decode_nibble(byte >> 4, &mut state);
            s_idx += 1;
        }
    }
    sample_count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_roundtrip_sine_snr() {
        let mut orig = [0i16; 480];
        for i in 0..480 {
            // Smooth 500 Hz voice-band wave
            let phase = (i as f32) * 0.06544985;
            // Fast Bhaskara-like polynomial sine approximation for no_std test simplicity
            let s = (phase.sin() * 18000.0) as i16;
            orig[i] = s;
        }

        let mut st = AdpcmState::default();
        let mut pkt = [0u8; 300];
        let written = encode_block(&orig, &mut st, &mut pkt);
        assert_eq!(written, 4 + 240); // 244 bytes instead of 960 bytes!

        let mut decoded = [0i16; 480];
        let dec_n = decode_block(&pkt[..written], 480, &mut decoded);
        assert_eq!(dec_n, 480);
        assert_eq!(decoded[0], orig[0]);

        let mut sig_e = 0.0f64;
        let mut err_e = 0.0f64;
        for i in 0..480 {
            let o = orig[i] as f64;
            let e = (orig[i] as f64) - (decoded[i] as f64);
            sig_e += o * o;
            err_e += e * e;
        }
        let snr_db = 10.0 * (sig_e / err_e).log10();
        assert!(snr_db > 28.0, "expected clean voice SNR > 28 dB, got {snr_db:.1} dB");
    }
}
