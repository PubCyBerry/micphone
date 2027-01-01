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
const NO_RESTART: usize = usize::MAX;

/// How long the ring is watched before surplus sound is dropped: 30 s.
const OBSERVED: usize = 30 * 48_000;
/// What an underrun adds to the target, and at most in total: 5 ms and 60 ms.
const STEP: usize = 240;
const MAX_EXTRA: usize = 2880;
/// Surplus that is worth a cut: 5 ms.
const SURPLUS: usize = 240;
/// Length of the transition that hides a cut: 5 ms.
const FADE: usize = 240;
/// Sound beyond the target that is kept until it is known to be surplus: 100 ms. Wi-Fi often delivers several
/// packets at once.
const HEADROOM: usize = 4800;
/// Most sound in one delivery. Phones hand over up to 20 ms at once.
const BURST: usize = 960;

#[repr(align(64))]
struct CacheAlignedAtomicUsize(AtomicUsize);

pub struct LockFreeJitterBuffer {
    write_pos: CacheAlignedAtomicUsize,
    read_pos: CacheAlignedAtomicUsize,

    target_samples: AtomicUsize,
    max_samples: AtomicUsize,
    primed: AtomicBool,
    dtx_silent: AtomicBool,
    /// Position before which everything is to be dropped, until the consumer has done it.
    restart_at: AtomicUsize,

