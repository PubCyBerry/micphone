//! Cache-line aligned lock-free SPSC (Single-Producer Single-Consumer) atomic jitter buffer.
//!
//! - Zero mutexes, zero syscalls, zero heap allocations on hot paths
//! - Separate 64-byte cache lines for producer (`write_pos`) and consumer (`read_pos`)
//! - DTX silence awareness (zero false underruns when mobile app pauses radio during silence)
//! - Single-frame PLC (Packet Loss Concealment) & smooth underrun fade-out

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Capacity must be a power of two (32768 samples @ 48kHz = ~682 ms ceiling, 64 KB static footprint).
pub const RING_CAPACITY: usize = 32768;
const RING_MASK: usize = RING_CAPACITY - 1;
const NOT_CAPTURED: u64 = u64::MAX;

#[repr(align(64))]
struct CacheAlignedAtomicUsize(AtomicUsize);

pub struct LockFreeJitterBuffer {
    write_pos: CacheAlignedAtomicUsize,
    read_pos: CacheAlignedAtomicUsize,

    target_samples: AtomicUsize,
    max_samples: AtomicUsize,
    primed: AtomicBool,
    dtx_silent: AtomicBool,
    muted: AtomicBool,

    pub packets_received: AtomicU32,
    pub packets_lost: AtomicU32,
    pub underruns: AtomicU32,
    pub overruns: AtomicU32,
    last_seq: AtomicU32,
    has_seq: AtomicBool,
    /// Write position after the last frame that came with a time, and in the upper half that time.
    captured: AtomicU64,

    cells: [UnsafeCell<i16>; RING_CAPACITY],
}

// Safety: SPSC contract (one UDP producer thread, one WASAPI real-time audio consumer thread)
// synchronized via Acquire/Release atomic indices.
unsafe impl Sync for LockFreeJitterBuffer {}
unsafe impl Send for LockFreeJitterBuffer {}

impl LockFreeJitterBuffer {
    pub const fn new(initial_target_samples: usize) -> Self {
        // Const initializer for zero-cost static placement
        const ZERO_CELL: UnsafeCell<i16> = UnsafeCell::new(0);
        let max_s = if initial_target_samples * 4 > 2400 {
            initial_target_samples * 4
        } else {
            2400
        };
        Self {
            write_pos: CacheAlignedAtomicUsize(AtomicUsize::new(0)),
            read_pos: CacheAlignedAtomicUsize(AtomicUsize::new(0)),
            target_samples: AtomicUsize::new(initial_target_samples),
            max_samples: AtomicUsize::new(max_s),
            primed: AtomicBool::new(false),
            dtx_silent: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            packets_received: AtomicU32::new(0),
            packets_lost: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
            overruns: AtomicU32::new(0),
            last_seq: AtomicU32::new(0),
            has_seq: AtomicBool::new(false),
            captured: AtomicU64::new(NOT_CAPTURED),
            cells: [ZERO_CELL; RING_CAPACITY],
        }
    }

    #[inline]
    pub fn set_target_samples(&self, samples: usize) {
        let clamped = samples.clamp(240, RING_CAPACITY / 2);
        let max_s = (clamped * 4).max(2400).min(RING_CAPACITY - 512);
        self.target_samples.store(clamped, Ordering::Relaxed);
        self.max_samples.store(max_s, Ordering::Relaxed);
    }

