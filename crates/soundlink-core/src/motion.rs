//! Motion shared by both apps: how pages, states, lists and touches move.
//!
//! A piece of UI that belongs together reads one of these values, so none of its parts can move on its own.
//! Rates are per second. Distances are logical pixels (Android dp, 96-DPI px).

use crate::design::{approach, ease_out_cubic, Rgb, Spring, ThemeColors};

pub const PAGE_RATE: f32 = 5.0;
/// How far a page starts to the side when the tab changes.
pub const PAGE_SHIFT: f32 = 14.0;
pub const PAGE_OPACITY: f32 = 0.25;
/// Progress from which new text fades in where it stands.
pub const RELABEL_START: f32 = 0.25;
pub const THEME_RATE: f32 = 4.5;
pub const EXCHANGE_RATE: f32 = 4.5;
pub const TOAST_HOLD: f32 = 2.0;
/// Long enough to read the message and to reach its button.
pub const TOAST_ACTION_HOLD: f32 = 6.0;
pub const PRESS_RISE: f32 = 28.0;
pub const PRESS_FALL: f32 = 14.0;
pub const FADE_RATE: f32 = 14.0;
pub const PULSE_RATE: f32 = 2.3;

fn advance(t: &mut f32, rate: f32, dt: f32) -> bool {
    let moving = *t < 1.0;
    *t = (*t + rate * dt).min(1.0);
    moving
}

/// How often the window has to be drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pace {
    /// Not at all, until something changes.
    Still,
    /// Only the level meter and the pulse move, for which about 60 frames per second do.
    Calm,
    /// Once per refresh of the display.
    Lively,
}

impl Pace {
    pub fn of(lively: bool, calm: bool) -> Self {
        if lively { Pace::Lively } else if calm { Pace::Calm } else { Pace::Still }
    }
}

/// Time between frames, whatever the refresh rate is and however it changes. Times are in nanoseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameClock {
    last: Option<i64>,
}

impl FrameClock {
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// Seconds that the frame at `now` moves everything on.
    pub fn advance(&mut self, now: i64) -> f32 {
        /// Of the first frame, which has none before it.
        const FIRST: f32 = 1.0 / 120.0;
        /// Motion waits for a program that hangs.
        const LONGEST: f32 = 0.1;
        self.last.replace(now).map_or(FIRST, |last| (now - last) as f32 / 1e9).clamp(0.0, LONGEST)
    }

    /// Nothing moves any more. Motion that starts later has not missed the time until then.
    pub fn rest(&mut self) {
        self.last = None;
    }

    /// Whether the refresh at `now` needs a frame. A calm window leaves out every second refresh at 120 Hz, two of
    /// three at 240 Hz and none up to 90 Hz, so that its frames stay evenly spaced.
    pub fn is_due(&self, now: i64, pace: Pace) -> bool {
        const CALM: i64 = 10_800_000;
        pace != Pace::Calm || self.last.is_none_or(|last| now - last >= CALM)
    }
}

/// Entrance of the page below the header. Position and opacity apply to the page as a whole.
#[derive(Clone, Copy, Debug)]
pub struct PageMotion {
    t: f32,
    direction: f32,
    relabel: bool,
}

impl PageMotion {
    pub const fn settled() -> Self {
        Self { t: 1.0, direction: 0.0, relabel: false }
    }

    /// Enters from the right for a later tab, from the left for an earlier one, in place for 0.
    pub fn enter(&mut self, tabs_moved: f32) {
        *self = Self { t: 0.0, direction: tabs_moved.clamp(-1.0, 1.0), relabel: false };
    }

    /// Fades the text of the whole window in without moving anything.
    pub fn relabel(&mut self) {
        *self = Self { t: RELABEL_START, direction: 0.0, relabel: true };
    }

    pub fn step(&mut self, dt: f32) -> bool {
        advance(&mut self.t, PAGE_RATE, dt)
    }

    pub fn opacity(&self) -> f32 {
        PAGE_OPACITY + (1.0 - PAGE_OPACITY) * ease_out_cubic(self.t)
    }

    /// Opacity of labels outside the page, which only change together with the language.
    pub fn chrome_opacity(&self) -> f32 {
        if self.relabel { self.opacity() } else { 1.0 }
    }

    pub fn shift(&self) -> f32 {
        (1.0 - ease_out_cubic(self.t)) * self.direction * PAGE_SHIFT
    }
}

