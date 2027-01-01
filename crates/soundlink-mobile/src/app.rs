//! The app without Android: state, layout and drawing.
//!
//! `android` holds the bindings, the event loop and everything that asks the system. This part also builds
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
    last_win_w: i32,
    last_content_y0: i32,
    last_bbar_y0: i32,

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
        let edit = TextEdit { field, text, caret, keyboard_px: 0, keyboard_seen: false, since: Instant::now() };
        *TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()) = Some(edit.clone());
        self.edit = Some(edit);
        run_on_main(MainTask::BeginEdit);
    }

    /// Copies the text the keyboard produced. Returns whether anything visible changed.
    fn sync_edit(&mut self) -> bool {
        let Some(edit) = self.edit.as_mut() else { return false; };
        let Some(latest) = TEXT_EDIT.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return false; };
        let closed = latest.keyboard_seen && latest.keyboard_px == 0;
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
                out.push(PcEntry { ip, port, name: self.pc_name(ip).unwrap_or_default(), online, saved, note });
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
            last_win_w: 1080,
            last_content_y0: 260,
            last_bbar_y0: 2000,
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
            self.scroll_vel *= (-7.5 * dt).exp();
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

// ============================================================================
// Rendering: one Painter, one logical grid for every tab
// ============================================================================

// Logical layout grid in dp for a 360 dp wide screen, shared by every tab.
const CARD_L: i32 = 16;
const CARD_R: i32 = 360 - CARD_L;
const COL_L: i32 = CARD_L + space::CARD_PAD;
const COL_R: i32 = CARD_R - space::CARD_PAD;
/// Second column: labels next to a row icon.
const COL_2: i32 = COL_L + 30;
const ROW_H: i32 = 48;
const SEG_W: i32 = 168;
/// A single button in the control column.
const BUTTON_W: i32 = 112;
const SLIDER_KNOB_R: i32 = 9;
/// Line height of the descriptions below the rows.
const HELP_LINE: i32 = 17;
/// Rows of the computer list. The last one takes an address, the others are computers.
const PC_H: i32 = 52;
const PC_PITCH: i32 = PC_H + space::CONTROL_GAP;
const MAX_PC_ROWS: usize = 6;

const FS_TITLE: i32 = 20;
const FS_H2: i32 = 15;
const FS_BODY: i32 = 14;
const FS_SUB: i32 = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

struct Painter<'a, 'b> {
    cv: &'a mut FrameCanvas<'b>,
    ui: &'a mut AppUiModel,
    tr: &'static Strings,
    th: ThemeColors,
    /// Device pixel position of the logical origin. Moves with scrolling, tab entrance and growing lists.
    ox: i32,
    oy: i32,
}

impl Painter<'_, '_> {
    fn unit(&self) -> f32 {
        self.cv.width as f32 / 360.0
    }

    fn dp(&self, v: i32) -> i32 {
        (v * self.cv.width + 180) / 360
    }