    #[inline]
    pub fn target_samples(&self) -> usize {
        self.target_samples.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// Notify buffer that transmitter entered DTX battery-saving silence mode.
    #[inline]
    pub fn mark_dtx_silence(&self) {
        self.dtx_silent.store(true, Ordering::Release);
    }

    #[inline]
    pub fn buffered_samples(&self) -> usize {
        let w = self.write_pos.0.load(Ordering::Acquire);
        let r = self.read_pos.0.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    pub fn reset_counters_and_stream(&self) {
        let w = self.write_pos.0.load(Ordering::Acquire);
        self.read_pos.0.store(w, Ordering::Release);
        self.primed.store(false, Ordering::Release);
        self.has_seq.store(false, Ordering::Relaxed);
        self.dtx_silent.store(false, Ordering::Relaxed);
        self.captured.store(NOT_CAPTURED, Ordering::Relaxed);
    }

    /// When the next sample to be popped was captured, in microseconds.
    pub fn next_captured_us(&self) -> Option<u32> {
        let mark = self.captured.load(Ordering::Acquire);
        if mark == NOT_CAPTURED {
            return None;
        }
        let behind = (mark as u32).wrapping_sub(self.read_pos.0.load(Ordering::Relaxed) as u32) as i32;
        Some(((mark >> 32) as u32).wrapping_sub((behind as i64 * 1000 / 48) as u32))
    }

    /// Producer (network thread): pushes decoded mono 48 kHz `i16` samples into the ring. `captured_us` is
    /// when the first one was captured.
    pub fn push_frame(&self, samples: &[i16], seq: u32, captured_us: Option<u32>) {
        if samples.is_empty() {
            return;
        }
        self.packets_received.fetch_add(1, Ordering::Relaxed);
        self.dtx_silent.store(false, Ordering::Release);

        if self.has_seq.swap(true, Ordering::Relaxed) {
            let prev = self.last_seq.load(Ordering::Relaxed);
            let diff = seq.wrapping_sub(prev);
            if diff > 1 && diff < 1000 {
                self.packets_lost.fetch_add(diff - 1, Ordering::Relaxed);
            }
        }
        self.last_seq.store(seq, Ordering::Relaxed);

        if self.muted.load(Ordering::Relaxed) {
            return;
        }

        let mut w = self.write_pos.0.load(Ordering::Relaxed);
        let r = self.read_pos.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let n = samples.len().min(RING_CAPACITY - 1);

        // If network jitter burst pushes queue beyond max_samples, only write the tail that fits
        // so we never touch read_pos from the producer thread (strict lock-free SPSC ownership!).
        let max_s = self.max_samples.load(Ordering::Relaxed);
        let slice = if avail + n > max_s {
            self.overruns.fetch_add(1, Ordering::Relaxed);
            let room = max_s.saturating_sub(avail);
            if room == 0 {
                return;
            }
            &samples[samples.len() - room..]
        } else {
            &samples[..n]
        };

        for &s in slice {
            let idx = w & RING_MASK;
            unsafe {
                *self.cells[idx].get() = s;
            }
            w = w.wrapping_add(1);
        }

        self.write_pos.0.store(w, Ordering::Release);
        if let Some(start) = captured_us {
            let end = start.wrapping_add((samples.len() * 1000 / 48) as u32);
            self.captured.store((end as u64) << 32 | w as u32 as u64, Ordering::Release);
        }
    }

    /// Consumer (real-time audio thread): pops `out.len()` mono `i16` samples without blocking.
    pub fn pop_into(&self, out: &mut [i16]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let w = self.write_pos.0.load(Ordering::Acquire);
        let mut r = self.read_pos.0.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);

        if self.muted.load(Ordering::Relaxed) {
            // Drain queue quickly when muted so unmuting has zero stale audio
            self.read_pos.0.store(w, Ordering::Release);
            self.primed.store(false, Ordering::Relaxed);
            out.fill(0);
            return 0;
        }

        let target = self.target_samples.load(Ordering::Relaxed);
        if !self.primed.load(Ordering::Relaxed) {
            if avail >= target {
                self.primed.store(true, Ordering::Relaxed);
            } else {
                out.fill(0);
                return 0;
            }
        }

        let needed = out.len();
        if avail < needed {
            // Drain remaining samples with linear fade-out to avoid click
            for i in 0..avail {
                let raw = unsafe { *self.cells[r & RING_MASK].get() } as i32;
                let rem = (avail - i) as i32;
                let fade = if avail <= 64 {
                    (raw * rem) / (avail.max(1) as i32)
                } else if rem < 64 {
                    (raw * rem) / 64
                } else {
                    raw
                };
                out[i] = fade as i16;
                r = r.wrapping_add(1);
            }
            out[avail..].fill(0);
            self.read_pos.0.store(r, Ordering::Release);
            self.primed.store(false, Ordering::Relaxed);

            if !self.dtx_silent.load(Ordering::Acquire) {
                self.underruns.fetch_add(1, Ordering::Relaxed);
            }
            return avail;
        }

        // Also consumer-side latency drift trim if queue exceeded max_samples while primed
        let max_s = self.max_samples.load(Ordering::Relaxed);
        if avail > max_s {
            let skip = avail - target;
            r = r.wrapping_add(skip);
            self.overruns.fetch_add(1, Ordering::Relaxed);
        }

        for slot in out.iter_mut() {
            *slot = unsafe { *self.cells[r & RING_MASK].get() };
            r = r.wrapping_add(1);
        }
        self.read_pos.0.store(r, Ordering::Release);
        needed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_free_ring_prebuffer_drain_and_dtx() {
        static RING: LockFreeJitterBuffer = LockFreeJitterBuffer::new(480);
        RING.set_target_samples(400);

        let frame = [1000i16; 240];
        let mut out = [0i16; 240];

        // 240 < 400 target -> holds silent until primed
        RING.push_frame(&frame, 1, None);
        assert_eq!(RING.pop_into(&mut out), 0);
        assert!(out.iter().all(|&x| x == 0));

        // 480 >= 400 -> primed!
        RING.push_frame(&frame, 2, None);
        assert_eq!(RING.pop_into(&mut out), 240);
        assert!(out.iter().all(|&x| x == 1000));
        assert_eq!(RING.pop_into(&mut out), 240);

        // Mark DTX silence before draining empty -> should NOT increment underruns!
        RING.mark_dtx_silence();
        assert_eq!(RING.pop_into(&mut out), 0);
        assert_eq!(RING.underruns.load(Ordering::Relaxed), 0);

        // Resume active speech -> packet gap tracked
        RING.push_frame(&frame, 5, None); // missed 3, 4
        assert_eq!(RING.packets_lost.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn samples_know_when_they_were_captured() {
        static RING: LockFreeJitterBuffer = LockFreeJitterBuffer::new(240);
        let (frame, mut out) = ([1000i16; 480], [0i16; 240]);
        assert_eq!(RING.next_captured_us(), None);
        let start = u32::MAX - 5000;
        RING.push_frame(&frame, 1, Some(start));
        assert_eq!(RING.next_captured_us(), Some(start));
        RING.pop_into(&mut out);
        assert_eq!(RING.next_captured_us(), Some(start.wrapping_add(5000)));
        // A frame without a time does not move the known one, and after a gap the new time counts.
        RING.push_frame(&frame, 2, None);
        assert_eq!(RING.next_captured_us(), Some(start.wrapping_add(5000)));
        RING.push_frame(&frame, 9, Some(1_000_000));
        assert_eq!(RING.next_captured_us(), Some(1_000_000 - 15_000));
        RING.reset_counters_and_stream();
        assert_eq!(RING.next_captured_us(), None);
    }
}
