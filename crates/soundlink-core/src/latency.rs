//! Measures how long sound takes from the microphone of one device to the output of another.
//!
//! The devices have different clocks, so a time stamp only means something on the other side together with
//! the difference between them. All times are microseconds in a `u32` that wraps around after 71 minutes.

/// Difference between the clocks of two devices, measured with ping and pong.
#[derive(Clone, Copy, Debug)]
pub struct ClockSync {
    /// Round trip time and difference of the last measurements.
    samples: [(u32, u32); 8],
    count: usize,
}

impl ClockSync {
    pub const fn new() -> Self {
        Self { samples: [(0, 0); 8], count: 0 }
    }

    /// Adds a measurement: `sent` and `received` on this clock, `answered` on the other one.
    pub fn add(&mut self, sent: u32, answered: u32, received: u32) {
        let round_trip = received.wrapping_sub(sent);
        let difference = answered.wrapping_sub(sent.wrapping_add(round_trip / 2));
        self.samples[self.count % self.samples.len()] = (round_trip, difference);
        self.count += 1;
    }

    pub fn count(&self) -> usize {
        self.count
    }

    /// What to add to a time of this clock to get the time of the other one. The fastest round trip has
    /// waited the least, so its two directions are the most alike.
    pub fn difference(&self) -> Option<u32> {
        let known = &self.samples[..self.count.min(self.samples.len())];
        known.iter().min_by_key(|(round_trip, _)| *round_trip).map(|(_, difference)| *difference)
    }
}

impl Default for ClockSync {
    fn default() -> Self {
        Self::new()
    }
}

/// Delays in packets are tenths of a millisecond, 0 when nothing is known yet.
pub fn encode_delay(us: u32) -> u16 {
    us.div_ceil(100).min(u16::MAX as u32) as u16
}

/// Moves a running average a little towards `value`. The first value is taken as it is.
pub fn smooth(average: u32, value: u32) -> u32 {
    if average == 0 {
        return value;
    }
    (average as i64 + (value as i64 - average as i64) / 16) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fastest_round_trip_decides() {
        let mut clock = ClockSync::new();
        assert_eq!(clock.difference(), None);
        // The other clock is 5 s behind, and this one is about to wrap around.
        let start = u32::MAX - 1500;
        let other = |t: u32| t.wrapping_sub(5_000_000);
        for (there, back) in [(9000, 1000), (1000, 1000), (1500, 4000)] {
            let answered = start.wrapping_add(there);
            clock.add(start, other(answered), answered.wrapping_add(back));
        }
        assert_eq!(clock.difference(), Some(0u32.wrapping_sub(5_000_000)));

        // Old measurements are replaced, because clocks drift apart.
        for _ in 0..8 {
            clock.add(0, 7000 + 3000, 6000);
        }
        assert_eq!((clock.difference(), clock.count()), (Some(7000), 11));
    }

    #[test]
    fn averages_follow_the_values() {
        let mut average = smooth(0, 20_000);
        assert_eq!(average, 20_000);
        for _ in 0..200 {
            average = smooth(average, 10_000);
        }
        assert!((10_000..10_020).contains(&average));
    }
}
