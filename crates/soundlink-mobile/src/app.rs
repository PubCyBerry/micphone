//! The app without Android: state and animation here, layout and drawing in `view`.
//!
//! `android` holds the bindings, the event loop and everything that asks the system. The other parts also build
//! for the computer, where the tests draw every screen.

#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

#[cfg(target_os = "android")]
pub mod android;
#[cfg(test)]
mod layout_test;
mod view;

use soundlink_core::components::{self, LinkState, Look, Tone, Topic};
use soundlink_core::design::{approach, icon_size, radius, space, Rgb, Spring, ThemeColors, ThemeMode};
use soundlink_core::i18n::{strings, Lang, LangPref, Strings};
use soundlink_core::icons::{transport_icon, Icon};
use soundlink_core::motion::{
    selection, swap, Exchange, LevelMeter, Levels, ListMotion, PageMotion, ThemeFade, ToastMotion, PULSE_RATE,
    TOAST_ACTION_HOLD,
};
use soundlink_core::crypto::Key;
use soundlink_core::protocol::{is_device_name_char, DEFAULT_UDP_PORT, MAX_DEVICE_NAME_BYTES};
use soundlink_core::update::{Named, Status, Version, ISSUES_URL, NOTES_URL};

#[cfg(test)]
use soundlink_uicheck as seen;

use crate::font_renderer::{FrameCanvas, UiRect};
use crate::link::{self, Prompt, Target};
use crate::ttf::TtfFont;
use view::{Display, MAX_PC_ROWS};
use crate::{
    clean_device_name, read_telemetry_internal, set_denoise_internal, set_dtx_enabled_internal,
    set_gain_and_gate_internal, set_local_name, set_pin_internal, set_uncompressed_internal, DiscoveredPc, StreamConfig,
    MAX_PC_TARGETS, SHARED,
};

#[cfg(target_os = "android")]
use android::run_on_main;
#[cfg(not(target_os = "android"))]
fn run_on_main(_: MainTask) {}

/// What the system tells the app when it starts.
struct SystemInfo {
    lang: Lang,
    dark: bool,
    device_name: String,
    font: Option<TtfFont>,
}

/// Work that Android only accepts on the activity's main thread.
#[repr(u8)]
#[derive(Clone, Copy)]
enum MainTask {
    SystemBars = 1,
    BeginEdit = 2,
    PollEdit = 3,
    EndEdit = 4,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Pin,
    Address,
}

impl Field {
    /// Android `InputType` that selects the keyboard layout.
    fn input_type(self) -> i32 {
        const TEXT: i32 = 1;
        const NUMBER: i32 = 2;
        const DECIMAL: i32 = 0x2000;
        match self {
            Field::Name => TEXT,
            Field::Pin => NUMBER,
            Field::Address => NUMBER | DECIMAL,
        }
    }

    /// The part of `raw` this field can hold.
    fn accept(self, raw: &str) -> String {
        match self {
            Field::Name => {
                let mut bytes = 0;
                let fits = |c: &char| {
                    bytes += c.len_utf8();
                    bytes <= MAX_DEVICE_NAME_BYTES
                };
                raw.chars().filter(|c| is_device_name_char(*c)).take_while(fits).collect()
            }
            Field::Pin => raw.chars().filter(char::is_ascii_digit).take(8).collect(),
            // Number keyboards have a comma but no colon, which separates the port.
            Field::Address => {
                let colons = raw.chars().map(|c| if c == ',' { ':' } else { c });
                colons.filter(|c| c.is_ascii_digit() || matches!(c, '.' | ':')).take(21).collect()
            }
        }
    }
}

/// Text being typed. A 1 px `EditText` receives it from the keyboard and the app draws it itself,
/// because a window with a native surface does not draw its views.
#[derive(Clone)]
struct TextEdit {
    field: Field,
    text: String,
    /// Caret position in UTF-16 units.
    caret: usize,
    /// Height the keyboard covers, 0 while it is hidden.
    keyboard_px: i32,
    keyboard_seen: bool,
    /// Enter was pressed on a real keyboard.
    entered: bool,
    since: Instant,
}

impl TextEdit {
    fn caret_visible(&self) -> bool {
        self.since.elapsed().as_millis() % 1060 < 530
    }

    fn split_at_caret(&self) -> (&str, &str) {
        let mut units = 0;
        let end = self.text.char_indices().find(|(_, c)| {
            units += c.len_utf16();
            units > self.caret
        });
        self.text.split_at(end.map_or(self.text.len(), |(i, _)| i))
    }
}

/// How fast a page that was pushed comes to rest, per second.
const SCROLL_DECAY: f32 = 7.5;

const SETTINGS_FILE: &str = "soundlink_cfg.txt";

/// Whether the system bars need dark icons.
static LIGHT_BARS: AtomicBool = AtomicBool::new(false);
static TEXT_EDIT: Mutex<Option<TextEdit>> = Mutex::new(None);

