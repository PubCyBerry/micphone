//! Finds layout mistakes in a drawn screen.
//!
//! The painters of both apps report every shape, icon and text while a test draws. `Recording::problems` then
//! compares the rectangles: text that does not fit, items that overlap or touch, and edges that miss each
//! other by a few pixels. Distances are in logical pixels, so one rule covers every scale.

use std::cell::RefCell;
use std::path::Path;

use soundlink_core::components::Rect;

/// Items closer than this look like one, or like a mistake.
const MIN_GAP: f32 = 4.0;
/// Content keeps this distance to the top and bottom edge of its card.
const CARD_EDGE: f32 = 8.0;
/// Edges that differ by less than this were meant to line up.
const NEAR: f32 = 3.5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Plain,
    Card,
    Button,
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Shape { role: Role },
    Icon,
    Text { text: String, align: Align, missing: i32 },
}

#[derive(Clone, Debug)]
struct Item {
    kind: Kind,
    /// Pixels the item covers.
    ink: Rect,
    layer: usize,
}

#[derive(Default)]
pub struct Recording {
    items: Vec<Item>,
    layer: usize,
}

thread_local! {
    static CURRENT: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

fn push(kind: Kind, ink: Rect) {
    CURRENT.with_borrow_mut(|r| {
        if let Some(r) = r {
            r.items.push(Item { kind, ink, layer: r.layer });
        }
    });
}

/// Records everything that `draw` reports on this thread.
pub fn record(draw: impl FnOnce()) -> Recording {
    CURRENT.set(Some(Recording::default()));
    draw();
    CURRENT.take().unwrap_or_default()
}

/// A filled area: card, button, field, switch or anything else that text must stay in or out of.
pub fn shape(rc: Rect) {
    push(Kind::Shape { role: Role::Plain }, rc);
}

/// Marks the shape drawn at `rc` as a card, which keeps its content away from its edges.
pub fn card(rc: Rect) {
    set_role(rc, Role::Card);
}

/// Marks the shape drawn at `rc` as a button.
pub fn button(rc: Rect) {
    set_role(rc, Role::Button);
}

fn set_role(rc: Rect, to: Role) {
    CURRENT.with_borrow_mut(|r| {
        let found = r.iter_mut().flat_map(|r| r.items.iter_mut().rev()).find(|i| i.ink == rc);
        if let Some(Kind::Shape { role }) = found.map(|i| &mut i.kind) {
            *role = to;
        }
    });
}

/// An icon or dot of `size` centered in `rc`.
pub fn icon(rc: Rect, size: i32) {
    let (x, y) = ((rc.x0 + rc.x1 - size) / 2, (rc.y0 + rc.y1 - size) / 2);
    push(Kind::Icon, Rect::new(x, y, x + size, y + size));
}

/// One line of text, centered vertically in `rc`. `width` is what it needs and `height` its font size.
pub fn text(rc: Rect, text: &str, width: i32, height: i32, align: Align) {
    if text.is_empty() {
        return;
    }
    let shown = width.min(rc.w());
    let x = match align {
        Align::Left => rc.x0,
        Align::Center => rc.x0 + (rc.w() - shown) / 2,
        Align::Right => rc.x1 - shown,
    };
    let y = (rc.y0 + rc.y1 - height) / 2;
    let missing = (width - rc.w()).max(height - rc.h());
    push(Kind::Text { text: text.to_string(), align, missing }, Rect::new(x, y, x + shown, y + height));
}

/// Everything after this covers what was drawn before, as a toast does.
pub fn layer() {
    CURRENT.with_borrow_mut(|r| r.iter_mut().for_each(|r| r.layer += 1));
}

/// What a screen is measured against.
pub struct Rules<'a> {
    /// Device pixels per logical pixel.
    pub unit: f32,
    pub window: Rect,
    /// Horizontal padding of a card in logical pixels.
    pub card_pad: i32,
    /// Names and other text of any length, which may end in an ellipsis.
    pub may_cut: &'a [&'a str],
}

fn overlap(a0: i32, a1: i32, b0: i32, b1: i32) -> i32 {
    a1.min(b1) - a0.max(b0)
}

fn within(inner: Rect, outer: Rect) -> bool {
    inner.x0 >= outer.x0 && inner.y0 >= outer.y0 && inner.x1 <= outer.x1 && inner.y1 <= outer.y1
}

fn area(rc: Rect) -> i64 {
    rc.w() as i64 * rc.h() as i64
}

impl Item {
    fn name(&self) -> String {
        let Rect { x0, y0, x1, y1 } = self.ink;
        match &self.kind {
            Kind::Text { text, .. } => format!("\"{text}\" ({x0},{y0} {x1},{y1})"),
            Kind::Icon => format!("icon ({x0},{y0} {x1},{y1})"),
            Kind::Shape { .. } => format!("shape ({x0},{y0} {x1},{y1})"),
        }
    }

    fn is_shape(&self) -> bool {
        matches!(self.kind, Kind::Shape { .. })
    }