    fn rc(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> UiRect {
        UiRect::new(self.dp(x0), self.dp(y0), self.dp(x1), self.dp(y1)).offset(self.ox, self.oy)
    }

    fn zone(&mut self, rc: UiRect, act: TouchAction) {
        let rc = UiRect::new(rc.x0, rc.y0.max(self.cv.clip_y0), rc.x1, rc.y1.min(self.cv.clip_y1));
        if rc.y1 > rc.y0 {
            self.ui.zones.push((rc, act));
        }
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
        self.cv.draw_icon(x as f32 + half, y as f32 + half, size as f32, icon, color);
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

    /// Card with its title in a 28 dp band. `extra` is additional height in pixels for a growing list.
    fn card(&mut self, y0: i32, y1: i32, extra: i32, title: &str) {
        let mut rc = self.rc(CARD_L, y0, CARD_R, y1);
        rc.y1 += extra;
        self.fill(rc, self.th.surface, self.th.border, radius::LG);
        #[cfg(test)]
        seen::card(rc);
        if !title.is_empty() {
            let rc = self.rc(COL_L, y0 + 12, COL_R, y0 + 40);
            self.text(rc, title, FS_H2, true, self.th.text_primary, Align::Left);
        }
    }

    /// Card with a help button after its title. The button unfolds the description of every topic below
    /// its row. Returns how far they are unfolded.
    fn help_card(&mut self, y0: i32, y1: i32, title: &str, card: HelpCard, topics: &[Topic]) -> f32 {
        let t = self.ui.anim.help[card as usize].value.clamp(0.0, 1.0);
        let extra = topics.iter().map(|topic| self.about_height(topic, t)).sum();
        self.card(y0, y1, extra, title);
        let act = TouchAction::ToggleHelp(card);
        let x = self.text_width(title, FS_H2, true) + self.dp(2);
        let rc = self.rc(COL_L, y0 + 12, COL_L + 28, y0 + 40).offset(x, 0);
        let color = self.th.text_tertiary.lerp(self.th.text_primary, self.ui.anim.press.get(act)).lerp(self.th.accent, t);
        self.icon(rc, icon_size::BUTTON, Icon::Help, color);
        let reach = self.dp(8);
        self.zone(UiRect::new(rc.x0 - reach, rc.y0 - reach, rc.x1 + reach, rc.y1 + self.dp(4)), act);
        t
    }

    fn about_height(&self, topic: &Topic, t: f32) -> i32 {
        let lines = topic.about.lines().count() as i32;
        if lines == 0 { 0 } else { (self.dp(lines * HELP_LINE + 6) as f32 * t).round() as i32 }
    }

    /// Unfolds the description of the row that ends at `y` and moves everything after it down.
    fn about(&mut self, y: i32, topic: &Topic, t: f32) {
        let height = self.about_height(topic, t);
        if height == 0 {
            return;
        }
        let mut rc = self.rc(COL_2, y - 4, COL_R, y - 4);
        rc.y1 = rc.y0 + self.dp(4) + height;
        let clip = (self.cv.clip_y0, self.cv.clip_y1);
        self.cv.set_clip_y(rc.y0.clamp(clip.0, clip.1), rc.y1.clamp(clip.0, clip.1));
        self.group(rc, self.th.surface, t, |p| {
            for (i, line) in topic.about.lines().enumerate() {
                let y = rc.y0 + p.dp(i as i32 * HELP_LINE);
                let rc = UiRect::new(rc.x0, y, rc.x1, y + p.dp(HELP_LINE));
                p.text(rc, line, FS_SUB, false, p.th.text_secondary, Align::Left);
            }
        });
        self.cv.set_clip_y(clip.0, clip.1);
        self.oy += height;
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
        self.zone(rc, act);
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

    /// Installed version and what is known about newer ones, with the button that looks for them.
    fn update_row(&mut self, y: i32) {
        let (tr, th, stage) = (self.tr, self.th, self.ui.anim.update);
        self.row(y, true, Topic { icon: Icon::Download, label: "", about: "" }, 1.0, BUTTON_W, None);
        let right = COL_R - BUTTON_W - 6;
        let rc = self.rc(COL_2, y + 5, right, y + 26);
        self.text(rc, &Named(tr.version, Version::current()).to_string(), FS_BODY, true, th.text_primary, Align::Left);
        let (shown, opacity) = stage.content(|s| s);
        let rc = self.rc(COL_2, y + 25, right, y + 43);
        self.group(rc, th.surface, opacity, |p| {
            p.text(rc, &shown.line(tr).to_string(), FS_SUB, false, shown.color(&th), Align::Left);
        });
        let rc = self.rc(COL_R - BUTTON_W, y + 7, COL_R, y + ROW_H - 7);
        self.update_button(rc);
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
            let w = ((inner.x1 - inner.x0) as f32 * fill).round().max(self.dp(8) as f32) as i32;
            let (color, border) = (look.fill.lerp(th.accent_soft, filling), look.fill.lerp(th.accent_border, filling));
            // Not recorded for the layout tests, because it passes below the label as it grows.
            let rad = self.dp(radius::XS) as f32;
            self.cv.fill_round_card_alpha(UiRect { x1: inner.x0 + w, ..inner }, color, border, rad, 1.0);
            if fill > 0.5 {
                backdrop = color;
            }
        }
        let (phase, opacity) = stage.content(|s| s);
        let shown = if phase == self.ui.update.phase() { self.ui.update } else { phase };
        self.group(inner.inset(self.dp(1)), backdrop, opacity, |p| {
            p.icon_label(rc, Some(shown.icon()), &shown.label(p.tr).to_string(), FS_SUB, look.ink);
        });
        self.zone(rc, act);
    }

    /// Row of a settings list: divider, icon in the first column, label in the second. The whole row is
    /// one touch target when it has an action. `on` runs from 0 to 1 together with the control, whose
    /// width in dp is `control_w`.
    fn row(&mut self, y: i32, first: bool, topic: Topic, on: f32, control_w: i32, act: Option<TouchAction>) {
        let press = act.map_or(0.0, |a| self.ui.anim.press.get(a));
        if press > 0.01 {
            let rc = self.rc(CARD_L + 6, y + 2, CARD_R - 6, y + ROW_H - 2);
            let color = self.th.surface.lerp(self.th.subtle, press);
            self.fill(rc, color, color, radius::SM);
        }
        if !first {
            let line = self.rc(COL_L, y, COL_R, y);
            self.cv.fill_rect(UiRect { y1: line.y0 + 2, ..line }, self.th.divider);
        }
        let rc = self.rc(COL_L, y, COL_L + icon_size::ROW, y + ROW_H);
        self.icon(rc, icon_size::ROW, topic.icon, self.th.text_secondary.lerp(self.th.accent, on));
        let rc = self.rc(COL_2, y, COL_R - control_w - 6, y + ROW_H);
        self.text(rc, topic.label, FS_BODY, true, self.th.text_primary, Align::Left);
        if let Some(act) = act {
            let rc = self.rc(CARD_L, y, CARD_R, y + ROW_H);
            self.zone(rc, act);
        }
    }

    fn toggle_row(&mut self, y: i32, first: bool, topic: Topic, pos: f32, act: TouchAction) {
        self.row(y, first, topic, pos, 48, Some(act));
        let rc = self.rc(COL_R - 48, y + 11, COL_R, y + ROW_H - 11);
        #[cfg(test)]
        seen::shape(rc);
        components::toggle(self.cv, rc, pos, 0.0, &self.th);
    }

    /// Exclusive choice filling the control column of the row at `y`.
    fn segmented(&mut self, y: i32, pill: f32, items: [(&str, TouchAction); 3]) {
        let rc = self.rc(COL_R - SEG_W, y + 7, COL_R, y + ROW_H - 7);
        self.fill(rc, self.th.well, self.th.border, radius::SM);
        let pad = self.dp(3);
        let item_w = (rc.w() - pad * 2) / 3;
        let item = |x: i32| UiRect::new(rc.x0 + pad + x, rc.y0 + pad, rc.x0 + pad + x + item_w, rc.y1 - pad);
        let glide = (pill.clamp(0.0, 2.0) * item_w as f32).round() as i32;
        self.fill(item(glide), self.th.accent_soft, self.th.accent_border, radius::XS);
        for (i, (label, act)) in items.into_iter().enumerate() {
            let rc = item(i as i32 * item_w);
            let strong = selection(pill, i).max(self.ui.anim.press.get(act));
            let color = self.th.text_secondary.lerp(self.th.text_primary, strong);
            self.text(rc, label, FS_SUB, false, color, Align::Center);
            self.zone(rc, act);
        }
    }

    /// Row with its value at the right edge and a full-width slider below. Takes `ROW_H + 28` dp.
    fn slider_row(&mut self, y: i32, first: bool, topic: Topic, value: &str, on: f32, frac: f32, which: DragSlider) -> UiRect {
        self.row(y, first, topic, on, 56, None);
        let rc = self.rc(COL_R - 56, y, COL_R, y + ROW_H);
        self.text(rc, value, FS_BODY, true, self.th.text_tertiary.lerp(self.th.accent_text, on), Align::Right);
        let travel = self.rc(COL_L + SLIDER_KNOB_R, y + 38, COL_R - SLIDER_KNOB_R, y + 70);
        let knob_r = self.dp(SLIDER_KNOB_R) as f32;
        #[cfg(test)]
        {
            let (mid, r) = ((travel.y0 + travel.y1) / 2, knob_r as i32);
            seen::shape(UiRect::new(travel.x0 - r, mid - r, travel.x1 + r, mid + r));
        }
        components::slider(self.cv, travel, frac, knob_r, self.ui.anim.grip.get(which), &self.th);
        let rc = self.rc(COL_L, y + 38, COL_R, y + 70);
        self.zone(rc, TouchAction::Drag(which));
        travel
    }

    fn field(&mut self, rc: UiRect, field: Field, value: &str, placeholder: &str, size: i32) {
        let inner = UiRect::new(rc.x0 + self.dp(12), rc.y0, rc.x1 - self.dp(10), rc.y1);
        self.field_in(rc, inner, field, value, placeholder, size);
    }

    /// Text field that opens the system keyboard, with its text in `inner`. Long text moves left so that
    /// the caret stays visible.
    fn field_in(&mut self, rc: UiRect, inner: UiRect, field: Field, value: &str, placeholder: &str, size: i32) {
        let th = self.th;
        self.fill(rc, th.well, th.border.lerp(th.accent, self.ui.anim.focus.get(field)), radius::SM);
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
                let (mid, half) = ((rc.y0 + rc.y1) / 2, self.dp(8));
                let x = inner.x0 + x;
                self.cv.fill_rect(UiRect::new(x, mid - half, x + caret_w, mid + half), th.accent);
            }
        }
        if shown.is_empty() {
            self.text(inner, placeholder, size, false, th.text_tertiary, Align::Left);
        } else {
            self.text(inner, &shown, size, false, th.text_primary, Align::Left);
        }
        self.zone(rc, TouchAction::BeginEdit(field));
    }
}

