//! Scrolling in step with the display.
//!
//! Touch samples and frames come at their own pace. Each frame therefore asks where the finger was at a fixed time
//! before the frame, instead of showing where the last event happened to leave it. That holds for every refresh rate
//! of the display and of the digitizer, and while either of them changes. Times are nanoseconds on the clock that
//! Android uses for both, distances are device pixels.

const MS: i64 = 1_000_000;
/// How long before a frame the finger is looked up. Most samples have arrived by then.
const LATENCY: i64 = 5 * MS;
/// Samples further apart than this say nothing about where the finger goes next.
const MAX_INTERVAL: i64 = 20 * MS;
/// The last part of a gesture, which decides how fast the page goes on. A finger that rests longer stops it.
const RELEASE: i64 = 40 * MS;
/// Enough for `RELEASE` on digitizers with 480 samples per second.
const SAMPLES: usize = 24;
/// Slowest and fastest release that keeps the page moving, in dp per second.
const MIN_SPEED: f32 = 50.0;
const MAX_SPEED: f32 = 8000.0;
/// Rate per second at which the page follows the mouse wheel.
const GLIDE_RATE: f32 = 14.0;

#[derive(Clone, Copy, Debug)]
enum Motion {
    Rest,
    /// Follows the finger, last seen at this height.
    Drag(Option<f32>),
    Fling(Fling),
    Glide(f32),
}

/// A released page slows down like every other list on Android (`OverScroller`).
#[derive(Clone, Copy, Debug)]
struct Fling {
    from: f32,
    distance: f32,
    /// How long it takes, and how much of that is over, in seconds.
    length: f32,
    time: f32,
}

impl Fling {
    const INFLEXION: f32 = 0.35;
    const START_TENSION: f32 = 0.5;

    /// `density` is the number of device pixels per dp.
    fn new(from: f32, speed: f32, density: f32) -> Self {
        const FRICTION: f32 = 0.015;
        const GRAVITY_IN_INCHES: f32 = 9.80665 * 39.37;
        const LOOK_AND_FEEL: f32 = 0.84;
        let rate = 0.78f32.ln() / 0.9f32.ln();
        let drag = FRICTION * GRAVITY_IN_INCHES * 160.0 * density * LOOK_AND_FEEL;
        let power = (Self::INFLEXION * speed.abs() / drag).ln();
        let distance = drag * (rate / (rate - 1.0) * power).exp();
        Self { from, distance: distance.copysign(speed), length: (power / (rate - 1.0)).exp(), time: 0.0 }
    }

    fn y(&self) -> f32 {
        self.from + self.distance * Self::ease((self.time / self.length).min(1.0))
    }

    fn ease(t: f32) -> f32 {
        let curve = |x: f32, a: f32, b: f32| 3.0 * x * (1.0 - x) * ((1.0 - x) * a + x * b) + x * x * x;
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..16 {
            let x = (low + high) * 0.5;
            if curve(x, Self::START_TENSION * Self::INFLEXION, Self::INFLEXION) < t {
                low = x;
            } else {
                high = x;
            }
        }
        curve((low + high) * 0.5, Self::START_TENSION, 1.0)
    }
}

/// Position of a page that is taller than the window.
pub(super) struct Scroll {
    pub y: f32,
    pub max: f32,
    motion: Motion,
    /// When and how high the finger was, oldest first.
    samples: Vec<(i64, f32)>,
}

impl Scroll {
    pub const fn new() -> Self {
        Self { y: 0.0, max: 0.0, motion: Motion::Rest, samples: Vec::new() }
    }

    pub fn jump_to_top(&mut self) {
        self.y = 0.0;
        self.motion = Motion::Rest;
    }

    pub fn is_dragged(&self) -> bool {
        matches!(self.motion, Motion::Drag(_))
    }

    pub fn is_moving(&self) -> bool {
        !matches!(self.motion, Motion::Rest)
    }

    /// The finger touches the window. Returns whether it has caught a page that was still moving.
    pub fn touch(&mut self, time: i64, y: f32) -> bool {
        let caught = matches!(self.motion, Motion::Fling(_));
        self.samples.clear();
        self.track(time, y);
        if caught {
            self.drag_from(y);
        }
        caught
    }

    pub fn track(&mut self, time: i64, y: f32) {
        if self.samples.last().is_some_and(|last| time <= last.0) {
            return;
        }
        if self.samples.len() == SAMPLES {
            self.samples.remove(0);
        }
        self.samples.push((time, y));
    }

    /// The page follows the finger from now on, as if the finger had been at `y` before.
    pub fn drag_from(&mut self, y: f32) {
        self.motion = Motion::Drag(Some(y));
    }

    /// The finger on the page is another one from now on.
    pub fn change_finger(&mut self) {
        if self.is_dragged() {
            self.motion = Motion::Drag(None);
        }
        self.samples.clear();
    }