/// Crossfade between palettes.
#[derive(Clone, Copy, Debug)]
pub struct ThemeFade {
    from: ThemeColors,
    to: ThemeColors,
    t: f32,
}

impl ThemeFade {
    pub const fn new(colors: ThemeColors) -> Self {
        Self { from: colors, to: colors, t: 1.0 }
    }

    pub fn set(&mut self, colors: ThemeColors) {
        if colors != self.to {
            *self = Self { from: self.colors(), to: colors, t: 0.0 };
        }
    }

    pub fn target(&self) -> ThemeColors {
        self.to
    }

    pub fn colors(&self) -> ThemeColors {
        self.from.lerp(self.to, ease_out_cubic(self.t))
    }

    pub fn step(&mut self, dt: f32) -> bool {
        advance(&mut self.t, THEME_RATE, dt)
    }
}

/// Which side of a two-state exchange is visible at `t`, and how opaque it is.
pub fn swap(t: f32) -> (bool, f32) {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { (false, 1.0 - 2.0 * t) } else { (true, 2.0 * t - 1.0) }
}

/// One state shown by several parts: colors blend while texts and icons fade out and in, all in step.
#[derive(Clone, Copy, Debug)]
pub struct Exchange<K> {
    from: K,
    to: K,
    t: f32,
}

impl<K: Copy + PartialEq> Exchange<K> {
    pub const fn new(state: K) -> Self {
        Self { from: state, to: state, t: 1.0 }
    }

    pub fn step(&mut self, state: K, dt: f32) -> bool {
        if state != self.to {
            if state == self.from {
                (self.from, self.to, self.t) = (self.to, state, 1.0 - self.t);
            } else if self.t >= 0.5 {
                *self = Self { from: self.to, to: state, t: 0.0 };
            } else {
                self.to = state;
            }
        }
        advance(&mut self.t, EXCHANGE_RATE, dt)
    }

    /// The two states and the progress between them.
    pub fn parts(&self) -> (K, K, f32) {
        (self.from, self.to, self.t)
    }

    /// How far the exchange is on the side where `of` holds.
    pub fn amount(&self, of: impl Fn(K) -> bool) -> f32 {
        let (from, to) = (of(self.from) as u8 as f32, of(self.to) as u8 as f32);
        from + (to - from) * self.t
    }

    pub fn blend(&self, color: impl Fn(K) -> Rgb) -> Rgb {
        color(self.from).lerp(color(self.to), self.t)
    }

    /// Content to draw now and its opacity. Content that both states share does not fade.
    pub fn content<T: PartialEq>(&self, of: impl Fn(K) -> T) -> (T, f32) {
        let (from, to) = (of(self.from), of(self.to));
        if from == to {
            return (to, 1.0);
        }
        let (second, opacity) = swap(self.t);
        (if second { to } else { from }, opacity)
    }
}

/// How selected entry `index` of a control is while its pill glides, so label and pill change together.
pub fn selection(pill: f32, index: usize) -> f32 {
    (1.0 - (pill - index as f32).abs()).clamp(0.0, 1.0)
}

/// Rising and falling highlight per key: hover, press, focus, grip.
#[derive(Clone, Copy, Debug)]
pub struct Levels<K, const N: usize> {
    entries: [Option<(K, f32)>; N],
}

impl<K: Copy + PartialEq, const N: usize> Levels<K, N> {
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    pub fn get(&self, key: K) -> f32 {
        self.entries.iter().flatten().find(|(k, _)| *k == key).map_or(0.0, |(_, v)| *v)
    }

    pub fn step(&mut self, active: Option<K>, dt: f32) -> bool {
        if let Some(key) = active {
            if !self.entries.iter().flatten().any(|(k, _)| *k == key) {
                let weight = |e: &Option<(K, f32)>| e.map_or(-1.0, |(_, v)| v);
                if let Some(slot) = self.entries.iter_mut().min_by(|a, b| weight(a).total_cmp(&weight(b))) {
                    *slot = Some((key, 0.0));
                }
            }
        }
        let mut moving = false;
        for entry in &mut self.entries {
            let Some((key, value)) = entry else { continue };
            let on = active == Some(*key);
            let (target, rate) = if on { (1.0, PRESS_RISE) } else { (0.0, PRESS_FALL) };
            let (next, changed) = approach(*value, target, rate, dt);
            *value = next;
            moving |= changed;
            if !on && !changed {
                *entry = None;
            }
        }
        moving
    }
}