impl AppUiModel {
    fn draw(&mut self, cv: &mut FrameCanvas<'_>) {
        let (th, tr) = (self.active_colors(), self.tr());
        cv.clear(th.canvas);
        self.zones.clear();
        Painter { cv, ui: self, tr, th, ox: 0, oy: 0 }.frame();
    }
}

impl Painter<'_, '_> {
    fn frame(&mut self) {
        const TOP_INSET: i32 = 44;
        const NAV_H: i32 = 66;
        let (w, h) = (self.cv.width, self.cv.height);
        let content_y0 = self.dp(TOP_INSET + 56);
        let bbar_y0 = h - self.dp(20 + NAV_H);
        let view_y1 = bbar_y0.min(h - self.ui.anim.keyboard.value.round() as i32);
        (self.ui.last_win_w, self.ui.last_content_y0, self.ui.last_bbar_y0) = (w, content_y0, bbar_y0);

        self.oy = self.dp(TOP_INSET);
        self.header(content_y0);

        if self.ui.edit.is_some() && self.ui.anim.keyboard.is_moving() {
            // The rising keyboard pushes the edited field up with it.
            let hidden = self.ui.edit_bottom + self.dp(space::CARD_PAD) - view_y1;
            self.ui.scroll_y += hidden.max(0) as f32;
        }
        let page = self.ui.anim.page;
        let start_y = content_y0 + self.dp(14) - self.ui.scroll_y.round() as i32;
        self.cv.set_clip_y(content_y0, bbar_y0);
        self.ox = (page.shift() * self.unit()).round() as i32;
        self.oy = start_y;
        let mut end = 0;
        self.group(UiRect::new(0, content_y0, w, bbar_y0), self.th.canvas, page.opacity(), |p| {
            end = match p.ui.tab {
                MobileTab::Connect => p.connect_tab(),
                MobileTab::Audio => p.audio_tab(),
                MobileTab::Settings => p.settings_tab(),
            };
        });
        let content_h = self.oy + self.dp(end + 14) - start_y;
        self.ui.max_scroll = (content_h - (view_y1 - content_y0 - self.dp(14))).max(0) as f32;

        self.cv.set_clip_y(0, h);
        (self.ox, self.oy) = (0, view_y1);
        self.toast();
        self.oy = bbar_y0;
        self.bottom_bar();
    }

    fn header(&mut self, bottom: i32) {
        let (th, tr, w) = (self.th, self.tr, self.cv.width);
        self.cv.fill_rect(UiRect::new(0, 0, w, bottom), th.chrome);
        self.cv.fill_rect(UiRect::new(0, bottom - 2, w, bottom), th.border);
        let badge = self.rc(CARD_L, 10, CARD_L + 36, 46);
        #[cfg(test)]
        seen::shape(badge);
        self.cv.draw_brand_badge(badge);
        let rc = self.rc(CARD_L + 46, 10, CARD_R - 100, 46);
        self.text(rc, "Soundlink", FS_TITLE, true, th.text_primary, Align::Left);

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
        let mut pill = self.rc(CARD_R, 14, CARD_R, 42);
        pill.x0 -= dot_w + gap + text_w + self.dp(24);
        self.fill(pill, look.fill, look.border, radius::FULL);
        let x = pill.x0 + self.dp(12);
        let r = dot_w as f32 * 0.5;
        #[cfg(test)]
        seen::icon(UiRect::new(x, pill.y0, x + dot_w, pill.y1), dot_w);
        self.cv.fill_circle_alpha(x as f32 + r, (pill.y0 + pill.y1) as f32 * 0.5, r, look.ink, 1.0);
        let rc = UiRect::new(x + dot_w + gap, pill.y0 + self.dp(4), pill.x1 - self.dp(10), pill.y1 - self.dp(4));
        let opacity = opacity.min(self.ui.anim.page.chrome_opacity());
        self.group(rc, look.fill, opacity, |p| {
            // Cut at the edge of the pill while its width catches up.
            let px = p.dp(FS_SUB) as u16;
            p.cv.draw_text_vcenter_left(&mut p.ui.font, rc, label, px, true, th.text_primary);
        });
    }