    /// Edges that a reader sees as a column, in the order left, right, center of an icon.
    fn columns(&self) -> [Option<i32>; 3] {
        let Rect { x0, x1, .. } = self.ink;
        match self.kind {
            Kind::Shape { .. } => [Some(x0), Some(x1), None],
            Kind::Icon => [None, None, Some((x0 + x1) / 2)],
            Kind::Text { align: Align::Left, .. } => [Some(x0), None, None],
            Kind::Text { align: Align::Right, .. } => [None, Some(x1), None],
            Kind::Text { .. } => [None, None, None],
        }
    }
}

impl Recording {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The smallest shape below item `i` that its center lies in.
    fn parent(&self, i: usize) -> Option<usize> {
        let it = &self.items[i];
        let (cx, cy) = ((it.ink.x0 + it.ink.x1) / 2, (it.ink.y0 + it.ink.y1) / 2);
        let below = self.items[..i].iter().enumerate();
        below
            .filter(|(_, s)| s.is_shape() && s.layer == it.layer && s.ink.contains(cx, cy) && area(s.ink) > area(it.ink))
            .min_by_key(|(_, s)| area(s.ink))
            .map(|(j, _)| j)
    }

    /// Describes every mistake on the screen.
    pub fn problems(&self, rules: &Rules) -> Vec<String> {
        let px = |v: f32| v * rules.unit;
        let mut out = Vec::new();
        let parents: Vec<_> = (0..self.items.len()).map(|i| self.parent(i)).collect();
        let has_role = |i: usize, role| self.items[i].kind == (Kind::Shape { role });
        let is_card = |i: usize| has_role(i, Role::Card);

        for (i, it) in self.items.iter().enumerate() {
            if let Kind::Text { text, missing, .. } = &it.kind {
                if *missing > 0 && !rules.may_cut.iter().any(|t| text.contains(t)) {
                    out.push(format!("cut off by {missing} px: {}", it.name()));
                }
            }
            let Some(p) = parents[i] else {
                if !within(it.ink, rules.window) {
                    out.push(format!("outside the window: {}", it.name()));
                }
                continue;
            };
            let outer = self.items[p].ink;
            let (pad_x, pad_y) = match () {
                _ if is_card(p) => (rules.card_pad as f32, CARD_EDGE),
                _ if it.is_shape() => (0.0, 0.0),
                _ => (MIN_GAP, 0.0),
            };
            let (pad_x, pad_y) = (px(pad_x) as i32 - 1, px(pad_y) as i32 - 1);
            let room = Rect::new(outer.x0 + pad_x, outer.y0 + pad_y, outer.x1 - pad_x, outer.y1 - pad_y);
            if !within(it.ink, room) {
                out.push(format!("too close to the edge of {}: {}", self.items[p].name(), it.name()));
            }
        }

        for (i, a) in self.items.iter().enumerate() {
            for (j, b) in self.items.iter().enumerate().skip(i + 1) {
                if a.layer != b.layer {
                    continue;
                }
                let (w, h) = (overlap(a.ink.x0, a.ink.x1, b.ink.x0, b.ink.x1), overlap(a.ink.y0, a.ink.y1, b.ink.y0, b.ink.y1));
                if w > 0 && h > 0 && !within(b.ink, a.ink) {
                    out.push(format!("overlap: {} and {}", a.name(), b.name()));
                }
                if parents[i] != parents[j] || w > 0 && h > 0 {
                    continue;
                }
                // Neighbors in a row or column need air between them.
                let low = a.ink.h().min(b.ink.h());
                let side_by_side = h * 3 > low;
                let stacked = w > 0 && a.is_shape() && b.is_shape();
                let gap = if side_by_side { -w } else { -h };
                if (side_by_side || stacked) && (gap as f32) < px(MIN_GAP) - 1.0 {
                    out.push(format!("only {:.1} px between {} and {}", gap as f32 / rules.unit, a.name(), b.name()));
                }
                let near = |a: i32, b: i32| (a - b).abs() > 1 && ((a - b).abs() as f32) < px(NEAR);
                for (edge, (ea, eb)) in ["left edges", "right edges", "centers"].iter().zip(a.columns().into_iter().zip(b.columns())) {
                    if let (Some(ea), Some(eb)) = (ea, eb) {
                        if near(ea, eb) {
                            out.push(format!("{edge} are {} px apart: {} and {}", (ea - eb).abs(), a.name(), b.name()));
                        }
                    }
                }
                let (ya, yb) = (a.ink.y0 + a.ink.y1, b.ink.y0 + b.ink.y1);
                if side_by_side && (ya - yb).abs() > 3 && ((ya - yb).abs() as f32) < 2.0 * px(NEAR) {
                    out.push(format!("not on one line: {} and {}", a.name(), b.name()));
                }
            }
        }

        // The same button has the same size wherever it appears.
        let mut buttons: Vec<(&str, Rect)> = Vec::new();
        for (i, it) in self.items.iter().enumerate() {
            let (Kind::Text { text, .. }, Some(p)) = (&it.kind, parents[i]) else { continue };
            if has_role(p, Role::Button) {
                let rc = self.items[p].ink;
                match buttons.iter().find(|(t, _)| t == text) {
                    Some((_, first)) if (first.w() - rc.w()).abs() > 1 || (first.h() - rc.h()).abs() > 1 => {
                        out.push(format!("\"{text}\" is {}x{} in one place and {}x{} in another", first.w(), first.h(), rc.w(), rc.h()));
                    }
                    Some(_) => {}
                    None => buttons.push((text, rc)),
                }
            }
        }

        // Cards stand in columns of the same width.
        let cards: Vec<Rect> = (0..self.items.len()).filter(|&i| is_card(i) && self.items[i].layer == 0).map(|i| self.items[i].ink).collect();
        let mut columns: Vec<i32> = cards.iter().map(|c| c.x0).collect();
        columns.sort_unstable();
        columns.dedup();
        let in_column = |x: &i32| cards.iter().filter(|c| c.x0 == *x).collect::<Vec<_>>();
        let gaps: Vec<i32> = columns.iter().flat_map(|x| in_column(x).windows(2).map(|c| c[1].y0 - c[0].y1).collect::<Vec<_>>()).collect();
        if gaps.iter().any(|g| (g - gaps[0]).abs() > 1) {
            out.push(format!("uneven distances between cards: {gaps:?}"));
        }
        if cards.iter().any(|c| (c.w() - cards[0].w()).abs() > 1) || columns.windows(2).any(|x| x[1] - x[0] < cards[0].w()) {
            out.push(format!("cards of different width: {cards:?}"));
        }
        out
    }
}