    /// The finger leaves the window.
    pub fn release(&mut self, time: i64, density: f32) {
        if !self.is_dragged() {
            return;
        }
        self.motion = Motion::Rest;
        let speed = self.speed(time).clamp(-MAX_SPEED * density, MAX_SPEED * density);
        if speed.abs() > MIN_SPEED * density && self.max > 0.0 {
            self.motion = Motion::Fling(Fling::new(self.y, speed, density));
        }
    }

    /// The system takes the gesture over.
    pub fn cancel(&mut self) {
        if self.is_dragged() {
            self.motion = Motion::Rest;
        }
    }

    /// Moves the page by a step of the mouse wheel.
    pub fn nudge(&mut self, by: f32) {
        let from = if let Motion::Glide(to) = self.motion { to } else { self.y };
        self.motion = Motion::Glide((from + by).clamp(0.0, self.max));
    }

    /// Moves on to the frame that starts at `now` and is shown `dt` seconds after the one before. Returns whether
    /// more frames follow.
    pub fn step(&mut self, now: i64, dt: f32) -> bool {
        match self.motion {
            Motion::Rest if self.y > self.max => self.motion = Motion::Glide(self.max),
            Motion::Rest => {}
            Motion::Drag(seen) => {
                if let Some(finger) = self.finger_at(now - LATENCY) {
                    self.move_by(seen.unwrap_or(finger) - finger);
                    self.motion = Motion::Drag(Some(finger));
                }
            }
            Motion::Fling(mut fling) => {
                fling.time += dt;
                let y = fling.y();
                self.y = y.clamp(0.0, self.max);
                let ends = fling.time >= fling.length || self.y != y;
                self.motion = if ends { Motion::Rest } else { Motion::Fling(fling) };
            }
            Motion::Glide(to) => {
                let to = to.min(self.max);
                self.y = to + (self.y - to) * (-GLIDE_RATE * dt).exp();
                if (self.y - to).abs() < 0.5 {
                    self.y = to;
                    self.motion = Motion::Rest;
                }
            }
        }
        self.is_moving()
    }

    fn move_by(&mut self, distance: f32) {
        self.y = (self.y + distance).clamp(0.0, self.max);
    }

    /// Height of the finger at `time`: between two samples, or ahead of the last one. Without news for longer than
    /// the samples were apart, the finger must be resting, and the guess returns to where it was seen.
    fn finger_at(&self, time: i64) -> Option<f32> {
        let after = self.samples.iter().position(|s| s.0 >= time);
        let (a, b, ahead) = match (after, self.samples.as_slice()) {
            (_, []) => return None,
            (Some(0), [first, ..]) => return Some(first.1),
            (Some(i), samples) => (samples[i - 1], samples[i], time - samples[i].0),
            (None, [only]) => return Some(only.1),
            (None, [.., a, b]) => {
                let (apart, late) = (b.0 - a.0, time - b.0);
                (*a, *b, if apart > MAX_INTERVAL { 0 } else { late.min(2 * apart - late).max(0) })
            }
        };
        Some(b.1 + (b.1 - a.1) * ahead as f32 / (b.0 - a.0) as f32)
    }