    /// Slides out from behind the bottom bar or the keyboard, whichever is higher.
    fn toast(&mut self) {
        let t = self.ui.anim.toast.position();
        if t <= 0.0 {
            return;
        }
        let slide = ((1.0 - t) * self.dp(48) as f32).round() as i32;
        let rc = self.rc(CARD_L, -46, CARD_R, -10).offset(0, slide);
        #[cfg(test)]
        seen::layer();
        self.fill(rc, self.th.accent_soft, self.th.accent_border, radius::SM);
        let msg = self.ui.toast_msg.clone();
        let (icon, label) = match self.ui.offer {
            None => return self.text(rc, &msg, FS_SUB, true, self.th.text_primary, Align::Center),
            Some(Offer::AppSettings) => (Icon::Sliders, self.tr.tab_settings),
            Some(_) => (Icon::Undo, self.tr.btn_undo),
        };
        let act = TouchAction::TakeOffer;
        let w = self.text_width(label, FS_SUB, true) + self.dp(icon_size::BUTTON + 6 + 20);
        let (edge, pad) = (self.dp(4), self.dp(space::CARD_PAD));
        let button = UiRect::new(rc.x1 - edge - w, rc.y0 + edge, rc.x1 - edge, rc.y1 - edge);
        let text = UiRect::new(rc.x0 + pad, rc.y0, button.x0 - self.dp(8), rc.y1);
        self.text(text, &msg, FS_SUB, true, self.th.text_primary, Align::Left);
        self.button(button, self.look(Tone::Neutral, act), 1.0, icon, label, FS_SUB, act);
        // Fingers need more room than the button has.
        let reach = self.dp(10);
        self.zone(UiRect::new(button.x0 - reach, rc.y0 - reach, rc.x1, rc.y1 + reach), act);
    }

    fn bottom_bar(&mut self) {
        let (th, w, h, y0) = (self.th, self.cv.width, self.cv.height, self.oy);
        self.cv.fill_rect(UiRect::new(0, y0, w, h), th.chrome);
        self.cv.fill_rect(UiRect::new(0, y0, w, y0 + 2), th.border);
        // The outer slots end at the card edges.
        let gap = self.dp(space::CONTROL_GAP);
        let col_w = (self.dp(CARD_R) - self.dp(CARD_L) + gap) / 3;
        let slot = |x: i32, dp: &Self| UiRect::new(dp.dp(CARD_L) + x, y0 + dp.dp(8), dp.dp(CARD_L) + x + col_w - gap, y0 + dp.dp(58));
        let pill = self.ui.anim.tab_pill.value;
        let rc = slot((pill * col_w as f32).round() as i32, self);
        self.fill(rc, th.accent_soft, th.accent_border, radius::LG);
        let tabs = [
            (MobileTab::Connect, self.tr.tab_connect, Icon::Mic),
            (MobileTab::Audio, self.tr.tab_audio, Icon::WaveFilter),
            (MobileTab::Settings, self.tr.tab_settings, Icon::Sliders),
        ];
        let relabel = self.ui.anim.page.chrome_opacity();
        for (i, (tab, label, icon)) in tabs.into_iter().enumerate() {
            let rc = slot(i as i32 * col_w, self);
            let near = selection(pill, i);
            let act = TouchAction::Tab(tab);
            let color = th.text_secondary.lerp(th.text_primary, near.max(self.ui.anim.press.get(act)));
            let mid = rc.y0 + self.dp(29);
            self.icon(UiRect::new(rc.x0, rc.y0 + self.dp(4), rc.x1, mid), icon_size::ENTRY, icon, color);
            // A new version waits in the settings.
            let waiting = self.ui.anim.update.amount(|s| s.ready().is_some());
            if tab == MobileTab::Settings && waiting > 0.0 {
                let (x, y) = ((rc.x0 + rc.x1) / 2 + self.dp(13), rc.y0 + self.dp(9));
                self.cv.fill_circle_alpha(x as f32, y as f32, 3.0 * self.unit(), th.accent, waiting);
            }
            let label_rc = UiRect::new(rc.x0 + self.dp(4), mid, rc.x1 - self.dp(4), rc.y1 - self.dp(4));
            self.group(label_rc, th.chrome.lerp(th.accent_soft, near), relabel, |p| {
                p.text(label_rc, label, FS_SUB, true, color, Align::Center);
            });
            self.zone(rc, act);
        }
    }