    pub packets_received: AtomicU32,
    pub packets_lost: AtomicU32,
    pub underruns: AtomicU32,
    pub overruns: AtomicU32,
    last_seq: AtomicU32,
    has_seq: AtomicBool,
    /// Samples on top of the target, because the network needs more. Consumer only, like the next two.
    extra: AtomicUsize,
    /// Fewest samples that were left after a pop, and the samples popped since then.
    least_left: AtomicUsize,
    observed: AtomicUsize,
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
        Self {
            write_pos: CacheAlignedAtomicUsize(AtomicUsize::new(0)),
            read_pos: CacheAlignedAtomicUsize(AtomicUsize::new(0)),
            target_samples: AtomicUsize::new(initial_target_samples),
            max_samples: AtomicUsize::new(initial_target_samples + HEADROOM),
            primed: AtomicBool::new(false),
            dtx_silent: AtomicBool::new(false),
            restart_at: AtomicUsize::new(NO_RESTART),
            packets_received: AtomicU32::new(0),
            packets_lost: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
            overruns: AtomicU32::new(0),
            last_seq: AtomicU32::new(0),
            has_seq: AtomicBool::new(false),
            extra: AtomicUsize::new(0),
            least_left: AtomicUsize::new(usize::MAX),
            observed: AtomicUsize::new(0),
            captured: AtomicU64::new(NOT_CAPTURED),
            cells: [ZERO_CELL; RING_CAPACITY],
        }
    }

    #[inline]
    pub fn set_target_samples(&self, samples: usize) {
        let clamped = samples.clamp(240, RING_CAPACITY / 2);
        self.target_samples.store(clamped, Ordering::Relaxed);
        self.max_samples.store(clamped + HEADROOM, Ordering::Relaxed);
    }

    #[inline]
    pub fn target_samples(&self) -> usize {
        self.target_samples.load(Ordering::Relaxed)
    }

    /// Whether sound comes out, rather than being collected until there is enough.
    #[inline]
    pub fn is_playing(&self) -> bool {
        self.primed.load(Ordering::Relaxed)
    }

    /// Notify buffer that transmitter entered DTX battery-saving silence mode.
    #[inline]
    pub fn mark_dtx_silence(&self) {
        self.dtx_silent.store(true, Ordering::Release);
    }

    #[inline]
    pub fn buffered_samples(&self) -> usize {
        // In this order the write position cannot be behind.
        let r = self.start();
        self.write_pos.0.load(Ordering::Acquire).wrapping_sub(r)
    }

    /// Where the next pop begins.
    fn start(&self) -> usize {
        let restart = self.restart_at.load(Ordering::Acquire);
        let r = self.read_pos.0.load(Ordering::Acquire);
        if restart == NO_RESTART { r } else { restart.max(r) }
    }

    /// Any thread may call this. The consumer alone moves `read_pos`, so it drops the old sound on its next pop.
    pub fn reset_counters_and_stream(&self) {
        self.has_seq.store(false, Ordering::Relaxed);
        self.dtx_silent.store(false, Ordering::Relaxed);
        self.captured.store(NOT_CAPTURED, Ordering::Relaxed);
        self.restart_at.store(self.write_pos.0.load(Ordering::Acquire), Ordering::Release);
    }

    fn take_restart(&self) {
        let at = self.restart_at.load(Ordering::Acquire);
        if at == NO_RESTART {
            return;
        }
        self.read_pos.0.store(self.start(), Ordering::Release);
        self.primed.store(false, Ordering::Relaxed);
        self.extra.store(0, Ordering::Relaxed);
        self.watch_again();
        // A newer request stays for the next pop.
        let _ = self.restart_at.compare_exchange(at, NO_RESTART, Ordering::AcqRel, Ordering::Relaxed);
    }

    /// Consumer: drops everything instead of playing it, so that nothing from before a mute is heard after it.
    pub fn drain(&self) {
        self.read_pos.0.store(self.write_pos.0.load(Ordering::Acquire), Ordering::Release);
        self.primed.store(false, Ordering::Relaxed);
    }

    /// When the next sample to be popped was captured, in microseconds.
    pub fn next_captured_us(&self) -> Option<u32> {
        let mark = self.captured.load(Ordering::Acquire);
        if mark == NOT_CAPTURED {
            return None;
        }
        let behind = (mark as u32).wrapping_sub(self.start() as u32) as i32;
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

        let mut w = self.write_pos.0.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(self.start());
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
        self.take_restart();
        let w = self.write_pos.0.load(Ordering::Acquire);
        let mut r = self.read_pos.0.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);

        let extra = self.extra.load(Ordering::Relaxed);
        let target = self.target_samples.load(Ordering::Relaxed);
        if !self.primed.load(Ordering::Relaxed) {
            if avail < (target + extra).max(out.len()) {
                out.fill(0);
                return 0;
            }
            self.primed.store(true, Ordering::Relaxed);
            // After a stall everything arrives at once. Playing all of it would keep the delay of the stall.
            r = r.wrapping_add(avail.saturating_sub(target + extra + BURST));
        }
        let avail = w.wrapping_sub(r);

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
                self.extra.store((extra + STEP).min(MAX_EXTRA), Ordering::Relaxed);
                self.watch_again();
            }
            return avail;
        }

        let skip = self.surplus(avail, needed, target);
        let at = |pos: usize| unsafe { *self.cells[pos & RING_MASK].get() } as i32;
        let fade = if skip > 0 { FADE.min(needed) } else { 0 };
        for (i, slot) in out.iter_mut().enumerate() {
            let next = at(r.wrapping_add(skip + i));
            *slot = if i < fade {
                let (old, w) = (at(r.wrapping_add(i)), i as i32);
                ((old * (fade as i32 - w) + next * w) / fade as i32) as i16
            } else {
                next as i16
            };
        }
        self.read_pos.0.store(r.wrapping_add(skip + needed), Ordering::Release);
        needed
    }

    fn watch_again(&self) {
        self.least_left.store(usize::MAX, Ordering::Relaxed);
        self.observed.store(0, Ordering::Relaxed);
    }

    /// How many samples to skip. When more than the target was left all the time, the surplus only adds delay.
    /// It comes from stalls of the network, and from a phone whose clock is faster than the one of the PC.
    fn surplus(&self, avail: usize, needed: usize, target: usize) -> usize {
        let left = avail - needed;
        if avail > self.max_samples.load(Ordering::Relaxed) {
            self.overruns.fetch_add(1, Ordering::Relaxed);
            self.watch_again();
            return left.saturating_sub(target + self.extra.load(Ordering::Relaxed));
        }
        let least = self.least_left.load(Ordering::Relaxed).min(left);
        let observed = self.observed.load(Ordering::Relaxed) + needed;
        if observed < OBSERVED {
            self.least_left.store(least, Ordering::Relaxed);
            self.observed.store(observed, Ordering::Relaxed);
            return 0;
        }
        self.watch_again();
        let surplus = least.saturating_sub(target);
        if surplus < SURPLUS {
            return 0;
        }
        let extra = self.extra.load(Ordering::Relaxed);
        self.extra.store(extra.saturating_sub(surplus), Ordering::Relaxed);
        surplus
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
    fn surplus_sound_is_dropped_without_a_click() {
        static RING: LockFreeJitterBuffer = LockFreeJitterBuffer::new(480);
        let mut out = [0i16; 480];
        let mut phase = 0;
        let mut frame = || core::array::from_fn::<i16, 480, _>(|_| {
            phase = (phase + 1) % 240;
            let x = phase - 120;
            (if x < 0 { -120 - 2 * x } else { 2 * x - 120 } * 80) as i16
        });
        let mut push = |seq| RING.push_frame(&frame(), seq, None);

        // Ten packets at once after a stall: not all of them are kept.
        (1..=4).for_each(&mut push);
        RING.pop_into(&mut out);
        assert_eq!(RING.buffered_samples(), 480 + BURST - 480);

        // 20 ms are left after every pop, 10 ms are enough.
        let (mut last, mut trimmed) = (out[479], 0);
        for seq in 5..3100 {
            push(seq);
            let before = RING.buffered_samples();
            assert_eq!(RING.pop_into(&mut out), 480);
            trimmed += before - 480 - RING.buffered_samples();
            for s in out {
                assert!((s as i32 - last as i32).abs() <= 400, "{last} -> {s}");
                last = s;
            }
        }
        assert_eq!((trimmed, RING.buffered_samples()), (480, 480));
        assert_eq!((RING.underruns.load(Ordering::Relaxed), RING.overruns.load(Ordering::Relaxed)), (0, 0));

        // Packets in pairs leave less at times, which is no surplus.
        for seq in 0..200 {
            if seq % 2 == 0 {
                push(3100 + seq);
                push(3101 + seq);
            }
            assert_eq!(RING.pop_into(&mut out), 480);
        }
        assert_eq!(RING.buffered_samples(), 480);

        // Pairs that come after one and three pops in turn cause gaps only until there is enough extra sound.
        RING.reset_counters_and_stream();
        RING.underruns.store(0, Ordering::Relaxed);
        for seq in 0..200 {
            RING.pop_into(&mut out);
            if matches!(seq % 4, 0 | 3) {
                push(4000 + seq);
                push(4001 + seq);
            }
            if seq == 40 {
                assert!((1..=4).contains(&RING.underruns.swap(0, Ordering::Relaxed)));
            }
        }
        assert_eq!(RING.underruns.load(Ordering::Relaxed), 0);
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

    #[test]
    fn a_restart_during_playback_never_brings_old_sound_back() {
        static RING: LockFreeJitterBuffer = LockFreeJitterBuffer::new(240);
        const FRAMES: i16 = 30_000;
        let producer = std::thread::spawn(|| {
            for n in 1..=FRAMES {
                // Every frame consists of its number.
                RING.push_frame(&[n; 240], n as u32, None);
                if n % 7 == 0 {
                    RING.reset_counters_and_stream();
                }
                if n % 3 == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let (mut out, mut newest) = ([0i16; 240], 0);
        while !producer.is_finished() {
            // A restart between its two reads can make it count more than fits, but never less than nothing.
            assert!(RING.buffered_samples() <= FRAMES as usize * 240);
            if RING.pop_into(&mut out) < out.len() {
                continue;
            }
            for n in out {
                assert!(n >= newest, "{n} after {newest}");
                newest = n;
            }
        }
        producer.join().unwrap();
        assert!(newest > 0);
    }

    #[test]
    fn sound_from_before_a_mute_is_gone_afterwards() {
        static RING: LockFreeJitterBuffer = LockFreeJitterBuffer::new(480);
        let mut out = [0i16; 480];
        for n in 1..=3 {
            RING.push_frame(&[1000; 480], n, None);
        }
        assert_eq!(RING.pop_into(&mut out), 480);
        for n in 4..=100 {
            RING.push_frame(&[2000; 480], n, None);
            RING.drain();
        }
        assert!(!RING.is_playing());
        RING.push_frame(&[3000; 480], 101, None);
        assert_eq!(RING.pop_into(&mut out), 480);
        assert_eq!(out, [3000; 480]);
        assert_eq!(RING.overruns.load(Ordering::Relaxed), 0);
    }
}