/// Writes `px` (blue, green, red, unused) as a BMP file when `SOUNDLINK_SHOTS` names a folder.
pub fn save(name: &str, px: &[u32], w: i32, h: i32) {
    let Some(dir) = std::env::var_os("SOUNDLINK_SHOTS") else { return };
    let size = 54 + w as u32 * h as u32 * 4;
    let mut out = Vec::with_capacity(size as usize);
    out.extend(b"BM");
    for v in [size, 0, 54, 40, w as u32, h.wrapping_neg() as u32, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    out.extend(px[..(w * h) as usize].iter().flat_map(|p| p.to_le_bytes()));
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).and_then(|_| std::fs::write(dir.join(format!("{name}.bmp")), out)).expect("screenshot folder");
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Rect = Rect::new(0, 0, 400, 400);

    fn check(draw: impl FnOnce()) -> Vec<String> {
        record(draw).problems(&Rules { unit: 1.0, window: WINDOW, card_pad: 16, may_cut: &["name"] })
    }

    fn label(x: i32, y: i32, s: &str, width: i32) {
        text(Rect::new(x, y, x + 100, y + 20), s, width, 12, Align::Left);
    }

    #[test]
    fn a_tidy_card_passes() {
        let found = check(|| {
            for rc in [Rect::new(10, 10, 390, 100), Rect::new(10, 112, 390, 200)] {
                shape(rc);
                card(rc);
            }
            label(26, 20, "Title", 40);
            label(26, 60, "Name", 60);
            shape(Rect::new(294, 54, 374, 86));
            text(Rect::new(294, 54, 374, 86), "Connect", 50, 12, Align::Center);
        });
        assert_eq!(found, Vec::<String>::new());
    }

    #[test]
    fn finds_each_kind_of_mistake() {
        let card_at = |y0, y1| {
            shape(Rect::new(10, y0, 390, y1));
            card(Rect::new(10, y0, 390, y1));
        };
        let button = |rc, s| {
            shape(rc);
            button(rc);
            text(rc, s, 30, 12, Align::Center);
        };
        let cases: [(&str, &dyn Fn()); 9] = [
            ("cut off by 1 px", &|| label(26, 20, "Too long", 101)),
            ("outside the window", &|| label(390, 20, "Edge", 40)),
            ("too close to the edge", &|| { card_at(10, 190); label(20, 60, "Near the border", 40) }),
            ("overlap", &|| { label(26, 20, "One", 60); label(80, 20, "Two", 60) }),
            ("only 2.0 px between", &|| { label(26, 20, "Title", 60); label(88, 20, "Time", 20) }),
            ("left edges are 2 px apart", &|| { label(26, 20, "One", 60); label(28, 60, "Two", 60) }),
            ("not on one line", &|| { label(26, 20, "One", 60); label(120, 22, "Two", 60) }),
            ("\"Go\" is 80x32", &|| { button(Rect::new(26, 20, 106, 52), "Go"); button(Rect::new(200, 80, 288, 112), "Go") }),
            ("uneven distances", &|| for (y0, y1) in [(0, 50), (62, 100), (110, 150)] { card_at(y0, y1) }),
        ];
        for (want, draw) in cases {
            let found = check(draw);
            assert!(found.len() == 1 && found[0].starts_with(want), "{want}: {found:?}");
        }
    }

    #[test]
    fn long_names_and_covered_items_are_fine() {
        let found = check(|| {
            label(26, 20, "A long name of a device", 400);
            layer();
            shape(Rect::new(20, 14, 380, 44));
        });
        assert_eq!(found, Vec::<String>::new());
    }
}