    /// Draws the tab from logical y 0 and returns where it ends.
    fn connect_tab(&mut self) -> i32 {
        let (tr, th) = (self.tr, self.th);
        self.pairing_card();
        self.microphone_card();

        let list = 248 + space::CARD_GAP;
        let field_y = list + 48;
        let rows = self.ui.anim.pcs.len();
        let hint = (1.0 - rows).clamp(0.0, 1.0);
        let extra = ((rows * PC_PITCH as f32 + hint * 32.0) * self.unit()).round() as i32;
        let end = field_y + PC_H + space::CARD_PAD;
        self.card(list, end, extra, tr.mob_target_pc);

        // "N connected" belongs to the microphone state, so it comes and goes with it.
        let active = self.ui.active_pcs.len();
        let (count, opacity) = self.ui.anim.stage.content(|s| if s.is_linked() { active } else { 0 });
        if count > 0 {
            let rc = self.rc(COL_R - 64, list + 15, COL_R, list + 37);
            self.group(rc, th.surface, opacity, |p| {
                p.fill(rc, th.live_soft, th.live_border, radius::FULL);
                p.text(rc, &format!("{count} {}", tr.mob_targets_active), FS_SUB, true, th.live_text, Align::Center);
            });
        }
        let rc = self.rc(COL_L, list + 44, COL_R, list + 72);
        self.group(rc, th.surface, hint, |p| p.text(rc, tr.mob_listening_pc, FS_SUB, false, th.text_secondary, Align::Left));

        let clip = (self.cv.clip_y0, self.cv.clip_y1);
        let bottom = self.rc(0, field_y - 8, 0, field_y - 8).y0 + extra;
        self.cv.set_clip_y(clip.0, bottom.clamp(clip.0, clip.1));
        for (i, pc) in self.ui.unified_pcs().into_iter().enumerate() {
            let (row, opacity, on) = self.ui.anim.pcs.row(pc.ip).unwrap_or((i as f32, 0.0, 0.0));
            let top = self.oy;
            self.oy += (row * PC_PITCH as f32 * self.unit()).round() as i32;
            let rc = self.rc(COL_L, field_y, COL_R, field_y + PC_H);
            self.group(rc, th.surface, opacity, |p| p.pc_row(field_y, &pc, on));
            self.oy = top;
        }
        self.cv.set_clip_y(clip.0, clip.1);

        self.oy += extra;
        let rc = self.rc(COL_L, field_y, COL_R, field_y + PC_H);
        let inner = self.rc(COL_L + 42, field_y, COL_R - 48, field_y + PC_H);
        self.field_in(rc, inner, Field::Address, "", tr.mob_ip_placeholder, FS_BODY);
        self.pc_icon(field_y, th.text_tertiary);
        let focus = self.ui.anim.focus.get(Field::Address);
        let (done, opacity) = swap(focus);
        let act = if done { TouchAction::EndEdit } else { TouchAction::BeginEdit(Field::Address) };
        let look = self.mix(Tone::Neutral, Tone::Primary, focus, act);
        let rc = self.pc_control(field_y);
        self.button(rc, look, opacity, if done { Icon::Check } else { Icon::Plus }, "", FS_BODY, act);

        // This device
        let y = end + space::CARD_GAP;
        self.card(y, y + 100, 0, tr.mob_this_phone_ip);
        let ips: Vec<_> = self.ui.phone_ips.iter().take(2).copied().collect();
        if ips.is_empty() {
            let rc = self.rc(COL_L, y + 48, COL_R, y + 84);
            self.text(rc, tr.mob_no_network, FS_BODY, false, th.text_secondary, Align::Left);
        }
        for (i, (kind, ip)) in ips.iter().enumerate() {
            let (x0, x1) = match (ips.len(), i) {
                (1, _) => (COL_L, COL_R),
                (_, 0) => (COL_L, 176),
                _ => (184, COL_R),
            };
            let rc = self.rc(x0, y + 48, x1, y + 84);
            self.fill(rc, th.well, th.border, radius::SM);
            let rc = self.rc(x0 + 9, y + 48, x0 + 27, y + 84);
            self.icon(rc, icon_size::BUTTON, transport_icon(kind), th.accent);
            let rc = self.rc(x0 + 32, y + 48, x1 - 6, y + 84);
            self.text(rc, &ip.to_string(), FS_SUB, true, th.text_primary, Align::Left);
        }
        y + 100
    }

    /// Asks whether a new PC may connect. Moves everything below it down as it unfolds.
    fn pairing_card(&mut self) {
        const H: i32 = 190;
        let t = self.ui.anim.pairing.value.clamp(0.0, 1.0);
        let Some(prompt) = self.ui.prompt.clone().filter(|_| t > 0.0) else { return };
        let (tr, th) = (self.tr, self.th);
        let height = (self.dp(H + space::CARD_GAP) as f32 * t).round() as i32;
        let clip = (self.cv.clip_y0, self.cv.clip_y1);
        self.cv.set_clip_y(clip.0, (self.oy + height).clamp(clip.0, clip.1));
        self.group(self.rc(0, 0, 360, H), th.canvas, t, |p| {
            p.card(0, H, 0, tr.pair_title);
            let rc = p.rc(COL_L, 48, COL_R, 48 + PC_H);
            p.fill(rc, th.accent_soft, th.accent_border, radius::SM);
            p.pc_icon(48, th.accent);
            let code = code_text(prompt.code);
            let code_w = p.text_width(&code, FS_TITLE, true);
            let rc = UiRect::new(rc.x1 - p.dp(12) - code_w, rc.y0, rc.x1 - p.dp(12), rc.y1);
            p.text(rc, &code, FS_TITLE, true, th.accent_text, Align::Right);
            let name_x1 = rc.x0 - p.dp(12);
            let ip = prompt.ip.to_string();
            let name = if prompt.name.is_empty() { &ip } else { &prompt.name };
            let rc = UiRect { x1: name_x1, ..p.rc(COL_L + 42, 54, COL_R, 76) };
            p.text(rc, name, FS_BODY, true, th.text_primary, Align::Left);
            let rc = p.rc(COL_L + 42, 76, COL_L + 56, 94);
            p.icon(rc, icon_size::SUB, transport_icon(transport_kind(prompt.ip).unwrap_or("Wi-Fi")), th.accent_text);
            let rc = UiRect { x1: name_x1, ..p.rc(COL_L + 61, 76, COL_R, 94) };
            p.text(rc, &ip, FS_SUB, false, th.accent_text, Align::Left);
            let rc = p.rc(COL_L, 106, COL_R, 124);
            p.text(rc, tr.pair_hint, FS_SUB, false, th.text_secondary, Align::Left);

            let deny = TouchAction::AnswerPairing(false);
            let (rc, look) = (p.rc(COL_L, 134, 176, 174), p.look(Tone::Neutral, deny));
            p.button(rc, look, 1.0, Icon::Close, tr.pair_deny, FS_BODY, deny);
            let allow = TouchAction::AnswerPairing(true);
            let (rc, look) = (p.rc(184, 134, COL_R, 174), p.look(Tone::Primary, allow));
            p.button(rc, look, 1.0, Icon::Check, tr.pair_allow, FS_BODY, allow);
        });
        self.cv.set_clip_y(clip.0, clip.1);
        self.oy += height;
    }