/// Transport of a private address: `VPN` (Tailscale range), `USB` tethering or `Wi-Fi`.
fn transport_kind(ip: Ipv4Addr) -> Option<&'static str> {
    match ip.octets() {
        [100, 64..=127, ..] => Some("VPN"),
        [192, 168, 42 | 43, _] => Some("USB"),
        [192, 168, ..] | [10, ..] | [172, 16..=31, ..] => Some("Wi-Fi"),
        _ => None,
    }
}

// ============================================================================
// Mobile UI Model, Spring Motion Engine, Multi-PC Targets & Audio Config
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobileTab {
    Connect,
    Audio,
    Settings,
}

impl MobileTab {
    fn index(self) -> f32 {
        match self {
            MobileTab::Connect => 0.0,
            MobileTab::Audio => 1.0,
            MobileTab::Settings => 2.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragSlider {
    None,
    Volume,
    Gate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TouchAction {
    Tab(MobileTab),
    ToggleStream,
    ToggleMute,
    TogglePcTarget(Ipv4Addr, u16),
    Drag(DragSlider),
    SetSampleRate(u32),
    ToggleUncompressed,
    SetFrameMs(u32),
    SetDenoiseLevel(u8),
    ToggleKeyboardSuppress,
    ToggleVoiceDsp,
    ToggleDtxSleep,
    ToggleAutoStart,
    ToggleAutoAccept,
    ToggleWakeLock,
    BeginEdit(Field),
    EndEdit,
    SetTheme(ThemeMode),
    SetLangPref(LangPref),
    RequestBatteryUnrestricted,
    ToggleHelp(HelpCard),
    /// Whether the PC that asks may connect.
    AnswerPairing(bool),
    ForgetPcs,
    ForgetPc(Ipv4Addr),
    /// The button on the toast.
    TakeOffer,
    OpenPage(&'static str),
    ResetOptions,
    /// Checks for a new version or installs the one that was found.
    Update,
    ToggleAutoUpdate,
}

/// Cards that explain their options.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HelpCard {
    Quality,
    Processing,
    Input,
    General,
    Security,
    Update,
}

const HELP_CARDS: usize = 6;

struct MobileMotion {
    last_tick: Instant,
    theme: ThemeFade,
    page: PageMotion,
    /// Everything on the microphone card follows this one value.
    stage: Exchange<LinkState>,
    chip: Exchange<LinkState>,
    chip_w: Spring,
    pcs: ListMotion<Ipv4Addr, MAX_PC_ROWS>,
    press: Levels<TouchAction, 6>,
    grip: Levels<DragSlider, 2>,
    focus: Levels<Field, 3>,
    keyboard: Spring,
    toast: ToastMotion,
    meter: LevelMeter,
    pulse_phase: f32,
    tab_pill: Spring,
    mode_pill: Spring,
    lang_pill: Spring,
    sr_pill: Spring,
    buf_pill: Spring,
    denoise_pill: Spring,
    sw_uncomp: Spring,
    sw_kb: Spring,
    sw_dsp: Spring,
    sw_dtx: Spring,
    sw_autostart: Spring,
    sw_autoaccept: Spring,
    sw_wakelock: Spring,
    sw_battery: Spring,
    sw_update: Spring,
    /// Everything on the update button follows this one value.
    update: Exchange<Status>,
    update_fill: Spring,
    help: [Spring; HELP_CARDS],
    /// The card with a connection request.
    pairing: Spring,
}

/// Everything that a reset puts back. The name of the phone and the registered PCs are not part of it.
#[derive(Clone, Debug, PartialEq)]
struct Options {
    lang_pref: LangPref,
    theme: ThemeMode,
    pin_input: String,
    stream_cfg: StreamConfig,
    denoise_level: u8,
    keyboard_suppress: bool,
    gain_pct: i32,
    gate_peak: i32,
    dtx_enabled: bool,
    auto_start_on_launch: bool,
    auto_accept_pc: bool,
    use_wakelock: bool,
    auto_update: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            lang_pref: LangPref::Auto,
            theme: ThemeMode::Auto,
            pin_input: String::new(),
            stream_cfg: StreamConfig::default(),
            denoise_level: 0,
            keyboard_suppress: false,
            gain_pct: 100,
            gate_peak: 180,
            dtx_enabled: true,
            auto_start_on_launch: false,
            auto_accept_pc: true,
            use_wakelock: true,
            auto_update: false,
        }
    }
}

impl Options {
    fn pin_u32(&self) -> u32 {
        self.pin_input.trim().parse::<u32>().unwrap_or(0)
    }

    /// Hands the options to the engine. A running microphone takes a new format only after a restart.
    fn apply(&self) {
        link::ACCEPT_INVITES.store(self.auto_accept_pc, Ordering::Relaxed);
        set_gain_and_gate_internal(self.gain_pct, self.gate_peak);
        set_dtx_enabled_internal(self.dtx_enabled);
        set_uncompressed_internal(self.stream_cfg.uncompressed);
        set_denoise_internal(self.denoise_level, self.keyboard_suppress);
        set_pin_internal(self.pin_u32());
    }
}

impl MobileMotion {
    /// Every control that shows an option, with its position.
    fn controls(&mut self, options: &Options) -> [(&mut Spring, f32); 13] {
        let switch = |on: bool| on as u8 as f32;
        let lang = match options.lang_pref {
            LangPref::Auto => 0.0,
            LangPref::Ko => 1.0,
            LangPref::En => 2.0,
        };
        [
            (&mut self.mode_pill, options.theme as u8 as f32),
            (&mut self.lang_pill, lang),
            (&mut self.sr_pill, sr_index(options.stream_cfg.sample_rate)),
            (&mut self.buf_pill, fms_index(options.stream_cfg.frame_ms)),
            (&mut self.denoise_pill, options.denoise_level as f32),
            (&mut self.sw_uncomp, switch(options.stream_cfg.uncompressed)),
            (&mut self.sw_kb, switch(options.keyboard_suppress)),
            (&mut self.sw_dsp, switch(options.stream_cfg.voice_dsp)),
            (&mut self.sw_dtx, switch(options.dtx_enabled)),
            (&mut self.sw_autostart, switch(options.auto_start_on_launch)),
            (&mut self.sw_autoaccept, switch(options.auto_accept_pc)),
            (&mut self.sw_wakelock, switch(options.use_wakelock)),
            (&mut self.sw_update, switch(options.auto_update)),
        ]
    }
}

/// What the button on the toast does.
enum Offer {
    /// Brings deleted PCs back.
    Pcs { saved: Vec<SavedPc>, active: Vec<(Ipv4Addr, u16)> },
    Options(Box<Options>),
    /// Opens the page of the Android settings with the permissions of the app.
    AppSettings,
}

#[derive(Clone)]
struct SavedPc {
    ip: Ipv4Addr,
    port: u16,
    /// Empty until the PC has announced a name.
    name: String,
    /// `None` until the user has allowed the PC.
    key: Option<Key>,
}

struct PcEntry {
    ip: Ipv4Addr,
    port: u16,
    name: String,
    online: bool,
    saved: bool,
    /// The user has allowed it.
    known: bool,
    /// Shown instead of the address.
    note: Option<&'static str>,
}

struct AppUiModel {
    os_lang: Lang,
    options: Options,
    os_dark: bool,
    /// Name shown on other devices. Empty means `default_name`.
    device_name: String,
    default_name: String,
    edit: Option<TextEdit>,
    /// Bottom of the field being edited, in window pixels.
    edit_bottom: i32,
    tab: MobileTab,
    dragging: DragSlider,
    /// Slider under the finger until the gesture turns out to be a drag, a tap or a scroll.
    held_slider: DragSlider,
    pressed: Option<TouchAction>,
    touch_down_pos: Option<(i32, i32)>,
    touch_last_y: i32,
    touch_last_time: Instant,
    touch_scrolling: bool,
    scroll_y: f32,
    scroll_vel: f32,
    max_scroll: f32,
    display: Display,
    /// Device pixels per logical pixel, and the area that scrolls, both from the last frame.
    unit: f32,
    view: UiRect,

    saved_pcs: Vec<SavedPc>,
    /// Chosen PCs. All of them are registered.
    active_pcs: Vec<(Ipv4Addr, u16)>,
    discovered_pcs: Vec<DiscoveredPc>,
    /// The connection request on the screen, kept while its card closes.
    prompt: Option<Prompt>,
    /// Address of the PC the user has asked for.
    asking: Option<Ipv4Addr>,
    /// The microphone was waiting for the PC to be registered.
    start_when_paired: bool,

    mic_allowed: bool,
    /// The user has asked for the microphone, and Android asks for the permission now.
    start_when_allowed: bool,
    battery_ok: bool,

    phone_ips: Vec<(&'static str, Ipv4Addr)>,
    zones: Vec<(UiRect, TouchAction)>,
    vol_rect: UiRect,
    gate_rect: UiRect,
    config_file: PathBuf,
    font: Option<TtfFont>,
    did_auto_start: bool,
    notifications_asked: bool,
    notifications_allowed: bool,
    update: Status,
    /// Latest version the user has been told about.
    told_version: String,
    /// The user closed the notification. Opening the app or starting the microphone brings it back.
    service_closed: bool,
    service_retry: Instant,
    connected_since_ms: i64,
    toast_msg: String,
    offer: Option<Offer>,
    anim: MobileMotion,
}

fn parse_ip_port(raw: &str) -> Option<(Ipv4Addr, u16)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((ip_s, port_s)) = s.split_once(':') {
        let ip = ip_s.trim().parse::<Ipv4Addr>().ok()?;
        let port = port_s.trim().parse::<u16>().unwrap_or(DEFAULT_UDP_PORT).max(1);
        Some((ip, port))
    } else {
        let ip = s.parse::<Ipv4Addr>().ok()?;
        Some((ip, DEFAULT_UDP_PORT))
    }
}

fn key_from_hex(hex: &str) -> Option<Key> {
    let digits = hex.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<Vec<u8>>>()?;
    digits.chunks(2).map(|d| d[0] << 4 | d.get(1).unwrap_or(&0)).collect::<Vec<u8>>().try_into().ok()
}

/// Six digits in the groups that both screens show.
fn code_text(code: u32) -> String {
    format!("{:03} {:03}", code / 1000, code % 1000)
}

fn link_state() -> LinkState {
    let (answered, quiet, ..) = read_telemetry_internal();
    match () {
        _ if !SHARED.running.load(Ordering::Relaxed) => LinkState::Idle,
        _ if SHARED.muted.load(Ordering::Relaxed) => LinkState::Muted,
        _ if !answered => LinkState::Connecting,
        _ if quiet => LinkState::Quiet,
        _ => LinkState::Live,
    }
}

fn sr_index(sr: u32) -> f32 {
    match sr {
        16_000 => 0.0,
        24_000 => 1.0,
        _ => 2.0,
    }
}

fn fms_index(fms: u32) -> f32 {
    match fms {
        5 => 0.0,
        10 => 1.0,
        _ => 2.0,
    }
}

impl AppUiModel {
    #[inline]
    fn lang(&self) -> Lang {
        self.options.lang_pref.resolve(self.os_lang)
    }

    #[inline]
    fn tr(&self) -> &'static Strings {
        strings(self.lang())
    }

    #[inline]
    fn active_colors(&self) -> ThemeColors {
        self.anim.theme.colors()
    }

    /// Crossfades to the palette of the current mode and matches the system bars to it.
    fn refresh_palette(&mut self) {
        self.anim.theme.set(self.options.theme.colors(self.os_dark));
        LIGHT_BARS.store(!self.options.theme.is_dark(self.os_dark), Ordering::Relaxed);
        run_on_main(MainTask::SystemBars);
    }

    fn announce_name(&self) {
        set_local_name(if self.device_name.is_empty() { &self.default_name } else { &self.device_name });
    }

    fn begin_edit(&mut self, field: Field) {
        if self.edit.as_ref().is_some_and(|e| e.field == field) {
            return;
        }
        self.finish_edit();
        let text = match field {
            Field::Name if self.device_name.is_empty() => self.default_name.clone(),
            Field::Name => self.device_name.clone(),
            Field::Pin => self.options.pin_input.clone(),
            Field::Address => String::new(),
        };
        let caret = text.encode_utf16().count();
        let edit = TextEdit { field, text, caret, keyboard_px: 0, keyboard_seen: false, entered: false, since: Instant::now() };
        *TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()) = Some(edit.clone());
        self.edit = Some(edit);
        run_on_main(MainTask::BeginEdit);
    }

