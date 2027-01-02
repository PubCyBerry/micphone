//! Layout and drawing of every screen.
//!
//! Sizes are logical pixels (dp). `Screen` decides from the window where the tabs and columns go. The painter only
//! knows the width of the column it draws in, so the same cards fit a phone, a tablet and half of either.

use super::*;

/// What Android says about the window besides its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Display {
    /// Device pixels per dp.
    pub density: f32,
    /// Text size that the user has chosen, 1 by default.
    pub font_scale: f32,
    /// Device pixels at the edges that system bars and cutouts cover.
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Display {
    pub const UNKNOWN: Self = Self { density: 3.0, font_scale: 1.0, left: 0, top: 0, right: 0, bottom: 0 };
}

/// Narrower windows show everything smaller instead.
const MIN_W: i32 = 320;
/// Lower windows do not follow a text size above the normal one, because the tabs would not fit.
const MIN_H: i32 = 240;
/// Windows whose shorter side is longer show everything larger, because big tablets are further from the eyes.
const LARGE: f32 = 720.0;
const MAX_ZOOM: f32 = 1.15;
/// Wider windows have the tabs at the left edge.
const RAIL_FROM: i32 = 600;
/// Lower windows scroll the header away, and have the tabs at the left edge as soon as there is room.
const SHORT: i32 = 480;
const RAIL_W: i32 = 80;
const NAV_H: i32 = 64;
/// Edge of a phone to its cards and to the pill of the first and the last tab.
const EDGE: i32 = 16;
const MIN_COLUMN: i32 = 304;
/// Widest column next to another one, and alone.
const MAX_COLUMN: [i32; 2] = [520, 600];
/// From this height on, a window holds a whole page in one column. Two would leave its lower half empty.
const TALL: i32 = 900;

/// Where everything goes in a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Screen {
    /// Device pixels per logical pixel.
    pub unit: f32,
    /// Window without system bars and cutouts, in device pixels.
    safe: UiRect,
    rail: bool,
    short: bool,
    columns: i32,
    /// Width of a column in logical pixels, and the left edge of the first one in device pixels.
    column: i32,
    x: i32,
    gap: i32,
}

impl Screen {
    pub fn new(w: i32, h: i32, display: Display) -> Self {
        let safe = UiRect::new(display.left, display.top, w - display.right, h - display.bottom);
        let room = (safe.w() as f32 / MIN_W as f32).min((safe.h() as f32 / MIN_H as f32).max(display.density));
        let zoom = (w.min(h) as f32 / display.density / LARGE).clamp(1.0, MAX_ZOOM);
        let unit = (display.density * display.font_scale * zoom).min(room).max(0.5);
        let dp = |px: i32| (px as f32 / unit) as i32;
        let short = dp(safe.h()) < SHORT;
        let rail = dp(safe.w()) >= RAIL_FROM || short && dp(safe.w()) >= SHORT;
        let page = dp(safe.w()) - if rail { RAIL_W } else { 0 };
        let (margin, gap) = if page >= 720 { (24, 16) } else { (EDGE, space::CARD_GAP) };
        let room = page - 2 * margin;
        let tall = dp(safe.h()) >= TALL && room < MAX_COLUMN[0] + gap + MAX_COLUMN[0];
        let columns = if room >= 2 * MIN_COLUMN + gap && !tall { 2 } else { 1 };
        let column = ((room - (columns - 1) * gap) / columns).min(MAX_COLUMN[(columns == 1) as usize]);
        let mut screen = Self { unit, safe, rail, short, columns, column, x: 0, gap };
        let page_x0 = screen.page_x0();
        screen.x = page_x0 + (safe.x1 - page_x0 - screen.px(columns * column + (columns - 1) * gap)) / 2;
        screen
    }

    pub fn px(&self, v: i32) -> i32 {
        (v as f32 * self.unit).round() as i32
    }

    /// Left edge of the area next to the tabs.
    fn page_x0(&self) -> i32 {
        self.safe.x0 + if self.rail { self.px(RAIL_W) } else { 0 }
    }

    /// Logical width of all columns together.
    fn content_w(&self) -> i32 {
        self.columns * self.column + (self.columns - 1) * self.gap
    }
}

const PAD: i32 = space::CARD_PAD;
/// Second column of a card: labels next to a row icon.
const COL_2: i32 = PAD + 32;
/// Band with the title of a card.
const TITLE_H: i32 = 48;
const ROW_H: i32 = 52;
const SLIDER_H: i32 = 84;
/// Row whose control does not fit next to its label.
const STACKED_H: i32 = 96;
const CONTROL_H: i32 = 36;
const SWITCH_W: i32 = 48;
/// Choices and fields in a wide card.
const WIDE_W: i32 = 240;
/// A single button in a row: as wide as one of two buttons in a wide card.
const BUTTON_W: i32 = (WIDE_W - space::CONTROL_GAP) / 2;
const SLIDER_KNOB_R: i32 = 10;
/// How much a distance in device pixels can differ from the one between its rounded ends.
const ROUNDING: i32 = 2;
/// Line height of the descriptions below the rows.
const HELP_LINE: i32 = 18;
/// Rows of the computer list.
const PC_H: i32 = 60;
const PC_PITCH: i32 = PC_H + space::CONTROL_GAP;
/// Left edge of the texts in such a row.
const PC_TEXT_X: i32 = PAD + 46;
const FIELD_H: i32 = 52;
pub(super) const MAX_PC_ROWS: usize = 6;

const FS_PAGE: i32 = 24;
const FS_TITLE: i32 = 20;
const FS_H2: i32 = 17;
const FS_BODY: i32 = 15;
const FS_SUB: i32 = 13;
const FS_TAB: i32 = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