    /// Microphone button, status, level and controls. All of it follows `anim.stage`.
    fn microphone_card(&mut self) {
        let (tr, th) = (self.tr, self.th);
        let stage = self.ui.anim.stage;
        self.card(0, 248, 0, "");

        // At full level the outer halo reaches 56 dp, which keeps the card padding clear.
        let center = self.rc(0, 72, 360, 72);
        let (cx, cy) = (center.x0 as f32 + center.w() as f32 * 0.5, center.y0 as f32);
        let unit = self.unit();
        let running = stage.amount(|s| s != LinkState::Idle);
        let breath = running * (0.5 + 0.5 * self.ui.anim.pulse_phase.sin());
        let swell = breath * 4.0 + self.ui.anim.meter.level * 8.0;
        let scale = 1.0 - 0.08 * self.ui.anim.press.get(TouchAction::ToggleStream);
        let r = 34.0 * scale;
        let fill = stage.blend(|s| s.colors(&th).fill);
        self.cv.fill_circle_alpha(cx, cy, (r + 10.0 + swell) * unit, stage.blend(|s| s.colors(&th).glow), 1.0);
        self.cv.fill_circle_alpha(cx, cy, (r + 5.0 + swell * 0.5) * unit, stage.blend(|s| s.colors(&th).soft), 1.0);
        self.cv.fill_circle_alpha(cx, cy, r * unit, fill, 1.0);
        let (icon, opacity) = stage.content(|s| match s {
            LinkState::Idle => Icon::Mic,
            LinkState::Muted => Icon::MicMuted,
            _ => Icon::Stop,
        });
        #[cfg(test)]
        seen::shape(self.rc(180 - 56, 72 - 56, 180 + 56, 72 + 56));
        let half = (r * unit * 0.66) as i32;
        let icon_rc = UiRect::new(cx as i32 - half, cy as i32 - half, cx as i32 + half, cy as i32 + half);
        self.group(icon_rc, fill, opacity, |p| {
            p.cv.draw_icon(cx, cy, 34.0 * scale * unit, icon, stage.blend(|s| s.colors(&th).on));
        });
        let orb = self.rc(180 - 44, 72 - 44, 180 + 44, 72 + 44);
        self.zone(orb, TouchAction::ToggleStream);

        let link = match self.ui.active_pcs.as_slice() {
            [(ip, _)] => self.ui.pc_name(*ip).unwrap_or_else(|| ip.to_string()),
            many => format!("{} {}", many.len(), tr.mob_targets_active),
        };
        let (_, _, _, _, delay_tenths, ..) = read_telemetry_internal();
        let (status, opacity) = stage.content(|s| match s {
            LinkState::Idle => tr.mob_tap_start.to_string(),
            LinkState::Muted => tr.mob_mic_muted.to_string(),
            LinkState::Connecting => link.clone(),
            _ if delay_tenths > 0 => format!("{link} | {} {} ms", tr.delay, delay_tenths.div_ceil(10)),
            _ => link.clone(),
        });
        let rc = self.rc(COL_L, 132, COL_R, 154);
        let color = stage.blend(|s| s.colors(&th).text);
        self.group(rc, th.surface, opacity, |p| p.text(rc, &status, FS_BODY, true, color, Align::Center));

        let rc = self.rc(COL_L, 162, COL_R, 182);
        #[cfg(test)]
        seen::shape(rc);
        components::level_meter(self.cv, rc, 30, &self.ui.anim.meter, unit, &th);

        let act = TouchAction::ToggleStream;
        let look = self.mix(Tone::Primary, Tone::Danger, running, act);
        let ((icon, label), opacity) = stage.content(|s| match s {
            LinkState::Idle => (Icon::Mic, tr.mob_start_mic),
            _ => (Icon::Stop, tr.mob_stop_mic),
        });
        let rc = self.rc(COL_L, 192, 176, 232);
        self.button(rc, look, opacity, icon, label, FS_BODY, act);

        let cfg = self.ui.options.stream_cfg;
        let ((icon, label, act), opacity) = stage.content(|s| match s {
            LinkState::Idle => {
                let format = format!("{} kHz | {} ms", cfg.sample_rate / 1000, cfg.frame_ms);
                (Icon::Sliders, format, TouchAction::Tab(MobileTab::Audio))
            }
            LinkState::Muted => (Icon::Mic, tr.btn_unmute.to_string(), TouchAction::ToggleMute),
            _ => (Icon::MicMuted, tr.btn_mute.to_string(), TouchAction::ToggleMute),
        });
        let look = self.mix(Tone::Neutral, Tone::Warn, stage.amount(|s| s == LinkState::Muted), act);
        let rc = self.rc(184, 192, COL_R, 232);
        self.button(rc, look, opacity, icon, &label, FS_SUB, act);
    }

    fn pc_icon(&mut self, y: i32, color: Rgb) {
        let rc = self.rc(COL_L + 10, y, COL_L + 32, y + PC_H);
        self.icon(rc, icon_size::ENTRY, Icon::Monitor, color);
    }

    /// Where every row of the computer list has its button.
    fn pc_control(&self, y: i32) -> UiRect {
        self.rc(COL_R - 40, y + 10, COL_R - 8, y + PC_H - 10)
    }