    /// Speed of the page under a finger that leaves at `time`, in pixels per second.
    fn speed(&self, time: i64) -> f32 {
        let Some(&(end, y)) = self.samples.last() else { return 0.0 };
        let start = self.samples[0].0.max(end - RELEASE);
        match self.finger_at(start) {
            Some(before) if time - end < RELEASE && end - start >= 4 * MS => (before - y) * 1e9 / (end - start) as f32,
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: i64 = 8_333_333;

    /// Moves a finger up with `speed` pixels per second while the display shows one frame after each of `gaps`.
    /// Samples are `every` apart and arrive `late`. Returns how far the page moves in each frame.
    fn drag(scroll: &mut Scroll, speed: f32, every: i64, late: i64, gaps: &[i64]) -> Vec<f32> {
        let finger = |t: i64| 2000.0 - speed * t as f32 / 1e9;
        let (mut steps, mut next, mut now) = (Vec::new(), 0, 0);
        for gap in gaps {
            now += gap;
            while next + late <= now {
                if next == 0 {
                    scroll.touch(0, finger(0));
                    scroll.drag_from(finger(0));
                } else {
                    scroll.track(next, finger(next));
                }
                next += every;
            }
            let before = scroll.y;
            assert!(scroll.step(now, *gap as f32 / 1e9));
            steps.push(scroll.y - before);
        }
        steps
    }

    /// 40 frames at 120 Hz.
    fn drag_evenly(scroll: &mut Scroll, speed: f32) -> Vec<f32> {
        drag(scroll, speed, 4_170_000, MS, &[FRAME; 40])
    }

    fn page() -> Scroll {
        Scroll { max: 100_000.0, ..Scroll::new() }
    }

    #[test]
    fn page_moves_evenly_under_a_steady_finger() {
        let hz = |rate: i64, frames: usize| vec![1_000_000_000 / rate; frames];
        let mut displays: Vec<_> = [48, 60, 75, 90, 120, 144, 165, 240].into_iter().map(|rate| hz(rate, 60)).collect();
        // A display that saves power until the finger moves, and one that cannot decide.
        displays.push([hz(24, 8), hz(60, 8), hz(120, 40), hz(80, 20)].concat());
        displays.push([hz(120, 1), hz(60, 1)].concat().repeat(30));
        for gaps in displays {
            // Digitizers from 60 to 480 samples per second, none of them in step with the display.
            for every in [16_600_000, 9_100_000, 8_300_000, 7_400_000, 4_170_000, 2_080_000] {
                for late in [MS, 3 * MS] {
                    let steps = drag(&mut page(), 1200.0, every, late, &gaps);
                    for (step, gap) in steps.iter().zip(&gaps).skip(6) {
                        let even = 1200.0 * *gap as f32 / 1e9;
                        assert!((step - even).abs() < 0.1, "{every} {late} {gap}: {step} instead of {even}");
                    }
                }
            }
        }
    }

    #[test]
    fn page_goes_on_where_the_finger_leaves_it() {
        let mut scroll = page();
        let steps = drag_evenly(&mut scroll, 3000.0);
        let up = scroll.samples.last().unwrap().0 + 2 * MS;
        scroll.release(up, 3.0);
        let (mut now, mut before, mut last) = (40 * FRAME, steps.iter().sum::<f32>(), steps[39]);
        loop {
            now += FRAME;
            let moving = scroll.step(now, FRAME as f32 / 1e9);
            let step = scroll.y - before;
            assert!(step >= 0.0 && step <= last * 1.15 && step > last - 2.0, "{step} after {last}");
            (before, last) = (scroll.y, step);
            if !moving {
                break;
            }
        }
        // `OverScroller` goes 583 pixels at this speed and density.
        let pushed = scroll.y - steps.iter().sum::<f32>();
        assert!((pushed - 583.0).abs() < 2.0, "{pushed}");
    }

    #[test]
    fn resting_finger_holds_the_page() {
        let mut scroll = page();
        drag_evenly(&mut scroll, 1200.0);
        let y = scroll.samples.last().unwrap().1;
        for frame in 41..60 {
            scroll.step(frame * FRAME, FRAME as f32 / 1e9);
        }
        assert!((scroll.y - (2000.0 - y)).abs() < 0.1);
        scroll.release(60 * FRAME, 3.0);
        assert!(!scroll.is_moving());
    }

    #[test]
    fn touch_catches_a_moving_page() {
        let mut scroll = page();
        drag_evenly(&mut scroll, 3000.0);
        scroll.release(40 * FRAME, 3.0);
        scroll.step(44 * FRAME, 0.033);
        let y = scroll.y;
        assert!(scroll.touch(45 * FRAME, 900.0) && scroll.is_dragged());
        scroll.step(46 * FRAME, 0.008);
        assert_eq!(scroll.y, y);
        scroll.release(47 * FRAME, 3.0);
        assert!(!scroll.touch(50 * FRAME, 900.0) && !scroll.is_dragged());
    }

    #[test]
    fn second_finger_takes_the_page_over_without_a_jump() {
        let mut scroll = page();
        drag_evenly(&mut scroll, 1200.0);
        let y = scroll.y;
        scroll.change_finger();
        scroll.track(41 * FRAME, 300.0);
        scroll.step(42 * FRAME, 0.008);
        assert_eq!(scroll.y, y);
        scroll.track(42 * FRAME, 290.0);
        scroll.step(43 * FRAME, 0.008);
        assert!(scroll.y > y + 1.0);
    }

    #[test]
    fn page_stays_within_its_ends() {
        let mut scroll = Scroll { max: 200.0, ..Scroll::new() };
        drag_evenly(&mut scroll, 3000.0);
        assert_eq!(scroll.y, 200.0);
        scroll.release(40 * FRAME, 3.0);
        scroll.step(42 * FRAME, 0.016);
        assert!(!scroll.is_moving() && scroll.y == 200.0);

        scroll.nudge(-500.0);
        while scroll.step(0, 0.008) {}
        assert_eq!(scroll.y, 0.0);
        scroll.nudge(300.0);
        while scroll.step(0, 0.008) {}
        assert_eq!(scroll.y, 200.0);

        // A description below an option closes.
        scroll.max = 50.0;
        assert!(scroll.step(0, 0.008) && scroll.y > 50.0);
        while scroll.step(0, 0.008) {}
        assert_eq!(scroll.y, 50.0);
    }
}