/// What a row of a card lets the user see or change.
enum Control {
    Switch(f32, TouchAction),
    /// Exclusive choice with the position of its pill.
    Choice(f32, [(&'static str, TouchAction); 3]),
    /// Text field with its value and its placeholder.
    Input(Field, String, String),
    /// `on` fades the label while the button has nothing to do.
    Button { label: String, act: TouchAction, on: f32 },
    Buttons([(&'static str, TouchAction); 2]),
    /// Full-width slider below the label and the value.
    Slider { value: String, frac: f32, which: DragSlider },
    /// Installed version with the button that looks for newer ones.
    Update,
    Value(String),
}

struct Row {
    topic: Topic,
    control: Control,
}

const fn row(icon: Icon, label: &'static str, about: &'static str, control: Control) -> Row {
    Row { topic: Topic { icon, label, about }, control }
}

struct Painter<'a, 'b> {
    cv: &'a mut FrameCanvas<'b>,
    ui: &'a mut AppUiModel,
    tr: &'static Strings,
    th: ThemeColors,
    screen: Screen,
    /// Logical width of the column being drawn.
    w: i32,
    /// Device pixel position of the logical origin: the left edge of the column and the top of the next item.
    ox: i32,
    oy: i32,
}

impl AppUiModel {
    pub(super) fn draw(&mut self, cv: &mut FrameCanvas<'_>) {
        let (th, tr) = (self.active_colors(), self.tr());
        let screen = Screen::new(cv.width, cv.height, self.display);
        self.unit = screen.unit;
        cv.stroke = (screen.unit * 0.8).max(1.0);
        cv.clear(th.canvas);
        self.zones.clear();
        Painter { cv, ui: self, tr, th, screen, w: screen.column, ox: 0, oy: 0 }.frame();
    }
}

// Parts that every card uses.
impl Painter<'_, '_> {
    fn dp(&self, v: i32) -> i32 {
        self.screen.px(v)
    }

    fn rc(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> UiRect {
        UiRect::new(self.dp(x0), self.dp(y0), self.dp(x1), self.dp(y1)).offset(self.ox, self.oy)
    }

    /// Right edge of the content of a card.
    fn right(&self) -> i32 {
        self.w - PAD
    }

    fn zone(&mut self, rc: UiRect, act: TouchAction) {
        let rc = UiRect::new(rc.x0, rc.y0.max(self.cv.clip_y0), rc.x1, rc.y1.min(self.cv.clip_y1));
        if rc.y1 > rc.y0 {
            self.ui.zones.push((rc, act));
        }
    }

    /// Zone around `rc`, which is smaller than a finger.
    fn zone_around(&mut self, rc: UiRect, act: TouchAction) {
        let grow = |size: i32| ((self.dp(48) - size) / 2).max(0);
        let (x, y) = (grow(rc.w()), grow(rc.h()));
        self.zone(UiRect::new(rc.x0 - x, rc.y0 - y, rc.x1 + x, rc.y1 + y), act);
    }

    /// Draws only between `y0` and `y1`.
    fn clipped(&mut self, y0: i32, y1: i32, draw: impl FnOnce(&mut Self)) {
        let clip = (self.cv.clip_y0, self.cv.clip_y1);
        self.cv.set_clip_y(y0.clamp(clip.0, clip.1), y1.clamp(clip.0, clip.1));
        draw(self);
        self.cv.set_clip_y(clip.0, clip.1);
    }

    /// Draws one group and fades it as a whole into the flat `backdrop` behind it.
    fn group(&mut self, rc: UiRect, backdrop: Rgb, opacity: f32, draw: impl FnOnce(&mut Self)) {
        if opacity > 0.01 {
            draw(self);
            components::veil(self.cv, rc, backdrop, opacity);
        }
    }

    fn fill(&mut self, rc: UiRect, fill: Rgb, border: Rgb, rad: i32) {
        #[cfg(test)]
        seen::shape(rc);
        let rad = self.dp(rad) as f32;
        self.cv.fill_round_card_alpha(rc, fill, border, rad, 1.0);
    }

    fn icon(&mut self, rc: UiRect, size: i32, icon: Icon, color: Rgb) {
        let size = self.dp(size);
        #[cfg(test)]
        seen::icon(rc, size);
        let (x, y) = ((rc.x0 + rc.x1 - size) / 2, (rc.y0 + rc.y1 - size) / 2);
        let half = size as f32 * 0.5;
        self.cv.draw_icon(&mut self.ui.sprites, x as f32 + half, y as f32 + half, size as f32, icon, color);
    }

    fn text_width(&mut self, text: &str, size: i32, bold: bool) -> i32 {
        let px = self.dp(size) as u16;
        self.ui.font.as_mut().map_or(0, |f| f.measure_width(text, px, bold))
    }

    /// Single line, vertically centered in `rc`, shortened with an ellipsis when it does not fit.
    fn text(&mut self, rc: UiRect, text: &str, size: i32, bold: bool, color: Rgb, align: Align) {
        let mut width = self.text_width(text, size, bold);
        #[cfg(test)]
        seen::text(rc, text, width, self.dp(size), match align {
            Align::Left => seen::Align::Left,
            Align::Center => seen::Align::Center,
            Align::Right => seen::Align::Right,
        });
        let mut shown = text.to_string();
        if width > rc.w() {
            while width > rc.w() && shown.pop().is_some() {
                width = self.text_width(&format!("{}…", shown.trim_end()), size, bold);
            }
            shown = format!("{}…", shown.trim_end());
        }
        let x = match align {
            Align::Left => rc.x0,
            Align::Center => rc.x0 + (rc.w() - width) / 2,
            Align::Right => rc.x1 - width,
        };
        let px = self.dp(size) as u16;
        let rc = UiRect::new(x, rc.y0, self.cv.width, rc.y1);
        self.cv.draw_text_vcenter_left(&mut self.ui.font, rc, &shown, px, bold, color);
    }

    /// Lines of `text` that are at most `room` device pixels wide, broken between words.
    fn wrap(&mut self, text: &str, size: i32, bold: bool, room: i32) -> Vec<String> {
        let room = room - ROUNDING;
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in text.split(' ') {
            let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if !line.is_empty() && self.text_width(&longer, size, bold) > room {
                lines.push(core::mem::replace(&mut line, word.to_string()));
            } else {
                line = longer;
            }
        }
        lines.push(line);
        lines
    }

    fn hairline(&mut self, rc: UiRect, color: Rgb) {
        let thick = (self.screen.unit * 0.7).round().max(1.0) as i32;
        self.cv.fill_rect(UiRect { y1: rc.y0 + thick, ..rc }, color);
    }

    fn look(&self, tone: Tone, act: TouchAction) -> Look {
        tone.look(&self.th, 0.0, self.ui.anim.press.get(act))
    }

    /// Look of a button that changes its role as `t` runs from 0 to 1.
    fn mix(&self, from: Tone, to: Tone, t: f32, act: TouchAction) -> Look {
        self.look(from, act).lerp(self.look(to, act), t)
    }

    /// Button whose icon and label are centered together and fade together.
    fn button(&mut self, rc: UiRect, look: Look, opacity: f32, icon: impl Into<Option<Icon>>, label: &str, size: i32, act: TouchAction) {
        self.fill(rc, look.fill, look.border, radius::SM);
        #[cfg(test)]
        seen::button(rc);
        let (inner, icon) = (rc.inset(self.dp(3)), icon.into());
        self.group(inner, look.fill, opacity, |p| p.icon_label(rc, icon, label, size, look.ink));
        self.zone_around(rc, act);
    }

    fn icon_label(&mut self, rc: UiRect, icon: Option<Icon>, label: &str, size: i32, color: Rgb) {
        let text_w = if label.is_empty() { 0 } else { self.text_width(label, size, true) };
        let icon_w = if icon.is_some() { self.dp(icon_size::BUTTON) } else { 0 };
        let gap = if icon.is_some() && text_w > 0 { self.dp(6) } else { 0 };
        let x = (rc.x0 + rc.x1 - icon_w - gap - text_w) / 2;
        if let Some(icon) = icon {
            self.icon(UiRect::new(x, rc.y0, x + icon_w, rc.y1), icon_size::BUTTON, icon, color);
        }
        if text_w > 0 {
            let x = x + icon_w + gap;
            self.text(UiRect::new(x, rc.y0, x + text_w, rc.y1), label, size, true, color, Align::Left);
        }
    }

    /// Background of a card of `height` device pixels, with its title.
    fn card(&mut self, height: i32, title: &str) {
        let mut rc = self.rc(0, 0, self.w, 0);
        rc.y1 += height;
        self.fill(rc, self.th.surface, self.th.surface, radius::LG);
        #[cfg(test)]
        seen::card(rc);
        if !title.is_empty() {
            let rc = self.rc(PAD, 8, self.right(), TITLE_H - 4);
            self.text(rc, title, FS_H2, true, self.th.text_primary, Align::Left);
        }
    }

    /// Goes on below a card of `height` device pixels.
    fn next_card(&mut self, height: i32) {
        self.oy += height + self.dp(self.screen.gap);
    }

    /// Text field that opens the system keyboard, with its text in `inner`. Long text moves left so that
    /// the caret stays visible.
    fn field(&mut self, rc: UiRect, inner: UiRect, field: Field, value: &str, placeholder: &str, size: i32) {
        let th = self.th;
        let focus = self.ui.anim.focus.get(field);
        self.fill(rc, th.well.lerp(th.surface, focus), th.border.lerp(th.accent, focus), radius::SM);
        let edit = self.ui.edit.as_ref().filter(|e| e.field == field).cloned();
        let mut shown = value.to_string();
        if let Some(edit) = edit {
            self.ui.edit_bottom = rc.y1;
            let caret_w = self.dp(1).max(2);
            let (before, after) = edit.split_at_caret();
            let mut before = before.to_string();
            let mut x = self.text_width(&before, size, false);
            while x > inner.w() - caret_w {
                before.remove(0);
                x = self.text_width(&before, size, false);
            }
            shown = before + after;
            while self.text_width(&shown, size, false) > inner.w() {
                shown.pop();
            }
            if edit.caret_visible() {
                let (mid, half) = ((rc.y0 + rc.y1) / 2, self.dp(9));
                let x = inner.x0 + x;
                self.cv.fill_rect(UiRect::new(x, mid - half, x + caret_w, mid + half), th.accent);
            }
        }
        if shown.is_empty() {
            self.text(inner, placeholder, size, false, th.text_tertiary, Align::Left);
        } else {
            self.text(inner, &shown, size, false, th.text_primary, Align::Left);
        }
        self.zone_around(rc, TouchAction::BeginEdit(field));
    }
}

// Cards made of rows.
impl Painter<'_, '_> {
    /// Width of the controls that share a column, such as choices and fields.
    fn wide_control(&self) -> i32 {
        match self.w - 156 {
            room if room >= WIDE_W => WIDE_W,
            // Clearly narrower, so that a half of it does not look like a misaligned `BUTTON_W`.
            room => room.clamp(172, 200),
        }
    }

    fn control_width(&self, control: &Control) -> i32 {
        match control {
            Control::Switch(..) => SWITCH_W,
            Control::Choice(..) | Control::Input(..) | Control::Buttons(_) => self.wide_control(),
            Control::Button { .. } | Control::Update => BUTTON_W,
            Control::Slider { .. } => 56,
            Control::Value(_) => self.w - COL_2 - PAD - 72,
        }
    }

    /// Whether the label and the control of `row` need a line each.
    fn is_tight(&mut self, row: &Row) -> bool {
        let label = match row.control {
            Control::Update => self.update_width(),
            _ => self.text_width(row.topic.label, FS_BODY, false),
        };
        label > self.dp(self.w - PAD - COL_2 - 8 - self.control_width(&row.control)) - ROUNDING
    }

    /// The widest text that `update_labels` shows at any time.
    fn update_width(&mut self) -> i32 {
        let tr = self.tr;
        let fixed = [tr.update_unchecked, tr.update_looking, tr.update_latest, tr.update_no_answer, tr.update_not_installed];
        let named = [tr.update_ready, tr.update_getting, tr.update_replacing].map(|s| s.replace("{}", "10.20.30"));
        fixed.into_iter().chain(named.iter().map(String::as_str)).map(|s| self.text_width(s, FS_SUB, false)).max().unwrap_or(0)
    }

    /// Lines of a description. Each sentence has its own, and only a narrow column breaks one.
    fn about_lines(&mut self, about: &str) -> Vec<String> {
        let room = self.dp(self.right() - PAD);
        about.lines().flat_map(|sentence| self.wrap(sentence, FS_SUB, false, room)).collect()
    }

    /// Card with a title and rows. The button after the title unfolds a description below every row.
    fn rows_card(&mut self, title: &str, help: Option<HelpCard>, rows: &[Row]) {
        let t = help.map_or(0.0, |card| self.ui.anim.help[card as usize].value.clamp(0.0, 1.0));
        let abouts: Vec<Vec<String>> = rows.iter().map(|r| if t > 0.0 { self.about_lines(r.topic.about) } else { Vec::new() }).collect();
        let about_h = |lines: &[String]| match lines.len() as i32 {
            0 => 0,
            n => (self.dp(n * HELP_LINE + 10) as f32 * t).round() as i32,
        };
        let unfolded: Vec<i32> = abouts.iter().map(|lines| about_h(lines)).collect();
        // Controls of the same kind stay in the same place.
        let stacked = rows.iter().any(|r| self.is_tight(r));
        let heights: Vec<i32> = rows
            .iter()
            .map(|r| match r.control {
                Control::Slider { .. } => SLIDER_H,
                Control::Switch(..) | Control::Value(_) => ROW_H,
                _ if stacked => STACKED_H,
                _ => ROW_H,
            })
            .collect();
        let total = self.dp(TITLE_H) + heights.iter().map(|h| self.dp(*h)).sum::<i32>() + unfolded.iter().sum::<i32>() + self.dp(8);
        self.card(total, title);

        if let Some(card) = help {
            let act = TouchAction::ToggleHelp(card);
            let x = self.text_width(title, FS_H2, true) + self.dp(4);
            let rc = self.rc(PAD, 12, PAD + 28, TITLE_H - 8).offset(x, 0);
            let color = self.th.text_tertiary.lerp(self.th.text_primary, self.ui.anim.press.get(act)).lerp(self.th.accent, t);
            self.icon(rc, icon_size::ROW, Icon::Help, color);
            self.zone_around(rc, act);
        }

        let top = self.oy;
        self.oy += self.dp(TITLE_H);
        for (i, row) in rows.iter().enumerate() {
            self.row(row, heights[i], i == 0);
            self.oy += self.dp(heights[i]);
            self.about(&abouts[i], unfolded[i], t);
        }
        self.oy = top;
        self.next_card(total);
    }

    /// Description of the row above, as far as it is unfolded.
    fn about(&mut self, lines: &[String], height: i32, t: f32) {
        if height == 0 {
            return;
        }
        let lift = self.dp(4);
        let mut rc = self.rc(PAD, 0, self.right(), 0).offset(0, -lift);
        rc.y1 = rc.y0 + lift + height;
        self.clipped(rc.y0, rc.y1, |p| {
            p.group(rc, p.th.surface, t, |p| {
                for (i, line) in lines.iter().enumerate() {
                    let y = rc.y0 + p.dp(i as i32 * HELP_LINE);
                    let rc = UiRect::new(rc.x0, y, rc.x1, y + p.dp(HELP_LINE));
                    p.text(rc, line, FS_SUB, false, p.th.text_secondary, Align::Left);
                }
            });
        });
        self.oy += height;
    }

    /// Divider, icon, label and control. A row with a switch or a field is one touch target.
    fn row(&mut self, row: &Row, h: i32, first: bool) {
        let (th, right) = (self.th, self.right());
        let act = match row.control {
            Control::Switch(_, act) => Some(act),
            Control::Input(field, ..) => Some(TouchAction::BeginEdit(field)),
            _ => None,
        };
        if let Some(act) = act {
            let press = self.ui.anim.press.get(act);
            if press > 0.01 {
                let rc = self.rc(6, 3, self.w - 6, h - 3);
                let color = th.surface.lerp(th.subtle, press);
                self.fill(rc, color, color, radius::SM);
            }
            let rc = self.rc(0, 0, self.w, h);
            self.zone(rc, act);
        }
        if !first {
            let line = self.rc(COL_2, 0, right, 0);
            self.hairline(line, th.divider);
        }
        let stacked = h == STACKED_H;
        let line_h = if stacked { ROW_H - 4 } else { ROW_H };
        let rc = self.rc(PAD, 0, PAD + icon_size::ROW, line_h);
        self.icon(rc, icon_size::ROW, row.topic.icon, th.text_secondary);

        let control_w = self.control_width(&row.control);
        let label_x1 = if stacked { right } else { right - control_w - 8 };
        let control = if stacked {
            self.rc(COL_2, line_h, right, line_h + CONTROL_H)
        } else {
            self.rc(right - control_w, (ROW_H - CONTROL_H) / 2, right, (ROW_H + CONTROL_H) / 2)
        };
        if let Control::Update = row.control {
            self.update_labels(label_x1, line_h);
            return self.update_button(control);
        }
        let rc = self.rc(COL_2, 0, label_x1, line_h);
        self.text(rc, row.topic.label, FS_BODY, false, th.text_primary, Align::Left);
        match &row.control {
            Control::Switch(pos, _) => {
                let rc = self.rc(right - SWITCH_W, 12, right, ROW_H - 12);
                #[cfg(test)]
                seen::shape(rc);
                components::toggle(self.cv, rc, *pos, 0.0, &th);
            }
            Control::Choice(pill, items) => self.segmented(control, *pill, items),
            Control::Input(field, value, placeholder) => {
                let inner = UiRect::new(control.x0 + self.dp(12), control.y0, control.x1 - self.dp(10), control.y1);
                self.field(control, inner, *field, value, placeholder, FS_SUB);
            }
            Control::Button { label, act, on } => {
                self.button(control, self.look(Tone::Neutral, *act), 0.4 + 0.6 * on, None, label, FS_SUB, *act);
            }
            Control::Buttons(buttons) => {
                let w = (control.w() - self.dp(space::CONTROL_GAP)) / 2;
                let halves = [UiRect { x1: control.x0 + w, ..control }, UiRect { x0: control.x1 - w, ..control }];
                for (rc, (label, act)) in halves.into_iter().zip(*buttons) {
                    self.button(rc, self.look(Tone::Neutral, act), 1.0, None, label, FS_SUB, act);
                }
            }
            Control::Slider { value, frac, which } => self.slider(value, *frac, *which),
            Control::Value(value) => self.text(control, value, FS_BODY, true, th.text_primary, Align::Right),
            Control::Update => {}
        }
    }

    fn segmented(&mut self, rc: UiRect, pill: f32, items: &[(&'static str, TouchAction); 3]) {
        let th = self.th;
        self.fill(rc, th.subtle, th.subtle, radius::SM);
        let pad = self.dp(3);
        let item_w = (rc.w() - pad * 2) / 3;
        let item = |x: i32| UiRect::new(rc.x0 + pad + x, rc.y0 + pad, rc.x0 + pad + x + item_w, rc.y1 - pad);
        let glide = (pill.clamp(0.0, 2.0) * item_w as f32).round() as i32;
        self.fill(item(glide), th.raised, th.raised, radius::XS);
        for (i, &(label, act)) in items.iter().enumerate() {
            let rc = item(i as i32 * item_w);
            let chosen = selection(pill, i);
            let idle = th.text_secondary.lerp(th.text_primary, self.ui.anim.press.get(act));
            self.text(rc, label, FS_SUB, chosen > 0.5, idle.lerp(th.accent_text, chosen), Align::Center);
            let reach = self.dp((ROW_H - CONTROL_H) / 2) + pad;
            self.zone(UiRect::new(rc.x0, rc.y0 - reach, rc.x1, rc.y1 + reach), act);
        }
    }

    fn slider(&mut self, value: &str, frac: f32, which: DragSlider) {
        let (th, right) = (self.th, self.right());
        let rc = self.rc(right - 56, 0, right, ROW_H);
        let ink = if frac > 0.0 { th.accent_text } else { th.text_tertiary };
        self.text(rc, value, FS_BODY, true, ink, Align::Right);
        let travel = self.rc(PAD + SLIDER_KNOB_R, 42, right - SLIDER_KNOB_R, 78);
        let knob_r = self.dp(SLIDER_KNOB_R) as f32;
        #[cfg(test)]
        {
            let (mid, r) = ((travel.y0 + travel.y1) / 2, knob_r as i32);
            seen::shape(UiRect::new(travel.x0 - r, mid - r, travel.x1 + r, mid + r));
        }
        components::slider(self.cv, travel, frac, knob_r, self.ui.anim.grip.get(which), &th);
        let rc = self.rc(PAD, 36, right, SLIDER_H);
        self.zone(rc, TouchAction::Drag(which));
        match which {
            DragSlider::Volume => self.ui.vol_rect = travel,
            _ => self.ui.gate_rect = travel,
        }
    }

    /// Installed version and what is known about newer ones.
    fn update_labels(&mut self, x1: i32, line_h: i32) {
        let (tr, th, stage) = (self.tr, self.th, self.ui.anim.update);
        let mid = line_h / 2;
        let rc = self.rc(COL_2, mid - 20, x1, mid + 1);
        self.text(rc, &Named(tr.version, Version::current()).to_string(), FS_BODY, false, th.text_primary, Align::Left);
        let (shown, opacity) = stage.content(|s| s);
        let rc = self.rc(COL_2, mid + 1, x1, mid + 20);
        self.group(rc, th.surface, opacity, |p| {
            p.text(rc, &shown.line(tr).to_string(), FS_SUB, false, shown.color(&th), Align::Left);
        });
    }

    /// Button that also shows its progress. A download fills it from the left.
    fn update_button(&mut self, rc: UiRect) {
        let (th, act, stage) = (self.th, TouchAction::Update, self.ui.anim.update);
        let (from, to, t) = stage.parts();
        let look = self.mix(from.tone(), to.tone(), t, act);
        self.fill(rc, look.fill, look.border, radius::SM);
        #[cfg(test)]
        seen::button(rc);
        let inner = rc.inset(self.dp(3));
        let filling = stage.amount(Status::is_filling);
        let mut backdrop = look.fill;
        if filling > 0.0 {
            let fill = self.ui.anim.update_fill.value.clamp(0.0, 1.0);
            let w = (inner.w() as f32 * fill).round().max(self.dp(8) as f32) as i32;
            let color = look.fill.lerp(th.accent_soft.lerp(th.accent_border, 0.5), filling);
            // Not recorded for the layout tests, because it passes below the label as it grows.
            let rad = self.dp(radius::XS) as f32;
            self.cv.fill_round_card_alpha(UiRect { x1: inner.x0 + w, ..inner }, color, color, rad, 1.0);
            if fill > 0.5 {
                backdrop = color;
            }
        }
        let (phase, opacity) = stage.content(|s| s);
        let shown = if phase == self.ui.update.phase() { self.ui.update } else { phase };
        self.group(inner.inset(self.dp(1)), backdrop, opacity, |p| {
            p.icon_label(rc, Some(shown.icon()), &shown.label(p.tr).to_string(), FS_SUB, look.ink);
        });
        self.zone_around(rc, act);
    }
}

// The window: header, tabs, columns and the toast.
impl Painter<'_, '_> {
    fn frame(&mut self) {
        const HEADER_H: i32 = 60;
        let (screen, w, h) = (self.screen, self.cv.width, self.cv.height);
        let safe = screen.safe;
        let header_h = self.dp(HEADER_H);
        let bar_y0 = if screen.rail { h } else { safe.y1 - self.dp(NAV_H) };
        let view_y0 = safe.y0 + if screen.short { 0 } else { header_h };
        let view_y1 = bar_y0.min(h - self.ui.anim.keyboard.value.round() as i32).max(view_y0);
        self.ui.view = UiRect::new(screen.page_x0(), view_y0, w, bar_y0);

        if self.ui.edit.is_some() && self.ui.anim.keyboard.is_moving() {
            // The rising keyboard pushes the edited field up with it.
            let hidden = self.ui.edit_bottom + self.dp(PAD) - view_y1;
            self.ui.scroll.y += hidden.max(0) as f32;
        }
        let page = self.ui.anim.page;
        let shift = (page.shift() * screen.unit).round() as i32;
        let scroll = self.ui.scroll.y.round() as i32;
        let top = view_y0 + if screen.short { header_h } else { self.dp(4) } - scroll;
        let mut end = top;
        self.clipped(view_y0, bar_y0, |p| {
            if screen.short {
                p.oy = view_y0 - scroll;
                p.header(HEADER_H);
            }
            let rc = UiRect::new(screen.page_x0(), top.max(view_y0), w, bar_y0);
            p.group(rc, p.th.canvas, page.opacity(), |p| {
                p.oy = top;
                for part in 0..2 {
                    if screen.columns == 2 {
                        p.oy = top;
                    }
                    p.ox = screen.x + shift + part % screen.columns * p.dp(screen.column + screen.gap);
                    match (p.ui.tab, part) {
                        (MobileTab::Connect, 0) => {
                            p.pairing_card();
                            p.microphone_card();
                            if screen.columns == 2 {
                                p.addresses_card();
                            }
                        }
                        (MobileTab::Connect, _) => {
                            p.computers_card();
                            if screen.columns == 1 {
                                p.addresses_card();
                            }
                        }
                        (MobileTab::Audio, 0) => p.sound_cards(),
                        (MobileTab::Audio, _) => p.processing_card(),
                        (MobileTab::Settings, 0) => p.general_card(),
                        (MobileTab::Settings, _) => p.system_cards(),
                    }
                    end = end.max(p.oy - p.dp(screen.gap));
                }
            });
        });
        let below = self.dp(EDGE) + if screen.rail { h - safe.y1 } else { 0 };
        self.ui.scroll.max = (end + scroll + below - view_y1).max(0) as f32;

        // Everything below covers the cards that scroll under it.
        #[cfg(test)]
        seen::layer();
        if !screen.short {
            self.oy = safe.y0;
            let rc = UiRect::new(0, 0, w, view_y0);
            self.cv.fill_rect(rc, self.th.canvas);
            let lifted = (self.ui.scroll.y / (12.0 * screen.unit)).clamp(0.0, 1.0);
            self.hairline(UiRect { y0: view_y0 - 1, ..rc }, self.th.canvas.lerp(self.th.border, lifted));
            self.header(HEADER_H);
        }
        #[cfg(test)]
        seen::layer();
        self.toast(view_y1.min(safe.y1));
        #[cfg(test)]
        seen::layer();
        if screen.rail {
            self.rail();
        } else {
            self.bottom_bar(bar_y0);
        }
    }

    /// Name of the app, or of the page next to the rail, and the state of the microphone.
    fn header(&mut self, h: i32) {
        let (screen, th, tr) = (self.screen, self.th, self.tr);
        self.ox = screen.x;
        let w = screen.content_w();
        let mid = h / 2;
        let relabel = self.ui.anim.page.chrome_opacity();
        if screen.rail {
            let rc = self.rc(0, mid - 18, w - 120, mid + 18);
            let title = match self.ui.tab {
                MobileTab::Connect => tr.tab_connect,
                MobileTab::Audio => tr.tab_audio,
                MobileTab::Settings => tr.tab_settings,
            };
            let opacity = relabel.min(self.ui.anim.page.opacity());
            self.group(rc, th.canvas, opacity, |p| p.text(rc, title, FS_PAGE, true, th.text_primary, Align::Left));
        } else {
            let badge = self.rc(0, mid - 17, 34, mid + 17);
            #[cfg(test)]
            seen::shape(badge);
            self.cv.draw_brand_badge(&mut self.ui.sprites, badge);
            let rc = self.rc(44, mid - 17, w - 120, mid + 17);
            self.text(rc, "Soundlink", FS_TITLE, true, th.text_primary, Align::Left);
        }

        let chip = self.ui.anim.chip;
        let (from, to, t) = chip.parts();
        let look = from.chip(&th).lerp(to.chip(&th), t);
        let name = |s: LinkState| match s {
            LinkState::Idle => tr.mob_standby,
            LinkState::Connecting => tr.mob_connecting,
            LinkState::Live => tr.mob_live,
            LinkState::Quiet => tr.mob_quiet,
            LinkState::Muted => tr.mob_muted,
        };
        let (label, opacity) = chip.content(name);
        let target_w = self.text_width(name(to), FS_SUB, true) as f32;
        let chip_w = &mut self.ui.anim.chip_w;
        if chip_w.value == 0.0 {
            chip_w.snap(target_w);
        }
        chip_w.set_target(target_w);
        let (dot_w, gap, text_w) = (self.dp(8), self.dp(6), self.ui.anim.chip_w.value.round() as i32);
        let mut pill = self.rc(w, mid - 15, w, mid + 15);
        pill.x0 -= dot_w + gap + text_w + self.dp(24);
        self.fill(pill, look.fill, look.border, radius::FULL);
        let x = pill.x0 + self.dp(12);
        let r = dot_w as f32 * 0.5;
        #[cfg(test)]
        seen::icon(UiRect::new(x, pill.y0, x + dot_w, pill.y1), dot_w);
        self.cv.fill_circle_alpha(x as f32 + r, (pill.y0 + pill.y1) as f32 * 0.5, r, look.ink, 1.0);
        let rc = UiRect::new(x + dot_w + gap, pill.y0 + self.dp(4), pill.x1 - self.dp(10), pill.y1 - self.dp(4));
        self.group(rc, look.fill, opacity.min(relabel), |p| {
            // Cut at the edge of the pill while its width catches up.
            let px = p.dp(FS_SUB) as u16;
            p.cv.draw_text_vcenter_left(&mut p.ui.font, rc, label, px, true, th.text_primary);
        });
    }

    /// Slides out from behind `bottom`: the tabs, the keyboard or the edge of the window.
    fn toast(&mut self, bottom: i32) {
        const LINE: i32 = 20;
        let t = self.ui.anim.toast.position();
        if t <= 0.0 {
            return;
        }
        let (th, screen) = (self.th, self.screen);
        let w = screen.content_w().min(440);
        let msg = self.ui.toast_msg.clone();
        let offer = self.ui.offer.as_ref().map(|offer| match offer {
            Offer::AppSettings => (Icon::Sliders, self.tr.tab_settings),
            _ => (Icon::Undo, self.tr.btn_undo),
        });
        let button_w = offer.map_or(0, |(_, label)| self.text_width(label, FS_SUB, true) + self.dp(icon_size::BUTTON + 6 + 20));
        let room = self.dp(w - 2 * PAD) - if offer.is_some() { button_w } else { 0 };
        let lines = self.wrap(&msg, FS_SUB, true, room);
        let h = 28 + LINE * lines.len() as i32;
        let slide = ((1.0 - t) * self.dp(h + 16) as f32).round() as i32;
        self.ox = screen.x + (self.dp(screen.content_w()) - self.dp(w)) / 2;
        self.oy = bottom + slide;
        let rc = self.rc(0, -h - 12, w, -12);
        // Dark on light and light on dark, so that it stands out from the cards below.
        let (fill, ink) = (th.text_primary, th.surface);
        self.fill(rc, fill, fill, radius::SM + 2);
        let align = if offer.is_some() { Align::Left } else { Align::Center };
        for (i, line) in lines.iter().enumerate() {
            let y = -h - 12 + 14 + LINE * i as i32;
            let rc = self.rc(PAD, y, PAD, y + LINE);
            self.text(UiRect { x1: rc.x0 + room, ..rc }, line, FS_SUB, true, ink, align);
        }
        let Some((icon, label)) = offer else { return };
        let act = TouchAction::TakeOffer;
        let (edge, half) = (self.dp(7), self.dp(17));
        let mid = (rc.y0 + rc.y1) / 2;
        let button = UiRect::new(rc.x1 - edge - button_w, mid - half, rc.x1 - edge, mid + half);
        let tint = fill.lerp(ink, 0.16 + 0.14 * self.ui.anim.press.get(act));
        self.button(button, Look { fill: tint, border: tint, ink }, 1.0, icon, label, FS_SUB, act);
        // Fingers need more room than the button has.
        let reach = self.dp(10);
        self.zone(UiRect::new(button.x0 - reach, rc.y0 - reach, rc.x1, rc.y1 + reach), act);
    }

    fn bottom_bar(&mut self, y0: i32) {
        let (th, w, h) = (self.th, self.cv.width, self.cv.height);
        let rc = UiRect::new(0, y0, w, h);
        self.cv.fill_rect(rc, th.chrome);
        self.hairline(rc, th.border);
        let safe = self.screen.safe;
        // Tabs that are far apart are hard to reach and to read as one group.
        let slot_w = (safe.w() / 3).min(self.dp(150));
        let x0 = (safe.x0 + safe.x1 - slot_w * 3) / 2;
        self.tabs(|i, _| ((x0 as f32 + i * slot_w as f32).round() as i32, y0), slot_w, NAV_H, EDGE);
    }

    fn rail(&mut self) {
        let (th, h, safe) = (self.th, self.cv.height, self.screen.safe);
        let x1 = self.screen.page_x0();
        self.cv.fill_rect(UiRect::new(0, 0, x1, h), th.chrome);
        let line = (self.screen.unit * 0.7).round().max(1.0) as i32;
        self.cv.fill_rect(UiRect::new(x1 - line, 0, x1, h), th.border);
        (self.ox, self.oy) = (safe.x0, safe.y0);
        let room = (safe.h() as f32 / self.screen.unit) as i32;
        let with_badge = room >= 260;
        if with_badge {
            let mid = RAIL_W / 2;
            let badge = self.rc(mid - 18, 12, mid + 18, 48);
            #[cfg(test)]
            seen::shape(badge);
            self.cv.draw_brand_badge(&mut self.ui.sprites, badge);
        }
        let first = if with_badge { 64 } else { 0 };
        let pitch = ((room - first) / 3).min(72);
        let y0 = safe.y0 + self.dp(first);
        self.tabs(|i, p| (safe.x0, y0 + (i * p.dp(pitch) as f32).round() as i32), x1 - safe.x0, pitch, space::CONTROL_GAP);
    }

    /// The three tabs. `at` gives the corner of a slot for its index, which is fractional while the pill moves.
    /// The pill around icon and label is `margin` away from the sides of its slot.
    fn tabs(&mut self, at: impl Fn(f32, &Self) -> (i32, i32), slot_w: i32, slot_h: i32, margin: i32) {
        const PILL_H: i32 = 52;
        const LABEL_H: i32 = 18;
        let th = self.th;
        let pill_rc = |i: f32, p: &Self| {
            let (x, y) = at(i, p);
            let y = y + p.dp((slot_h - PILL_H) / 2);
            UiRect::new(x + p.dp(margin), y, x + slot_w - p.dp(margin), y + p.dp(PILL_H))
        };
        let tabs = [
            (MobileTab::Connect, self.tr.tab_connect, Icon::Mic),
            (MobileTab::Audio, self.tr.tab_audio, Icon::WaveFilter),
            (MobileTab::Settings, self.tr.tab_settings, Icon::Sliders),
        ];
        for (i, (tab, ..)) in tabs.into_iter().enumerate() {
            let press = self.ui.anim.press.get(TouchAction::Tab(tab));
            if press > 0.0 {
                let fill = th.chrome.lerp(th.subtle, press);
                self.fill(pill_rc(i as f32, self), fill, fill, radius::LG);
            }
        }
        let pill = self.ui.anim.tab_pill.value;
        let rc = pill_rc(pill, self);
        self.fill(rc, th.accent_soft, th.accent_soft, radius::LG);
        let relabel = self.ui.anim.page.chrome_opacity();
        for (i, (tab, label, icon)) in tabs.into_iter().enumerate() {
            let rc = pill_rc(i as f32, self);
            let near = selection(pill, i);
            let act = TouchAction::Tab(tab);
            let idle = th.text_secondary.lerp(th.text_primary, self.ui.anim.press.get(act));
            let color = idle.lerp(th.accent_text, near);
            // Icon and label are centered together.
            let top = rc.y0 + self.dp((PILL_H - icon_size::ENTRY - LABEL_H) / 2);
            let icon_rc = UiRect::new(rc.x0, top, rc.x1, top + self.dp(icon_size::ENTRY));
            self.icon(icon_rc, icon_size::ENTRY, icon, color);
            // A new version waits in the settings.
            let waiting = self.ui.anim.update.amount(|s| s.ready().is_some());
            if tab == MobileTab::Settings && waiting > 0.0 {
                let (x, y) = ((rc.x0 + rc.x1) / 2 + self.dp(14), icon_rc.y0 + self.dp(3));
                self.cv.fill_circle_alpha(x as f32, y as f32, 3.5 * self.screen.unit, th.accent, waiting);
            }
            let label_rc = UiRect::new(rc.x0, icon_rc.y1, rc.x1, icon_rc.y1 + self.dp(LABEL_H));
            self.group(label_rc, th.chrome.lerp(th.accent_soft, near), relabel, |p| {
                p.text(label_rc, label, FS_TAB, true, color, Align::Center);
            });
            let (x, y) = at(i as f32, self);
            self.zone(UiRect::new(x, y, x + slot_w, y + self.dp(slot_h)), act);
        }
    }
}

// Connect.
impl Painter<'_, '_> {
    /// Asks whether a new PC may connect. Moves everything below it down as it unfolds.
    fn pairing_card(&mut self) {
        const H: i32 = 206;
        let t = self.ui.anim.pairing.value.clamp(0.0, 1.0);
        let Some(prompt) = self.ui.prompt.clone().filter(|_| t > 0.0) else { return };
        let (tr, th, right) = (self.tr, self.th, self.right());
        let height = (self.dp(H + self.screen.gap) as f32 * t).round() as i32;
        let top = self.oy;
        self.clipped(self.cv.clip_y0, top + height, |p| {
            p.group(p.rc(0, 0, p.w, H), th.canvas, t, |p| {
                p.card(p.dp(H), tr.pair_title);
                let rc = p.rc(PAD, TITLE_H, right, TITLE_H + PC_H);
                p.fill(rc, th.accent_soft, th.accent_soft, radius::SM);
                // A narrow column has no room for the icon next to a long address.
                let x = if p.w >= MIN_COLUMN + 16 {
                    p.pc_icon(TITLE_H, PC_H, th.accent_text);
                    PC_TEXT_X
                } else {
                    PAD + 12
                };
                let code = code_text(prompt.code);
                let code_w = p.text_width(&code, FS_TITLE, true);
                let code_rc = UiRect::new(rc.x1 - p.dp(12) - code_w, rc.y0, rc.x1 - p.dp(12), rc.y1);
                p.text(code_rc, &code, FS_TITLE, true, th.accent_text, Align::Right);
                let ip = prompt.ip.to_string();
                let name = if prompt.name.is_empty() { &ip } else { &prompt.name };
                p.pc_labels((x, TITLE_H), code_rc.x0 - p.dp(12), name, prompt.ip, &ip, th.accent_text);
                let rc = p.rc(PAD, TITLE_H + PC_H + 8, right, TITLE_H + PC_H + 28);
                p.text(rc, tr.pair_hint, FS_SUB, false, th.text_secondary, Align::Left);

                let half = (right - PAD - space::CONTROL_GAP) / 2;
                let deny = TouchAction::AnswerPairing(false);
                let (rc, look) = (p.rc(PAD, H - PAD - 44, PAD + half, H - PAD), p.look(Tone::Neutral, deny));
                p.button(rc, look, 1.0, Icon::Close, tr.pair_deny, FS_BODY, deny);
                let allow = TouchAction::AnswerPairing(true);
                let (rc, look) = (p.rc(right - half, H - PAD - 44, right, H - PAD), p.look(Tone::Primary, allow));
                p.button(rc, look, 1.0, Icon::Check, tr.pair_allow, FS_BODY, allow);
            });
        });
        self.oy = top + height;
    }

    /// Round microphone button, state, level and two quick controls. All of it follows `anim.stage`.
    /// A low window puts the button next to the text.
    fn microphone_card(&mut self) {
        let (tr, th, right, unit) = (self.tr, self.th, self.right(), self.screen.unit);
        let low = self.screen.short;
        let stage = self.ui.anim.stage;
        // Radius of the button, its center, and the height that its halo needs at full level.
        let (r, cx, cy, h) = if low { (28.0, PAD + 43, 60, 180) } else { (42.0, self.w / 2, 80, 292) };
        let height = self.dp(h);
        self.card(height, "");

        let center = self.rc(cx, cy, self.w - cx, cy);
        let (x, y) = (if low { center.x0 as f32 } else { (center.x0 + center.x1) as f32 * 0.5 }, center.y0 as f32);
        let running = stage.amount(|s| s != LinkState::Idle);
        let breath = running * (0.5 + 0.5 * self.ui.anim.pulse_phase.sin());
        let swell = (breath * 4.0 + self.ui.anim.meter.level * 8.0) * r / 42.0;
        let scale = 1.0 - 0.06 * self.ui.anim.press.get(TouchAction::ToggleStream);
        let halo = r * 0.24;
        let reach = (r + halo + 12.0 * r / 42.0).ceil() as i32;
        let fill = stage.blend(|s| s.colors(&th).fill);
        #[cfg(test)]
        {
            let (x, y, reach) = (x as i32, y as i32, self.dp(reach));
            seen::shape(UiRect::new(x - reach, y - reach, x + reach, y + reach));
        }
        let r = r * scale;
        self.cv.fill_circle_alpha(x, y, (r + halo + swell) * unit, stage.blend(|s| s.colors(&th).glow), 1.0);
        self.cv.fill_circle_alpha(x, y, (r + (halo + swell) * 0.5) * unit, stage.blend(|s| s.colors(&th).soft), 1.0);
        self.cv.fill_circle_alpha(x, y, r * unit, fill, 1.0);
        let (icon, opacity) = stage.content(|s| match s {
            LinkState::Idle => Icon::Mic,
            LinkState::Muted => Icon::MicMuted,
            _ => Icon::Stop,
        });
        let half = (r * unit * 0.66) as i32;
        let icon_rc = UiRect::new(x as i32 - half, y as i32 - half, x as i32 + half, y as i32 + half);
        self.group(icon_rc, fill, opacity, |p| {
            p.cv.draw_icon(&mut p.ui.sprites, x, y, r * unit, icon, stage.blend(|s| s.colors(&th).on));
        });
        let reach = self.dp(reach);
        self.zone(UiRect::new(x as i32 - reach, y as i32 - reach, x as i32 + reach, y as i32 + reach), TouchAction::ToggleStream);

        let chosen = match self.ui.active_pcs.as_slice() {
            [] => tr.mob_choose_pc.to_string(),
            [(ip, _)] => self.ui.pc_name(*ip).unwrap_or_else(|| ip.to_string()),
            many => tr.mob_many_pcs.replace("{}", &many.len().to_string()),
        };
        let (_, _, _, _, delay_tenths, ..) = read_telemetry_internal();
        let ((title, line), opacity) = stage.content(|s| match s {
            LinkState::Idle => (tr.mob_tap_start.to_string(), chosen.clone()),
            LinkState::Muted => (tr.mob_mic_muted.to_string(), chosen.clone()),
            LinkState::Connecting => (chosen.clone(), tr.mob_connecting.to_string()),
            _ if delay_tenths > 0 => (chosen.clone(), format!("{} {} ms", tr.delay, delay_tenths.div_ceil(10))),
            _ => (chosen.clone(), tr.mob_live.to_string()),
        });
        let (x0, y, align) = if low { (PAD + 96, 26, Align::Left) } else { (PAD, 148, Align::Center) };
        let rc = self.rc(x0, y, right, y + 44);
        self.group(rc, th.surface, opacity, |p| {
            let rc = p.rc(x0, y, right, y + 24);
            p.text(rc, &title, FS_H2, true, th.text_primary, align);
            let rc = p.rc(x0, y + 24, right, y + 44);
            p.text(rc, &line, FS_SUB, false, stage.blend(|s| s.colors(&th).text), align);
        });

        let y = if low { 84 } else { 204 };
        let rc = self.rc(x0, y, right, y + 10);
        #[cfg(test)]
        seen::shape(rc);
        components::level_meter(self.cv, rc, (right - x0) / 9, &self.ui.anim.meter, unit, &th);

        let half = (right - PAD - space::CONTROL_GAP) / 2;
        let muted = stage.amount(|s| s == LinkState::Muted);
        let ((icon, label), opacity) = stage.content(|s| match s {
            LinkState::Muted => (Icon::Mic, tr.btn_unmute),
            _ => (Icon::MicMuted, tr.btn_mute),
        });
        let cfg = self.ui.options.stream_cfg;
        let format = format!("{} kHz | {} ms", cfg.sample_rate / 1000, cfg.frame_ms);
        // Both buttons have an icon or none.
        let roomy = self.text_width(&format, FS_SUB, true) <= self.dp(half - 20 - 6 - icon_size::BUTTON);
        let icon = roomy.then_some(icon);
        let act = TouchAction::ToggleMute;
        let rc = self.rc(PAD, h - PAD - 44, PAD + half, h - PAD);
        self.button(rc, self.mix(Tone::Neutral, Tone::Warn, muted, act), opacity * (0.4 + 0.6 * running), icon, label, FS_SUB, act);
        let act = TouchAction::Tab(MobileTab::Audio);
        let rc = self.rc(right - half, h - PAD - 44, right, h - PAD);
        self.button(rc, self.look(Tone::Neutral, act), 1.0, roomy.then_some(Icon::Sliders), &format, FS_SUB, act);
        self.next_card(height);
    }

    fn pc_icon(&mut self, y: i32, h: i32, color: Rgb) {
        let rc = self.rc(PAD + 12, y, PAD + 34, y + h);
        self.icon(rc, icon_size::ENTRY, Icon::Monitor, color);
    }

    /// Name of a computer, and its address or state with the kind of its network. `x1` is in device pixels.
    fn pc_labels(&mut self, (x, y): (i32, i32), x1: i32, name: &str, ip: Ipv4Addr, line: &str, color: Rgb) {
        let rc = UiRect { x1, ..self.rc(x, y + 9, x, y + 31) };
        self.text(rc, name, FS_BODY, true, self.th.text_primary, Align::Left);
        let rc = self.rc(x, y + 31, x + icon_size::SUB, y + 51);
        self.icon(rc, icon_size::SUB, transport_icon(transport_kind(ip).unwrap_or("Wi-Fi")), color);
        let rc = UiRect { x1, ..self.rc(x + icon_size::SUB + 5, y + 31, x, y + 51) };
        self.text(rc, line, FS_SUB, false, color, Align::Left);
    }

    /// Computers to choose from, and a field for the address of another one.
    fn computers_card(&mut self) {
        const HINT_H: f32 = 32.0;
        let (tr, th, right) = (self.tr, self.th, self.right());
        let rows = self.ui.anim.pcs.len();
        let hint = (1.0 - rows).clamp(0.0, 1.0);
        let list_h = ((rows * PC_PITCH as f32 + hint * HINT_H) * self.screen.unit).round() as i32;
        let height = self.dp(TITLE_H + FIELD_H + PAD) + list_h;
        self.card(height, tr.mob_target_pc);
        let top = self.oy;

        let rc = self.rc(PAD, TITLE_H - 4, right, TITLE_H + 20);
        self.group(rc, th.surface, hint, |p| {
            let text = if p.text_width(tr.mob_listening_pc, FS_SUB, false) > rc.w() { tr.mob_looking_pc } else { tr.mob_listening_pc };
            p.text(rc, text, FS_SUB, false, th.text_secondary, Align::Left);
        });
        let bottom = top + self.dp(TITLE_H - space::CONTROL_GAP) + list_h;
        self.clipped(self.cv.clip_y0, bottom, |p| {
            for (i, pc) in p.ui.unified_pcs().into_iter().enumerate() {
                let (row, opacity, on) = p.ui.anim.pcs.row(pc.ip).unwrap_or((i as f32, 0.0, 0.0));
                p.oy = top + p.dp(TITLE_H) + (row * PC_PITCH as f32 * p.screen.unit).round() as i32;
                let rc = p.rc(PAD, 0, right, PC_H);
                p.group(rc, th.surface, opacity, |p| p.pc_row(&pc, on));
            }
        });

        self.oy = top + self.dp(TITLE_H) + list_h;
        let rc = self.rc(PAD, 0, right, FIELD_H);
        let inner = self.rc(PC_TEXT_X, 0, right - 52, FIELD_H);
        // The example goes first when there is not enough room.
        let mut hint = tr.mob_ip_placeholder;
        if self.text_width(hint, FS_BODY, false) > inner.w() {
            hint = hint.split(" (").next().unwrap_or(hint);
        }
        self.field(rc, inner, Field::Address, "", hint, FS_BODY);
        self.pc_icon(0, FIELD_H, th.text_tertiary);
        let focus = self.ui.anim.focus.get(Field::Address);
        let (done, opacity) = swap(focus);
        let act = if done { TouchAction::EndEdit } else { TouchAction::BeginEdit(Field::Address) };
        let look = self.mix(Tone::Neutral, Tone::Primary, focus, act);
        let rc = self.rc(right - 44, 8, right - 8, FIELD_H - 8);
        self.button(rc, look, opacity, if done { Icon::Check } else { Icon::Plus }, "", FS_BODY, act);
        self.oy = top;
        self.next_card(height);
    }

    /// Entry of the computer list. `on` runs to 1 as the computer is chosen: blue while idle, green on air.
    fn pc_row(&mut self, pc: &PcEntry, on: f32) {
        let (th, right) = (self.th, self.right());
        let act = TouchAction::TogglePcTarget(pc.ip, pc.port);
        let press = self.ui.anim.press.get(act);
        let stage = self.ui.anim.stage;
        let chosen = |idle: Rgb, live: Rgb| stage.blend(|s| if s.is_linked() { live } else { idle });
        let rc = self.rc(PAD, 0, right, PC_H);
        let fill = th.well.lerp(th.subtle, press).lerp(chosen(th.accent_soft, th.live_soft), on);
        self.fill(rc, fill, fill.lerp(chosen(th.accent_border, th.live_border), on), radius::SM);
        self.zone(rc, act);
        let idle = if pc.online { th.accent } else { th.text_tertiary };
        self.pc_icon(0, PC_H, idle.lerp(chosen(th.accent_text, th.live_text), on));

        let ip = pc.ip.to_string();
        let state = match pc.note {
            Some(note) => note,
            None if !pc.saved => self.tr.pc_badge_new,
            None if pc.online => self.tr.pc_badge_ready,
            None => self.tr.pc_badge_saved,
        };
        let (title, line) = match pc.name.is_empty() {
            true => (ip.as_str(), state),
            false if pc.note.is_some() || !pc.saved => (pc.name.as_str(), state),
            false => (pc.name.as_str(), ip.as_str()),
        };
        // A PC that gets sound has to be stopped first.
        let on_air = on * stage.amount(|s| s != LinkState::Idle);
        let removable = pc.saved && pc.note.is_none() && on_air < 0.5;
        let x1 = self.rc(0, 0, right - if removable { 92 } else { 48 }, 0).x1;
        let color = th.text_secondary.lerp(chosen(th.accent_text, th.live_text), on);
        self.pc_labels((PC_TEXT_X, 0), x1, title, pc.ip, line, color);

        // A computer that has to be allowed first is added, any other is ticked.
        let mark = self.rc(right - 38, 0, right - 14, PC_H);
        if !pc.known && on == 0.0 {
            self.icon(mark, icon_size::ROW, Icon::Plus, th.text_secondary);
        } else {
            let (x, y) = ((mark.x0 + mark.x1) as f32 * 0.5, (mark.y0 + mark.y1) as f32 * 0.5);
            let (r, unit) = (11.0, self.screen.unit);
            let color = chosen(th.accent, th.live);
            #[cfg(test)]
            seen::icon(mark, (r * 2.0 * unit) as i32);
            self.cv.fill_circle_alpha(x, y, r * unit, th.border_hover, 1.0 - on);
            self.cv.fill_circle_alpha(x, y, (r - 1.8) * unit, fill, 1.0 - on);
            self.cv.fill_circle_alpha(x, y, r * (0.5 + 0.5 * on) * unit, color, on);
            if on > 0.5 {
                let ink = color.lerp(chosen(th.accent_on, th.live_on), on * 2.0 - 1.0);
                self.cv.draw_icon(&mut self.ui.sprites, x, y, 15.0 * unit, Icon::Check, ink);
            }
        }
        if removable {
            let act = TouchAction::ForgetPc(pc.ip);
            let rc = self.rc(right - 86, 12, right - 50, PC_H - 12);
            let look = Look { ink: th.text_tertiary, fill, border: fill }.lerp(self.look(Tone::Danger, act), self.ui.anim.press.get(act));
            self.group(rc, fill, 1.0 - on_air, |p| p.button(rc, look, 1.0, Icon::Trash, "", FS_BODY, act));
        }
    }

    fn addresses_card(&mut self) {
        let tr = self.tr;
        let ips: Vec<_> = self.ui.phone_ips.iter().take(2).copied().collect();
        if ips.is_empty() {
            let height = self.dp(TITLE_H + 24 + PAD);
            self.card(height, tr.mob_this_phone_ip);
            let rc = self.rc(PAD, TITLE_H - 2, self.right(), TITLE_H + 24);
            self.text(rc, tr.mob_no_network, FS_BODY, false, self.th.text_secondary, Align::Left);
            return self.next_card(height);
        }
        let rows: Vec<Row> = ips.into_iter().map(|(kind, ip)| row(transport_icon(kind), kind, "", Control::Value(ip.to_string()))).collect();
        self.rows_card(tr.mob_this_phone_ip, None, &rows);
    }
}

// Audio and settings.
impl Painter<'_, '_> {
    fn sound_cards(&mut self) {
        let (tr, a) = (self.tr, &self.ui.anim);
        let rows = [
            row(Icon::Pulse, tr.mob_quality_rate, tr.about_rate, Control::Choice(a.sr_pill.value, [
                (tr.mob_q_voice, TouchAction::SetSampleRate(16_000)),
                (tr.mob_q_compact, TouchAction::SetSampleRate(24_000)),
                (tr.mob_q_studio, TouchAction::SetSampleRate(48_000)),
            ])),
            row(Icon::Lossless, tr.mob_uncompressed, tr.about_pcm, Control::Switch(a.sw_uncomp.value, TouchAction::ToggleUncompressed)),
            row(Icon::Timer, tr.mob_latency_buf, tr.about_frame, Control::Choice(a.buf_pill.value, [
                (tr.mob_buf_low, TouchAction::SetFrameMs(5)),
                (tr.mob_buf_bal, TouchAction::SetFrameMs(10)),
                (tr.mob_buf_safe, TouchAction::SetFrameMs(20)),
            ])),
        ];
        self.rows_card(tr.mob_sound_quality, Some(HelpCard::Quality), &rows);

        let (gain, gate) = (self.ui.options.gain_pct, self.ui.options.gate_peak);
        let gate_value = if gate == 0 { tr.label_off.to_string() } else { format!("{}%", (gate * 100 + 750) / 1500) };
        let rows = [
            row(Icon::Mic, tr.mob_mic_gain, tr.about_gain, Control::Slider {
                value: format!("{gain}%"),
                frac: (gain - 25) as f32 / 275.0,
                which: DragSlider::Volume,
            }),
            row(Icon::Gate, tr.mob_noise_gate, tr.about_gate, Control::Slider {
                value: gate_value,
                frac: gate as f32 / 1500.0,
                which: DragSlider::Gate,
            }),
        ];
        self.rows_card(tr.mob_input_level, Some(HelpCard::Input), &rows);
    }

    fn processing_card(&mut self) {
        let (tr, a) = (self.tr, &self.ui.anim);
        let rows = [
            row(Icon::WaveFilter, tr.mob_env_denoise, tr.about_denoise, Control::Choice(a.denoise_pill.value, [
                (tr.label_off, TouchAction::SetDenoiseLevel(0)),
                (tr.pc_denoise_bal, TouchAction::SetDenoiseLevel(1)),
                (tr.pc_denoise_strong, TouchAction::SetDenoiseLevel(2)),
            ])),
            row(Icon::Keyboard, tr.mob_kb_suppress, tr.about_keyboard, Control::Switch(a.sw_kb.value, TouchAction::ToggleKeyboardSuppress)),
            row(Icon::VoiceDsp, tr.mob_voice_ns, tr.about_voice_dsp, Control::Switch(a.sw_dsp.value, TouchAction::ToggleVoiceDsp)),
            row(Icon::Moon, tr.mob_pause_silence, tr.about_silence, Control::Switch(a.sw_dtx.value, TouchAction::ToggleDtxSleep)),
        ];
        self.rows_card(tr.pc_audio_proc, Some(HelpCard::Processing), &rows);
    }

    fn general_card(&mut self) {
        let (tr, a) = (self.tr, &self.ui.anim);
        let name = Control::Input(Field::Name, self.ui.device_name.clone(), self.ui.default_name.clone());
        let rows = [
            row(Icon::Phone, tr.mob_device_name, tr.about_name, name),
            row(Icon::AutoStart, tr.mob_auto_start, tr.about_auto_start, Control::Switch(a.sw_autostart.value, TouchAction::ToggleAutoStart)),
            row(Icon::Monitor, tr.mob_allow_pc, tr.about_allow_pc, Control::Switch(a.sw_autoaccept.value, TouchAction::ToggleAutoAccept)),
            row(Icon::ScreenOff, tr.mob_screen_off, tr.about_screen_off, Control::Switch(a.sw_wakelock.value, TouchAction::ToggleWakeLock)),
            row(Icon::Theme, tr.theme_section, "", Control::Choice(a.mode_pill.value, [
                (tr.lang_auto, TouchAction::SetTheme(ThemeMode::Auto)),
                (tr.theme_light, TouchAction::SetTheme(ThemeMode::Light)),
                (tr.theme_dark, TouchAction::SetTheme(ThemeMode::Dark)),
            ])),
            row(Icon::Globe, tr.lang_section, "", Control::Choice(a.lang_pill.value, [
                (tr.lang_auto, TouchAction::SetLangPref(LangPref::Auto)),
                (tr.lang_ko, TouchAction::SetLangPref(LangPref::Ko)),
                (tr.lang_en, TouchAction::SetLangPref(LangPref::En)),
            ])),
            row(Icon::Undo, tr.reset_title, tr.about_reset_phone, Control::Button {
                label: tr.reset_button.to_string(),
                act: TouchAction::ResetOptions,
                on: 1.0,
            }),
        ];
        self.rows_card(tr.mob_preferences, Some(HelpCard::General), &rows);
    }

    fn system_cards(&mut self) {
        let (tr, a) = (self.tr, &self.ui.anim);
        let known = self.ui.saved_pcs.len();
        let pin = Control::Input(Field::Pin, self.ui.options.pin_input.clone(), tr.label_off.to_string());
        let rows = [
            row(Icon::PinLock, tr.pc_pin_opt, tr.about_pin, pin),
            row(Icon::Battery, tr.mob_battery, tr.about_battery, Control::Switch(a.sw_battery.value, TouchAction::RequestBatteryUnrestricted)),
            row(Icon::Shield, tr.mob_known_pcs, tr.about_known_pcs, Control::Button {
                label: format!("{} ({known})", tr.btn_delete_all),
                act: TouchAction::ForgetPcs,
                on: (known > 0) as u8 as f32,
            }),
        ];
        self.rows_card(tr.mob_sec_bg, Some(HelpCard::Security), &rows);

        let auto = Control::Switch(self.ui.anim.sw_update.value, TouchAction::ToggleAutoUpdate);
        let rows = [
            row(Icon::Download, "", tr.about_update, Control::Update),
            row(Icon::Refresh, tr.update_auto, tr.about_auto_phone, auto),
            row(Icon::Link, "GitHub", tr.about_links, Control::Buttons([
                (tr.link_notes, TouchAction::OpenPage(NOTES_URL)),
                (tr.link_report, TouchAction::OpenPage(ISSUES_URL)),
            ])),
        ];
        self.rows_card(tr.update_title, Some(HelpCard::Update), &rows);
    }
}