impl<K: Copy + PartialEq, const N: usize> Default for Levels<K, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
struct ListRow<K> {
    key: K,
    y: Spring,
    opacity: f32,
    on: f32,
}

/// Rows that appear, leave, reorder and switch on or off. Everything below follows `len`.
#[derive(Clone, Copy, Debug)]
pub struct ListMotion<K, const N: usize> {
    rows: [Option<ListRow<K>>; N],
    len: Spring,
    primed: bool,
}

impl<K: Copy + PartialEq, const N: usize> ListMotion<K, N> {
    pub const fn new() -> Self {
        Self { rows: [None; N], len: Spring::nav(0.0), primed: false }
    }

    /// `rows` lists key and on/off state from top to bottom.
    pub fn step(&mut self, rows: impl Iterator<Item = (K, bool)>, dt: f32) -> bool {
        let old = self.rows;
        self.rows = [None; N];
        let (mut count, mut moving) = (0, false);
        for (slot, (key, on)) in self.rows.iter_mut().zip(rows) {
            let (y, on) = (count as f32, on as u8 as f32);
            let fresh = ListRow { key, y: Spring::nav(y), opacity: if self.primed { 0.0 } else { 1.0 }, on };
            let mut row = old.iter().flatten().find(|r| r.key == key).copied().unwrap_or(fresh);
            row.y.set_target(y);
            moving |= row.y.step(dt);
            for (value, target) in [(&mut row.opacity, 1.0), (&mut row.on, on)] {
                let (next, changed) = approach(*value, target, FADE_RATE, dt);
                *value = next;
                moving |= changed;
            }
            *slot = Some(row);
            count += 1;
        }
        if self.primed {
            self.len.set_target(count as f32);
        } else {
            self.len.snap(count as f32);
            self.primed = true;
        }
        moving | self.len.step(dt)
    }

    /// Animated number of rows.
    pub fn len(&self) -> f32 {
        self.len.value.max(0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0.0
    }

    /// Position in rows from the top, opacity and on/off progress of `key`.
    pub fn row(&self, key: K) -> Option<(f32, f32, f32)> {
        self.rows.iter().flatten().find(|r| r.key == key).map(|r| (r.y.value, r.opacity, r.on))
    }
}

impl<K: Copy + PartialEq, const N: usize> Default for ListMotion<K, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Short message that slides out from behind the edge it is attached to.
#[derive(Clone, Copy, Debug)]
pub struct ToastMotion {
    position: Spring,
    hold: f32,
}

impl ToastMotion {
    pub const fn hidden() -> Self {
        Self { position: Spring::nav(0.0), hold: 0.0 }
    }

    pub fn show(&mut self) {
        self.show_for(TOAST_HOLD);
    }

    pub fn show_for(&mut self, seconds: f32) {
        self.hold = seconds;
        self.position.set_target(1.0);
    }

    pub fn hide(&mut self) {
        self.hold = 0.0;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let holding = self.hold > 0.0;
        self.hold = (self.hold - dt).max(0.0);
        if self.hold == 0.0 {
            self.position.set_target(0.0);
        }
        self.position.step(dt) | holding
    }