    /// Entry of the computer list. `on` runs to 1 as the computer is chosen: blue while idle, green on air.
    fn pc_row(&mut self, y: i32, pc: &PcEntry, on: f32) {
        let th = self.th;
        let act = TouchAction::TogglePcTarget(pc.ip, pc.port);
        let press = self.ui.anim.press.get(act);
        let stage = self.ui.anim.stage;
        let chosen = |idle: Rgb, live: Rgb| stage.blend(|s| if s.is_linked() { live } else { idle });
        let rc = self.rc(COL_L, y, COL_R, y + PC_H);
        self.fill(rc, th.well.lerp(th.subtle, press), th.border.lerp(chosen(th.accent_border, th.live_border), on), radius::SM);
        self.zone(rc, act);
        let idle = if pc.online { th.accent } else { th.text_tertiary };
        self.pc_icon(y, idle.lerp(chosen(th.accent, th.live), on));

        let ip = pc.ip.to_string();
        let state = match pc.note {
            Some(note) => note,
            None if !pc.saved => self.tr.pc_badge_new,
            None if pc.online => self.tr.pc_badge_ready,
            None => self.tr.pc_badge_saved,
        };
        let (title, sub) = match pc.name.is_empty() {
            true => (ip.as_str(), state),
            false if pc.note.is_some() || !pc.saved => (pc.name.as_str(), state),
            false => (pc.name.as_str(), ip.as_str()),
        };
        // A PC that gets sound has to be stopped first.
        let on_air = on * stage.amount(|s| s != LinkState::Idle);
        let removable = pc.saved && pc.note.is_none() && on_air < 0.5;
        let right = COL_R - if removable { 88 } else { 48 };
        let rc = self.rc(COL_L + 42, y + 6, right, y + 28);
        self.text(rc, title, FS_BODY, true, th.text_primary, Align::Left);
        let sub_color = th.text_secondary.lerp(chosen(th.accent_text, th.live_text), on);
        let rc = self.rc(COL_L + 42, y + 28, COL_L + 56, y + 46);
        self.icon(rc, icon_size::SUB, transport_icon(transport_kind(pc.ip).unwrap_or("Wi-Fi")), sub_color);
        let rc = self.rc(COL_L + 61, y + 28, right, y + 46);
        self.text(rc, sub, FS_SUB, false, sub_color, Align::Left);

        let rc = self.pc_control(y);
        let fill = th.subtle.lerp(chosen(th.accent, th.live), on);
        self.fill(rc, fill, th.border.lerp(chosen(th.accent, th.live), on), radius::SM);
        let (check, opacity) = swap(on);
        let (icon, ink) = if check { (Icon::Check, chosen(th.accent_on, th.live_on)) } else { (Icon::Plus, th.text_primary) };
        let inner = rc.inset(self.dp(3));
        self.group(inner, fill, opacity, |p| p.icon(rc, icon_size::BUTTON, icon, ink));
        if removable {
            let act = TouchAction::ForgetPc(pc.ip);
            let rc = self.rc(COL_R - 80, y + 10, COL_R - 48, y + PC_H - 10);
            let look = self.mix(Tone::Neutral, Tone::Danger, self.ui.anim.press.get(act), act);
            self.group(rc, th.well, 1.0 - on_air, |p| p.button(rc, look, 1.0, Icon::Trash, "", FS_BODY, act));
            let rc = self.rc(COL_R - 84, y, COL_R - 44, y + PC_H);
            self.zone(rc, act);
        }
    }

    fn audio_tab(&mut self) -> i32 {
        let tr = self.tr;
        let topic = |icon, label, about| Topic { icon, label, about };

        let topics = [
            topic(Icon::Pulse, tr.mob_quality_rate, tr.about_rate),
            topic(Icon::Lossless, tr.mob_uncompressed, tr.about_pcm),
            topic(Icon::Timer, tr.mob_latency_buf, tr.about_frame),
        ];
        let help = self.help_card(0, 196, tr.mob_sound_quality, HelpCard::Quality, &topics);
        self.row(44, true, topics[0], 1.0, SEG_W, None);
        let pill = self.ui.anim.sr_pill.value;
        self.segmented(44, pill, [
            (tr.mob_q_voice, TouchAction::SetSampleRate(16_000)),
            (tr.mob_q_compact, TouchAction::SetSampleRate(24_000)),
            (tr.mob_q_studio, TouchAction::SetSampleRate(48_000)),
        ]);
        self.about(92, &topics[0], help);
        let pos = self.ui.anim.sw_uncomp.value;
        self.toggle_row(92, false, topics[1], pos, TouchAction::ToggleUncompressed);
        self.about(140, &topics[1], help);
        self.row(140, false, topics[2], 1.0, SEG_W, None);
        let pill = self.ui.anim.buf_pill.value;
        self.segmented(140, pill, [
            (tr.mob_buf_low, TouchAction::SetFrameMs(5)),
            (tr.mob_buf_bal, TouchAction::SetFrameMs(10)),
            (tr.mob_buf_safe, TouchAction::SetFrameMs(20)),
        ]);
        self.about(188, &topics[2], help);

        let y = 196 + space::CARD_GAP;
        let topics = [
            topic(Icon::WaveFilter, tr.mob_env_denoise, tr.about_denoise),
            topic(Icon::Keyboard, tr.mob_kb_suppress, tr.about_keyboard),
            topic(Icon::VoiceDsp, tr.mob_voice_ns, tr.about_voice_dsp),
            topic(Icon::Moon, tr.mob_pause_silence, tr.about_silence),
        ];
        let help = self.help_card(y, y + 244, tr.pc_audio_proc, HelpCard::Processing, &topics);
        let pill = self.ui.anim.denoise_pill.value;
        self.row(y + 44, true, topics[0], pill, SEG_W, None);
        self.segmented(y + 44, pill, [
            (tr.label_off, TouchAction::SetDenoiseLevel(0)),
            (tr.pc_denoise_bal, TouchAction::SetDenoiseLevel(1)),
            (tr.pc_denoise_strong, TouchAction::SetDenoiseLevel(2)),
        ]);
        self.about(y + 92, &topics[0], help);
        let a = &self.ui.anim;
        let toggles = [
            (a.sw_kb.value, TouchAction::ToggleKeyboardSuppress),
            (a.sw_dsp.value, TouchAction::ToggleVoiceDsp),
            (a.sw_dtx.value, TouchAction::ToggleDtxSleep),
        ];
        self.toggle_rows(y + 92, &topics[1..], &toggles, help);

        let y = y + 244 + space::CARD_GAP;
        let topics = [
            topic(Icon::Mic, tr.mob_mic_gain, tr.about_gain),
            topic(Icon::Gate, tr.mob_noise_gate, tr.about_gate),
        ];
        let help = self.help_card(y, y + 208, tr.mob_input_level, HelpCard::Input, &topics);
        let gain = self.ui.options.gain_pct;
        self.ui.vol_rect = self.slider_row(
            y + 44, true, topics[0], &format!("{gain}%"), 1.0, (gain - 25) as f32 / 275.0, DragSlider::Volume,
        );
        self.about(y + 124, &topics[0], help);
        let gate = self.ui.options.gate_peak;
        let value = if gate == 0 { tr.label_off.to_string() } else { format!("{}%", (gate * 100 + 750) / 1500) };
        self.ui.gate_rect = self.slider_row(
            y + 124, false, topics[1], &value, (gate as f32 / 75.0).min(1.0), gate as f32 / 1500.0, DragSlider::Gate,
        );
        self.about(y + 204, &topics[1], help);
        y + 208
    }

    /// Consecutive switches from `y` with their descriptions.
    fn toggle_rows(&mut self, y: i32, topics: &[Topic], toggles: &[(f32, TouchAction)], help: f32) {
        for (i, (topic, &(pos, act))) in topics.iter().zip(toggles).enumerate() {
            let y = y + i as i32 * ROW_H;
            self.toggle_row(y, false, *topic, pos, act);
            self.about(y + ROW_H, topic, help);
        }
    }