    /// Copies the text the keyboard produced. Returns whether anything visible changed.
    fn sync_edit(&mut self) -> bool {
        let Some(edit) = self.edit.as_mut() else { return false; };
        let Some(latest) = TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return false; };
        let closed = latest.entered || latest.keyboard_seen && latest.keyboard_px == 0;
        let typed = latest.text != edit.text || latest.caret != edit.caret;
        let changed = typed || latest.caret_visible() != edit.caret_visible() || latest.keyboard_px != edit.keyboard_px;
        *edit = TextEdit { since: if typed { Instant::now() } else { edit.since }, ..latest };
        if closed {
            self.finish_edit();
        } else {
            run_on_main(MainTask::PollEdit);
        }
        changed || closed
    }

    /// Saves the field being edited and hides the keyboard.
    fn finish_edit(&mut self) {
        let Some(edit) = self.edit.take() else { return; };
        *TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        run_on_main(MainTask::EndEdit);
        let tr = self.tr();
        match edit.field {
            Field::Name => {
                let name = clean_device_name(&edit.text);
                let name = if name == self.default_name { String::new() } else { name };
                if name != self.device_name {
                    self.device_name = name;
                    self.announce_name();
                    self.show_toast(tr.toast_name_saved);
                }
            }
            Field::Pin => {
                if edit.text != self.options.pin_input {
                    self.options.pin_input = edit.text;
                    set_pin_internal(self.options.pin_u32());
                    self.show_toast(if self.options.pin_u32() > 0 { tr.mob_toast_pin_saved } else { tr.mob_toast_pin_off });
                }
            }
            Field::Address => match parse_ip_port(&edit.text) {
                Some((ip, port)) => {
                    self.upsert_saved_pc(ip, port, "");
                    self.choose_pc(ip, port);
                }
                None if edit.text.is_empty() => return,
                None => self.show_toast(tr.toast_invalid_ip),
            },
        }
        self.save();
    }

    /// Leaves the field because `touched` was touched. What the field reports must not take away an offer that the
    /// user is about to take.
    fn leave_edit(&mut self, touched: Option<TouchAction>) {
        if matches!(touched, Some(TouchAction::BeginEdit(_))) {
            return;
        }
        let offer = self.offer.take_if(|_| touched == Some(TouchAction::TakeOffer));
        self.finish_edit();
        self.offer = offer.or(self.offer.take());
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.offer = None;
        self.anim.toast.show();
    }

    /// Shows a message with a button.
    fn show_offer(&mut self, msg: &str, offer: Offer) {
        self.toast_msg = msg.into();
        self.offer = Some(offer);
        self.anim.toast.show_for(TOAST_ACTION_HOLD);
    }

    /// Saves the options and moves their controls along.
    fn save_options(&mut self) {
        for (control, value) in self.anim.controls(&self.options) {
            control.set_target(value);
        }
        self.save();
    }

    /// Takes the PCs for which `gone` holds off the list until the user undoes it.
    fn forget_pcs(&mut self, gone: impl Fn(Ipv4Addr) -> bool, msg: &str) {
        let before = Offer::Pcs { saved: self.saved_pcs.clone(), active: self.active_pcs.clone() };
        self.saved_pcs.retain(|pc| !gone(pc.ip));
        self.active_pcs.retain(|(ip, _)| !gone(*ip));
        self.share_known_keys();
        self.save();
        self.show_offer(msg, before);
    }

    /// Puts deleted PCs back where they were. One that has been registered again meanwhile stays as it is.
    fn restore_pcs(&mut self, saved: Vec<SavedPc>, active: Vec<(Ipv4Addr, u16)>) {
        for (at, pc) in saved.into_iter().enumerate() {
            if !self.saved_pcs.iter().any(|known| known.ip == pc.ip) {
                self.saved_pcs.insert(at.min(self.saved_pcs.len()), pc);
            }
        }
        // Another one may have been chosen in their place. While streaming, it stays with the PCs that get the sound.
        if !SHARED.running.load(Ordering::Relaxed) {
            self.active_pcs = active;
        }
        self.share_known_keys();
        self.save();
    }

    fn upsert_saved_pc(&mut self, ip: Ipv4Addr, port: u16, name: &str) {
        if let Some(p) = self.saved_pcs.iter_mut().find(|x| x.ip == ip) {
            p.port = port;
            if !name.is_empty() {
                p.name = name.to_string();
            }
        } else {
            if self.saved_pcs.len() >= 6 {
                self.saved_pcs.remove(0);
            }
            self.saved_pcs.push(SavedPc { ip, port, name: name.to_string(), key: None });
        }
    }

    /// Remembers a PC the user has allowed. It may have moved to another address since.
    fn register_pc(&mut self, target: &Target, name: &str) {
        let moved = |pc: &SavedPc| pc.key == Some(target.key) && pc.ip != target.ip;
        if let Some(old) = self.saved_pcs.iter().find(|pc| moved(pc)).map(|pc| pc.ip) {
            self.active_pcs.retain(|(ip, _)| *ip != old);
            self.saved_pcs.retain(|pc| pc.ip != old);
        }
        self.upsert_saved_pc(target.ip, target.port, name);
        if let Some(pc) = self.saved_pcs.iter_mut().find(|pc| pc.ip == target.ip) {
            pc.key = Some(target.key);
        }
        self.activate_pc(target.ip, target.port);
        self.share_known_keys();
        self.save();
    }

    fn share_known_keys(&self) {
        link::set_trusted(self.saved_pcs.iter().filter_map(|pc| pc.key).collect());
    }

    fn key_of(&self, ip: Ipv4Addr) -> Option<Key> {
        self.saved_pcs.iter().find(|pc| pc.ip == ip)?.key
    }

    /// The chosen PCs with the keys that the engine expects from them.
    fn targets(&self) -> Vec<Target> {
        let known = |&(ip, port): &(Ipv4Addr, u16)| Some(Target { ip, port, key: self.key_of(ip)? });
        self.active_pcs.iter().filter_map(known).collect()
    }

    /// Adds the PC to the chosen ones. One that is not registered yet is asked to show a code first.
    fn choose_pc(&mut self, ip: Ipv4Addr, port: u16) {
        if self.key_of(ip).is_none() {
            link::request_pairing(ip, port);
            self.show_toast(self.tr().toast_invited);
            return;
        }
        self.activate_pc(ip, port);
        if SHARED.running.load(Ordering::Relaxed) {
            link::set_targets(&self.targets());
        }
    }

    /// Takes over the state of a registration. Returns whether anything visible changed.
    fn follow_pairing(&mut self) -> bool {
        let (prompt, asking) = (link::prompt(), link::asking());
        let is_new = prompt.is_some() && prompt != self.prompt;
        let open = prompt.is_some() as u8 as f32;
        let changed = is_new || self.anim.pairing.target != open || self.asking != asking;
        if is_new {
            self.prompt = prompt;
            self.finish_edit();
            self.open_tab(MobileTab::Connect);
            self.scroll_y = 0.0;
        }
        self.anim.pairing.set_target(open);
        self.asking = asking;
        changed
    }

    fn open_tab(&mut self, tab: MobileTab) {
        if self.tab != tab {
            self.anim.page.enter(tab.index() - self.tab.index());
            self.tab = tab;
            self.anim.tab_pill.set_target(tab.index());
            self.anim.help = [Spring::nav(0.0); HELP_CARDS];
            self.scroll_y = 0.0;
            self.scroll_vel = 0.0;
        }
    }

    /// Announced or saved name of the PC at `ip`.
    fn pc_name(&self, ip: Ipv4Addr) -> Option<String> {
        let live = self.discovered_pcs.iter().find(|d| d.ip == ip).map(|d| &d.name);
        let saved = self.saved_pcs.iter().find(|s| s.ip == ip).map(|s| &s.name);
        live.into_iter().chain(saved).find(|n| !n.is_empty()).cloned()
    }

    fn activate_pc(&mut self, ip: Ipv4Addr, port: u16) {
        if let Some(existing) = self.active_pcs.iter_mut().find(|(eip, _)| *eip == ip) {
            existing.1 = port;
        } else {
            if self.active_pcs.len() >= MAX_PC_TARGETS {
                self.active_pcs.remove(0);
            }
            self.active_pcs.push((ip, port));
        }
    }

    fn is_pc_active(&self, ip: Ipv4Addr) -> bool {
        self.active_pcs.iter().any(|(aip, _)| *aip == ip)
    }

    /// Unified list of discovered + saved PCs for 1-tap multi-PC selection.
    fn unified_pcs(&self) -> Vec<PcEntry> {
        let live = self.discovered_pcs.iter().map(|d| (d.ip, d.port, true));
        let saved = self.saved_pcs.iter().map(|s| (s.ip, s.port, false));
        let active = self.active_pcs.iter().map(|&(ip, port)| (ip, port, false));
        let mut out: Vec<PcEntry> = Vec::new();
        for (ip, port, online) in live.chain(saved).chain(active) {
            if !out.iter().any(|p| p.ip == ip) {
                let outdated = self.discovered_pcs.iter().any(|d| d.ip == ip && d.outdated);
                let note = match () {
                    _ if self.asking == Some(ip) => Some(self.tr().pair_asking),
                    _ if outdated => Some(self.tr().pc_badge_outdated),
                    _ => None,
                };
                let saved = self.saved_pcs.iter().any(|pc| pc.ip == ip);
                let (name, known) = (self.pc_name(ip).unwrap_or_default(), self.key_of(ip).is_some());
                out.push(PcEntry { ip, port, name, online, saved, known, note });
            }
        }
        out.truncate(MAX_PC_ROWS);
        out
    }

    fn load(data_dir: PathBuf, os: SystemInfo) -> Self {
        let config_file = data_dir.join(SETTINGS_FILE);
        let mut options = Options::default();
        let mut device_name = String::new();
        let mut active_pcs: Vec<(Ipv4Addr, u16)> = Vec::new();
        let mut saved_pcs: Vec<SavedPc> = Vec::new();
        let mut notifications_asked = false;
        let mut told_version = String::new();

        if let Ok(txt) = std::fs::read_to_string(&config_file) {
            for line in txt.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "lang" => options.lang_pref = LangPref::from_str(v),
                        "theme" => options.theme = ThemeMode::from_str(v),
                        "device_name" => device_name = clean_device_name(v),
                        "addr" => {
                            for part in v.split(',') {
                                if let Some((ip, port)) = parse_ip_port(part) {
                                    if active_pcs.len() < MAX_PC_TARGETS && !active_pcs.iter().any(|(x, _)| *x == ip) {
                                        active_pcs.push((ip, port));
                                    }
                                    if !saved_pcs.iter().any(|x| x.ip == ip) {
                                        saved_pcs.push(SavedPc { ip, port, name: String::new(), key: None });
                                    }
                                }
                            }
                        }
                        "saved_pcs" => {
                            for part in v.split(',') {
                                let mut parts = part.split('|');
                                let Some((ip, port)) = parts.next().and_then(parse_ip_port) else { continue; };
                                let name = clean_device_name(parts.next().unwrap_or(""));
                                let key = parts.next().and_then(key_from_hex);
                                if let Some(pc) = saved_pcs.iter_mut().find(|x| x.ip == ip) {
                                    (pc.name, pc.key) = (name, key);
                                } else if saved_pcs.len() < 6 {
                                    saved_pcs.push(SavedPc { ip, port, name, key });
                                }
                            }
                        }
                        "pin" => options.pin_input = v.to_string(),
                        "sr" => options.stream_cfg.sample_rate = v.parse().unwrap_or(48_000),
                        "uncomp" => options.stream_cfg.uncompressed = v == "1",
                        "fms" => options.stream_cfg.frame_ms = v.parse().unwrap_or(10),
                        "mode" => {
                            // Backward-compatible migration from v0.4.0 presets
                            match v.parse::<i32>().unwrap_or(1) {
                                0 => { options.stream_cfg.sample_rate = 24_000; options.stream_cfg.uncompressed = false; options.stream_cfg.frame_ms = 20; }
                                2 => { options.stream_cfg.sample_rate = 48_000; options.stream_cfg.uncompressed = true; options.stream_cfg.frame_ms = 5; }
                                _ => {}
                            }
                        }
                        "denoise" => options.denoise_level = v.parse::<u8>().unwrap_or(0).min(2),
                        "kb" => options.keyboard_suppress = v == "1",
                        "gain" => options.gain_pct = v.parse().unwrap_or(100).clamp(25, 300),
                        "gate" => options.gate_peak = v.parse().unwrap_or(180).clamp(0, 1500),
                        "dsp" => options.stream_cfg.voice_dsp = v == "1",
                        "dtx" => options.dtx_enabled = v == "1",
                        "autostart" => options.auto_start_on_launch = v == "1",
                        "auto" => options.auto_accept_pc = v == "1",
                        "wakelock" => options.use_wakelock = v == "1",
                        "notify_asked" => notifications_asked = v == "1",
                        "auto_update" => options.auto_update = v == "1",
                        "told_version" => told_version = v.to_string(),
                        _ => {}
                    }
                }
            }
        }
        options.stream_cfg = options.stream_cfg.sanitized();
        // PCs chosen in 0.8 and earlier have no key yet.
        active_pcs.retain(|(ip, _)| saved_pcs.iter().any(|pc| pc.ip == *ip && pc.key.is_some()));
        options.apply();

        let mut anim = MobileMotion {
            last_tick: Instant::now(),
            theme: ThemeFade::new(options.theme.colors(os.dark)),
            page: PageMotion::settled(),
            stage: Exchange::new(LinkState::Idle),
            chip: Exchange::new(LinkState::Idle),
            chip_w: Spring::nav(0.0),
            pcs: ListMotion::new(),
            press: Levels::new(),
            grip: Levels::new(),
            focus: Levels::new(),
            keyboard: Spring::nav(0.0),
            toast: ToastMotion::hidden(),
            meter: LevelMeter::default(),
            pulse_phase: 0.0,
            tab_pill: Spring::nav(0.0),
            mode_pill: Spring::control(0.0),
            lang_pill: Spring::control(0.0),
            sr_pill: Spring::control(0.0),
            buf_pill: Spring::control(0.0),
            denoise_pill: Spring::control(0.0),
            sw_uncomp: Spring::control(0.0),
            sw_kb: Spring::control(0.0),
            sw_dsp: Spring::control(0.0),
            sw_dtx: Spring::control(0.0),
            sw_autostart: Spring::control(0.0),
            sw_autoaccept: Spring::control(0.0),
            sw_wakelock: Spring::control(0.0),
            sw_battery: Spring::control(0.0),
            sw_update: Spring::control(0.0),
            update: Exchange::new(Status::Unknown),
            update_fill: Spring::control(0.0),
            help: [Spring::nav(0.0); HELP_CARDS],
            pairing: Spring::nav(0.0),
        };
        for (control, value) in anim.controls(&options) {
            control.snap(value);
        }

        let ui = Self {
            os_lang: os.lang,
            options,
            os_dark: os.dark,
            device_name,
            default_name: os.device_name,
            edit: None,
            edit_bottom: 0,
            tab: MobileTab::Connect,
            dragging: DragSlider::None,
            held_slider: DragSlider::None,
            pressed: None,
            touch_down_pos: None,
            touch_last_y: 0,
            touch_last_time: Instant::now(),
            touch_scrolling: false,
            scroll_y: 0.0,
            scroll_vel: 0.0,
            max_scroll: 0.0,
            display: Display::UNKNOWN,
            unit: Display::UNKNOWN.density,
            view: UiRect::new(0, 0, 0, 0),
            saved_pcs,
            active_pcs,
            discovered_pcs: Vec::new(),
            prompt: None,
            asking: None,
            start_when_paired: false,
            mic_allowed: false,
            start_when_allowed: false,
            battery_ok: false,
            phone_ips: Vec::with_capacity(4),
            zones: Vec::with_capacity(64),
            vol_rect: UiRect::new(0, 0, 0, 0),
            gate_rect: UiRect::new(0, 0, 0, 0),
            config_file,
            font: os.font,
            did_auto_start: false,
            notifications_asked,
            notifications_allowed: false,
            update: Status::Unknown,
            told_version,
            service_closed: false,
            service_retry: Instant::now(),
            connected_since_ms: 0,
            toast_msg: String::new(),
            offer: None,
            anim,
        };
        ui.share_known_keys();
        ui
    }

    fn save(&self) {
        let active_str: Vec<String> = self.active_pcs.iter().map(|(ip, p)| format!("{ip}:{p}")).collect();
        let hex = |key: Option<Key>| key.iter().flatten().map(|b| format!("{b:02x}")).collect::<String>();
        let saved = |s: &SavedPc| format!("{}:{}|{}|{}", s.ip, s.port, s.name, hex(s.key));
        let saved_str: Vec<String> = self.saved_pcs.iter().map(saved).collect();
        let data = format!(
            "device_name={}\nlang={}\ntheme={}\naddr={}\nsaved_pcs={}\npin={}\nsr={}\nuncomp={}\nfms={}\ndenoise={}\nkb={}\ngain={}\ngate={}\ndsp={}\ndtx={}\nautostart={}\nauto={}\nwakelock={}\nnotify_asked={}\nauto_update={}\ntold_version={}\n",
            self.device_name,
            self.options.lang_pref.as_str(),
            self.options.theme.as_str(),
            active_str.join(","),
            saved_str.join(","),
            self.options.pin_input,
            self.options.stream_cfg.sample_rate,
            if self.options.stream_cfg.uncompressed { 1 } else { 0 },
            self.options.stream_cfg.frame_ms,
            self.options.denoise_level,
            if self.options.keyboard_suppress { 1 } else { 0 },
            self.options.gain_pct,
            self.options.gate_peak,
            if self.options.stream_cfg.voice_dsp { 1 } else { 0 },
            if self.options.dtx_enabled { 1 } else { 0 },
            if self.options.auto_start_on_launch { 1 } else { 0 },
            if self.options.auto_accept_pc { 1 } else { 0 },
            if self.options.use_wakelock { 1 } else { 0 },
            self.notifications_asked as u8,
            self.options.auto_update as u8,
            self.told_version
        );
        let _ = std::fs::write(&self.config_file, data);
    }

    fn step_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.anim.last_tick).as_secs_f32().clamp(0.002, 0.033);
        self.anim.last_tick = now;

        let state = link_state();
        let streaming = state != LinkState::Idle;
        let pcs: Vec<(Ipv4Addr, bool)> = self.unified_pcs().iter().map(|p| (p.ip, self.is_pc_active(p.ip))).collect();
        let held = if self.held_slider != DragSlider::None { self.held_slider } else { self.dragging };
        let held = (held != DragSlider::None).then_some(held);
        let edit = self.edit.as_ref();

        let a = &mut self.anim;
        a.sw_battery.set_target(self.battery_ok as u8 as f32);
        a.keyboard.set_target(edit.map_or(0, |e| e.keyboard_px) as f32);
        let mut moving = a.theme.step(dt);
        moving |= a.page.step(dt);
        moving |= a.stage.step(if state == LinkState::Quiet { LinkState::Live } else { state }, dt);
        moving |= a.chip.step(state, dt);
        moving |= a.pcs.step(pcs.into_iter(), dt);
        moving |= a.press.step(self.pressed, dt);
        moving |= a.grip.step(held, dt);
        moving |= a.focus.step(edit.map(|e| e.field), dt);
        moving |= a.toast.step(dt);
        if a.toast.position() == 0.0 {
            self.offer = None;
        }
        for spring in [
            &mut a.chip_w,
            &mut a.keyboard,
            &mut a.tab_pill,
            &mut a.mode_pill,
            &mut a.lang_pill,
            &mut a.sr_pill,
            &mut a.buf_pill,
            &mut a.denoise_pill,
            &mut a.sw_uncomp,
            &mut a.sw_kb,
            &mut a.sw_dsp,
            &mut a.sw_dtx,
            &mut a.sw_autostart,
            &mut a.sw_autoaccept,
            &mut a.sw_wakelock,
            &mut a.sw_battery,
            &mut a.pairing,
            &mut a.sw_update,
            &mut a.update_fill,
        ] {
            moving |= spring.step(dt);
        }
        for help in &mut a.help {
            moving |= help.step(dt);
        }
        moving |= a.update.step(self.update.phase(), dt);
        if self.update.is_filling() {
            a.update_fill.set_target(self.update.progress());
        } else if a.update.amount(Status::is_filling) == 0.0 {
            a.update_fill.snap(0.0);
        }

        // Smooth inertial scroll momentum decay
        if !self.touch_scrolling && self.scroll_vel.abs() > 8.0 {
            self.scroll_y = (self.scroll_y + self.scroll_vel * dt).clamp(0.0, self.max_scroll);
            self.scroll_vel *= (-SCROLL_DECAY * dt).exp();
            if self.scroll_y <= 0.0 || self.scroll_y >= self.max_scroll {
                self.scroll_vel = 0.0;
            }
            moving = true;
        } else if !self.touch_scrolling {
            self.scroll_vel = 0.0;
            if self.scroll_y > self.max_scroll {
                let (ns, sm) = approach(self.scroll_y, self.max_scroll, 18.0, dt);
                self.scroll_y = ns;
                moving |= sm;
            }
        }

        let (_, _, _, _, _, peak, _) = read_telemetry_internal();
        let loud = streaming && state != LinkState::Muted;
        let level = if loud { (peak.min(1000) as f32 / 1000.0).powf(0.68) } else { 0.0 };
        moving |= self.anim.meter.step(level, dt);
        if streaming {
            self.anim.pulse_phase = (self.anim.pulse_phase + dt * PULSE_RATE) % core::f32::consts::TAU;
            moving = true;
        }
        moving
    }
}