    /// 0 is fully hidden and 1 fully out.
    pub fn position(&self) -> f32 {
        self.position.value.clamp(0.0, 1.0)
    }
}

/// Input level with a falling peak marker.
#[derive(Clone, Copy, Debug, Default)]
pub struct LevelMeter {
    pub level: f32,
    pub peak: f32,
    hold: f32,
}

impl LevelMeter {
    pub fn step(&mut self, target: f32, dt: f32) -> bool {
        const ATTACK: f32 = 26.0;
        const RELEASE: f32 = 9.5;
        const PEAK_HOLD: f32 = 0.45;
        const PEAK_FALL: f32 = 0.65;
        let rate = if target > self.level { ATTACK } else { RELEASE };
        let (level, moving) = approach(self.level, target, rate, dt);
        self.level = level;
        if level >= self.peak {
            (self.peak, self.hold) = (level, PEAK_HOLD);
            return moving;
        }
        if self.hold > 0.0 {
            self.hold -= dt;
        } else {
            self.peak = (self.peak - dt * PEAK_FALL).max(0.0);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 120.0;

    fn settle(mut step: impl FnMut() -> bool) -> usize {
        (0..600).take_while(|_| step()).count()
    }

    #[test]
    fn calm_frames_are_evenly_spaced() {
        for (hz, every) in [(24, 1), (60, 1), (75, 1), (90, 1), (120, 2), (144, 2), (165, 2), (240, 3), (360, 4)] {
            let mut clock = FrameClock::default();
            let drawn: Vec<i64> = (0..hz)
                .filter(|i| {
                    // Wakeups are up to a tenth of a millisecond late.
                    let now = i * 1_000_000_000 / hz + i % 3 * 50_000;
                    clock.is_due(now, Pace::Calm) && clock.advance(now) > 0.0
                })
                .collect();
            assert!(drawn.windows(2).all(|d| d[1] - d[0] == every), "{hz} Hz: {drawn:?}");
        }
    }

    #[test]
    fn clock_ignores_pauses() {
        let mut clock = FrameClock::default();
        clock.advance(0);
        assert!((clock.advance(41_666_667) - 1.0 / 24.0).abs() < 1e-4);
        clock.rest();
        assert!(clock.advance(9_000_000_000) < 0.01);
    }

    #[test]
    fn relabel_never_moves_the_page() {
        let mut page = PageMotion::settled();
        page.enter(2.0);
        assert!(page.shift() > PAGE_SHIFT * 0.99 && page.chrome_opacity() == 1.0);
        page.relabel();
        while page.step(DT) {
            assert_eq!(page.shift(), 0.0);
            assert_eq!(page.opacity(), page.chrome_opacity());
        }
        assert_eq!(page.opacity(), 1.0);
    }

    #[test]
    fn exchange_fades_only_what_differs_and_reverses_smoothly() {
        let mut state = Exchange::new(0);
        assert!(!state.step(0, DT));
        for _ in 0..10 {
            state.step(1, DT);
        }
        let (shown, opacity) = state.content(|s| s);
        assert!(shown == 0 && opacity < 1.0);
        assert_eq!(state.content(|_| "same"), ("same", 1.0));

        let gray = |s: i32| Rgb::new(s as u8 * 200, 0, 0);
        let before = state.blend(gray).r;
        state.step(0, 0.0);
        assert!(before.abs_diff(state.blend(gray).r) <= 1);
        assert!((state.amount(|s| s == 1) * 200.0 - before as f32).abs() <= 1.0);
        settle(|| state.step(0, DT));
        assert_eq!(state.content(|s| s), (0, 1.0));
    }

    #[test]
    fn levels_fade_out_after_release_and_free_their_slot() {
        let mut press: Levels<u8, 2> = Levels::new();
        settle(|| press.step(Some(1), DT));
        assert_eq!(press.get(1), 1.0);
        press.step(None, DT);
        assert!(press.get(1) > 0.5 && press.get(1) < 1.0);
        for key in [2, 3, 4] {
            press.step(Some(key), DT);
            assert!(press.get(key) > 0.0);
        }
        settle(|| press.step(None, DT));
        assert!(press.entries.iter().all(Option::is_none));
    }

    #[test]
    fn list_starts_settled_then_animates_changes() {
        let mut list: ListMotion<u8, 4> = ListMotion::new();
        assert!(!list.step([(7, true)].into_iter(), DT));
        assert_eq!((list.len(), list.row(7)), (1.0, Some((0.0, 1.0, 1.0))));
        assert!(list.step([(9, false), (7, true)].into_iter(), DT));
        assert!(list.len() < 1.5 && list.row(7).unwrap().0 < 0.5 && list.row(9).unwrap().1 < 0.5);
        settle(|| list.step([(9, false), (7, true)].into_iter(), DT));
        assert_eq!((list.len(), list.row(7)), (2.0, Some((1.0, 1.0, 1.0))));
        settle(|| list.step([(1, false), (2, false), (3, false), (4, false), (5, false)].into_iter(), DT));
        assert_eq!((list.len(), list.row(5)), (4.0, None));
    }

    #[test]
    fn meter_and_toast_come_to_rest() {
        let mut meter = LevelMeter::default();
        settle(|| meter.step(1.0, DT));
        assert!(meter.level > 0.99);
        assert!(settle(|| meter.step(0.0, DT)) < 400);
        assert_eq!(meter.peak, 0.0);
        let mut toast = ToastMotion::hidden();
        toast.show();
        assert!(settle(|| toast.step(DT)) > 240);
        assert_eq!(toast.position(), 0.0);
    }
}