    fn settings_tab(&mut self) -> i32 {
        let tr = self.tr;
        let topic = |icon, label, about| Topic { icon, label, about };

        let topics = [
            topic(Icon::Phone, tr.mob_device_name, tr.about_name),
            topic(Icon::AutoStart, tr.mob_auto_start, tr.about_auto_start),
            topic(Icon::Monitor, tr.mob_allow_pc, tr.about_allow_pc),
            topic(Icon::ScreenOff, tr.mob_screen_off, tr.about_screen_off),
            topic(Icon::Undo, tr.reset_title, tr.about_reset_phone),
        ];
        let help = self.help_card(0, 388, tr.mob_preferences, HelpCard::General, &topics);
        self.row(44, true, topics[0], 1.0, SEG_W, Some(TouchAction::BeginEdit(Field::Name)));
        let rc = self.rc(COL_R - SEG_W, 51, COL_R, 85);
        let (name, default_name) = (self.ui.device_name.clone(), self.ui.default_name.clone());
        self.field(rc, Field::Name, &name, &default_name, FS_SUB);
        self.about(92, &topics[0], help);

        let a = &self.ui.anim;
        let toggles = [
            (a.sw_autostart.value, TouchAction::ToggleAutoStart),
            (a.sw_autoaccept.value, TouchAction::ToggleAutoAccept),
            (a.sw_wakelock.value, TouchAction::ToggleWakeLock),
        ];
        self.toggle_rows(92, &topics[1..4], &toggles, help);
        self.row(236, false, topic(Icon::Theme, tr.theme_section, ""), 1.0, SEG_W, None);
        let pill = self.ui.anim.mode_pill.value;
        self.segmented(236, pill, [
            (tr.lang_auto, TouchAction::SetTheme(ThemeMode::Auto)),
            (tr.theme_light, TouchAction::SetTheme(ThemeMode::Light)),
            (tr.theme_dark, TouchAction::SetTheme(ThemeMode::Dark)),
        ]);
        self.row(284, false, topic(Icon::Globe, tr.lang_section, ""), 1.0, SEG_W, None);
        let pill = self.ui.anim.lang_pill.value;
        self.segmented(284, pill, [
            (tr.lang_auto, TouchAction::SetLangPref(LangPref::Auto)),
            (tr.lang_ko, TouchAction::SetLangPref(LangPref::Ko)),
            (tr.lang_en, TouchAction::SetLangPref(LangPref::En)),
        ]);
        self.row(332, false, topics[4], 1.0, BUTTON_W, None);
        let act = TouchAction::ResetOptions;
        let (rc, look) = (self.rc(COL_R - BUTTON_W, 339, COL_R, 373), self.look(Tone::Neutral, act));
        self.button(rc, look, 1.0, None, tr.reset_button, FS_SUB, act);
        self.about(380, &topics[4], help);

        let y = 388 + space::CARD_GAP;
        let topics = [
            topic(Icon::PinLock, tr.pc_pin_opt, tr.about_pin),
            topic(Icon::Battery, tr.mob_battery, tr.about_battery),
            topic(Icon::Shield, tr.mob_known_pcs, tr.about_known_pcs),
        ];
        let help = self.help_card(y, y + 196, tr.mob_sec_bg, HelpCard::Security, &topics);
        let pin_on = (self.ui.options.pin_u32() > 0) as u8 as f32;
        let on = pin_on.max(self.ui.anim.focus.get(Field::Pin));
        self.row(y + 44, true, topics[0], on, SEG_W, Some(TouchAction::BeginEdit(Field::Pin)));
        let pin = self.ui.options.pin_input.clone();
        let rc = self.rc(COL_R - SEG_W, y + 51, COL_R, y + 85);
        self.field(rc, Field::Pin, &pin, tr.label_off, FS_SUB);
        self.about(y + 92, &topics[0], help);
        let battery = [(self.ui.anim.sw_battery.value, TouchAction::RequestBatteryUnrestricted)];
        self.toggle_rows(y + 92, &topics[1..2], &battery, help);
        let known = self.ui.saved_pcs.len();
        let (label, on) = (format!("{} ({known})", tr.btn_delete_all), (known > 0) as u8 as f32);
        self.row(y + 140, false, topics[2], on, BUTTON_W, None);
        let act = TouchAction::ForgetPcs;
        let (rc, look) = (self.rc(COL_R - BUTTON_W, y + 147, COL_R, y + 181), self.look(Tone::Neutral, act));
        self.button(rc, look, 0.4 + 0.6 * on, None, &label, FS_SUB, act);
        self.about(y + 188, &topics[2], help);

        let y = y + 196 + space::CARD_GAP;
        let topics = [
            topic(Icon::Download, "", tr.about_update),
            topic(Icon::Refresh, tr.update_auto, tr.about_auto_phone),
            topic(Icon::Link, "GitHub", tr.about_links),
        ];
        let help = self.help_card(y, y + 196, tr.update_title, HelpCard::Update, &topics);
        self.update_row(y + 44);
        self.about(y + 92, &topics[0], help);
        let auto = [(self.ui.anim.sw_update.value, TouchAction::ToggleAutoUpdate)];
        self.toggle_rows(y + 92, &topics[1..2], &auto, help);
        self.row(y + 140, false, topics[2], 1.0, SEG_W, None);
        let middle = COL_R - SEG_W / 2;
        for (x0, x1, label, url) in [
            (COL_R - SEG_W, middle - space::CONTROL_GAP / 2, tr.link_notes, NOTES_URL),
            (middle + space::CONTROL_GAP / 2, COL_R, tr.link_report, ISSUES_URL),
        ] {
            let act = TouchAction::OpenPage(url);
            let (rc, look) = (self.rc(x0, y + 147, x1, y + 181), self.look(Tone::Neutral, act));
            self.button(rc, look, 1.0, None, label, FS_SUB, act);
        }
        self.about(y + 188, &topics[2], help);
        y + 196
    }
}

