//! Draws every screen of the app in every language and on many kinds of devices, and checks the layout.

use std::sync::OnceLock;
use std::time::Duration;

use soundlink_core::update::{Release, Version};
use soundlink_uicheck::{record, save, Rules};

use super::*;
use crate::tests::TEST_MUTEX;
use crate::ttf::CachedGlyph;

const LONG_NAME: &str = "Studio PC with a name that never ends 작업실 컴퓨터";

fn newer() -> Release {
    Release { version: Version::parse("10.20.30").unwrap(), size: 1, sha256: [0; 32] }
}

type Scene = (&'static str, fn(&mut AppUiModel));

const SCENES: [Scene; 20] = [
    ("connect-empty", |ui| {
        ui.saved_pcs.clear();
        ui.phone_ips.clear();
    }),
    ("connect-idle", |_| {}),
    ("connect-waiting", |ui| ui.go_live(1)),
    ("connect-live", |ui| {
        ui.go_live(1);
        SHARED.server_alive.store(true, Ordering::Relaxed);
    }),
    ("connect-many", |ui| {
        ui.phone_ips.truncate(1);
        ui.go_live(4);
        SHARED.server_alive.store(true, Ordering::Relaxed);
    }),
    ("connect-muted", |ui| {
        ui.go_live(2);
        SHARED.server_alive.store(true, Ordering::Relaxed);
        SHARED.muted.store(true, Ordering::Relaxed);
    }),
    ("connect-typing", |ui| ui.type_into(Field::Address, "192.168.100.100:48765")),
    ("audio", |ui| ui.tab = MobileTab::Audio),
    ("audio-help", |ui| {
        ui.tab = MobileTab::Audio;
        ui.show_help(&[HelpCard::Quality, HelpCard::Processing, HelpCard::Input]);
        (ui.options.gain_pct, ui.options.gate_peak) = (300, 1500);
    }),
    ("settings", |ui| ui.tab = MobileTab::Settings),
    ("settings-help", |ui| {
        ui.tab = MobileTab::Settings;
        ui.update = Status::Checking;
        ui.show_help(&[HelpCard::General, HelpCard::Security, HelpCard::Update]);
    }),
    ("settings-update", |ui| {
        ui.tab = MobileTab::Settings;
        ui.update = Status::Available(newer());
    }),
    ("settings-name", |ui| {
        ui.tab = MobileTab::Settings;
        ui.options.pin_input = "99999999".into();
        ui.update = Status::Downloading(newer(), 45);
        ui.type_into(Field::Name, LONG_NAME);
    }),
    ("toast-pin", |ui| ui.show_toast(ui.tr().mob_toast_pin_off)),
    ("toast-undo", |ui| {
        let gone = ui.saved_pcs[3].ip;
        ui.forget_pcs(|ip| ip == gone, ui.tr().mob_toast_forgot_one);
    }),
    ("toast-reset", |ui| {
        ui.tab = MobileTab::Settings;
        ui.saved_pcs.clear();
        ui.update = Status::Failed(Some(newer()));
        ui.show_offer(ui.tr().toast_reset, Offer::Options(Box::default()));
    }),
    ("toast-permission", |ui| ui.show_offer(ui.tr().mob_toast_mic, Offer::AppSettings)),
    ("toast-other-pc", |ui| ui.show_toast(ui.tr().mob_toast_other_pc)),
    ("connect-pairing", |ui| ui.ask_about("Studio PC")),
    ("connect-pairing-long", |ui| {
        ui.ask_about(LONG_NAME);
        ui.asking = Some(ui.saved_pcs[0].ip);
        ui.discovered_pcs = vec![DiscoveredPc {
            ip: ui.saved_pcs[2].ip,
            port: DEFAULT_UDP_PORT,
            name: String::new(),
            outdated: true,
            last_seen_ms: 0,
        }];
    }),
];

/// The typeface of the Windows app, 5% wider: phones use other fonts, some of which are wider.
fn glyph(ch: char, px: u16, bold: bool) -> Option<CachedGlyph> {
    static FONTS: OnceLock<[Mutex<TtfFont>; 2]> = OnceLock::new();
    let load = |name| {
        let path = format!("{}/../soundlink-pc/assets/fonts/SoundlinkSans-{name}.ttf", env!("CARGO_MANIFEST_DIR"));
        Mutex::new(TtfFont::from_bytes(std::fs::read(path).unwrap()).unwrap())
    };
    let font = &FONTS.get_or_init(|| [load("Regular"), load("SemiBold")])[bold as usize];
    let mut glyph = font.lock().unwrap_or_else(|e| e.into_inner()).get_glyph(ch, px, false).clone();
    glyph.advance += (glyph.advance + 10) / 20;
    Some(glyph)
}

impl AppUiModel {
    fn fixture(lang: LangPref, theme: ThemeMode) -> Self {
        let font = Some(TtfFont::from_external(glyph));
        let os = SystemInfo { lang: Lang::En, dark: false, device_name: "Pixel 10".into(), font };
        let mut ui = Self::load(std::env::temp_dir().join("soundlink-no-settings"), os);
        (ui.options.lang_pref, ui.options.theme) = (lang, theme);
        ui.anim.theme = ThemeFade::new(theme.colors(false));
        ui.anim.mode_pill = Spring::control(theme as u8 as f32);
        ui.anim.lang_pill = Spring::control(if lang == LangPref::Ko { 1.0 } else { 2.0 });
        ui.phone_ips = vec![("Wi-Fi", Ipv4Addr::new(192, 168, 100, 100)), ("VPN", Ipv4Addr::new(100, 100, 100, 100))];
        for (n, name) in [(10, "Studio PC"), (11, LONG_NAME), (12, ""), (13, "Laptop")] {
            ui.upsert_saved_pc(Ipv4Addr::new(192, 168, 0, n), DEFAULT_UDP_PORT, name);
        }
        ui.saved_pcs[0].key = Some([1; 32]);
        ui
    }

    /// Sends to the first `count` computers.
    fn go_live(&mut self, count: usize) {
        for pc in self.saved_pcs.clone().into_iter().take(count) {
            self.activate_pc(pc.ip, pc.port);
        }
        SHARED.running.store(true, Ordering::Relaxed);
        SHARED.delay_tenths_ms.store(1234, Ordering::Relaxed);
        SHARED.peak_permille.store(1000, Ordering::Relaxed);
    }

    fn ask_about(&mut self, name: &str) {
        self.prompt = Some(Prompt::for_test(Ipv4Addr::new(192, 168, 100, 100), name, 42_917));
        self.anim.pairing = Spring::nav(1.0);
    }

    fn show_help(&mut self, cards: &[HelpCard]) {
        for card in cards {
            self.anim.help[*card as usize] = Spring::nav(1.0);
        }
    }

    fn type_into(&mut self, field: Field, text: &str) {
        let caret = text.encode_utf16().count();
        self.edit = Some(TextEdit { field, text: text.into(), caret, keyboard_px: 1, keyboard_seen: true, entered: false, since: Instant::now() });
    }

    fn settle(&mut self, frames: usize) {
        for _ in 0..frames {
            self.anim.last_tick = Instant::now() - Duration::from_millis(33);
            self.step_animations();
        }
    }
}

fn reset_state() {
    for flag in [&SHARED.running, &SHARED.muted, &SHARED.server_alive, &SHARED.dtx_active] {
        flag.store(false, Ordering::Relaxed);
    }
    SHARED.delay_tenths_ms.store(0, Ordering::Relaxed);
}

#[test]
fn deleted_pcs_come_back_where_they_were() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    reset_state();
    let mut ui = AppUiModel::fixture(LangPref::En, ThemeMode::Light);
    let ip = |n| Ipv4Addr::new(192, 168, 0, n);
    let listed = |ui: &AppUiModel| ui.saved_pcs.iter().map(|pc| pc.ip.octets()[3]).collect::<Vec<_>>();
    ui.activate_pc(ip(10), DEFAULT_UDP_PORT);
    assert_eq!((listed(&ui), ui.targets().len()), (vec![10, 11, 12, 13], 1));

    ui.forget_pcs(|gone| gone == ip(10), "");
    assert_eq!((listed(&ui), ui.targets().len()), (vec![11, 12, 13], 0));
    let Some(Offer::Pcs { saved, active }) = ui.offer.take() else { panic!("nothing to undo") };
    ui.restore_pcs(saved, active);
    assert_eq!((listed(&ui), ui.targets().len()), (vec![10, 11, 12, 13], 1));
    assert_eq!(ui.key_of(ip(10)), Some([1; 32]), "it stays registered");

    // The user has registered one of them again before the undo.
    ui.forget_pcs(|_| true, "");
    assert!(listed(&ui).is_empty() && ui.active_pcs.is_empty());
    ui.register_pc(&Target { ip: ip(10), port: DEFAULT_UDP_PORT, key: [2; 32] }, "Studio PC");
    let Some(Offer::Pcs { saved, active }) = ui.offer.take() else { panic!("nothing to undo") };
    ui.restore_pcs(saved, active);
    assert_eq!((listed(&ui), ui.targets().len()), (vec![10, 11, 12, 13], 1));
    assert_eq!(ui.key_of(ip(10)), Some([2; 32]));

    // Without a chosen PC, the app chooses one that it sees.
    ui.forget_pcs(|gone| gone == ip(10), "");
    ui.activate_pc(ip(13), DEFAULT_UDP_PORT);
    // The user comes from a field that reports its change.
    ui.begin_edit(Field::Name);
    ui.edit.as_mut().unwrap().text = "Kitchen phone".into();
    ui.leave_edit(Some(TouchAction::TakeOffer));
    let Some(Offer::Pcs { saved, active }) = ui.offer.take() else { panic!("nothing to undo") };
    ui.restore_pcs(saved, active);
    assert_eq!(ui.active_pcs, [(ip(10), DEFAULT_UDP_PORT)]);
    assert_eq!(ui.device_name, "Kitchen phone");
}

#[test]
fn settings_survive_a_restart_and_a_reset_keeps_the_pcs() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join("soundlink-test-mobile-settings");
    std::fs::create_dir_all(&dir).unwrap();
    let load = || {
        let os = SystemInfo { lang: Lang::En, dark: false, device_name: "Pixel 10".into(), font: None };
        AppUiModel::load(dir.clone(), os)
    };
    let mut ui = load();
    ui.upsert_saved_pc(Ipv4Addr::new(192, 168, 0, 10), DEFAULT_UDP_PORT, "Studio PC");
    ui.device_name = "Phone".into();
    ui.options = Options {
        lang_pref: LangPref::Ko,
        theme: ThemeMode::Dark,
        pin_input: "1234".into(),
        stream_cfg: StreamConfig { sample_rate: 16_000, uncompressed: false, frame_ms: 20, voice_dsp: false },
        denoise_level: 2,
        keyboard_suppress: true,
        gain_pct: 250,
        gate_peak: 900,
        dtx_enabled: false,
        auto_start_on_launch: true,
        auto_accept_pc: false,
        use_wakelock: false,
        auto_update: true,
    };
    ui.save_options();
    let mut again = load();
    assert_eq!(again.options, ui.options);
    for (control, value) in again.anim.controls(&again.options.clone()) {
        assert_eq!(control.value, value);
    }

    again.options = Options::default();
    again.save_options();
    let after = load();
    assert_eq!(after.options, Options::default());
    assert_eq!((after.saved_pcs.len(), after.device_name.as_str()), (1, "Phone"));
    Options::default().apply();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A window: its name, width, height, density, text size and the edges under system bars and cutouts.
type Device = (&'static str, i32, i32, f32, f32, [i32; 4]);

const DEVICES: [Device; 20] = [
    ("phone", 1080, 2340, 3.0, 1.0, [0, 84, 0, 72]),
    ("phone-wide", 1440, 3088, 3.5, 1.0, [0, 112, 0, 84]),
    ("phone-tall", 1080, 2640, 2.625, 1.0, [0, 126, 0, 126]),
    ("phone-small", 720, 1280, 2.0, 1.0, [0, 48, 0, 96]),
    ("phone-narrow", 640, 1136, 2.0, 1.0, [0, 48, 0, 0]),
    ("phone-big-text", 1080, 2340, 3.0, 1.3, [0, 84, 0, 72]),
    ("phone-big-text-wide", 1440, 3088, 3.5, 1.15, [0, 112, 0, 84]),
    ("phone-landscape", 2340, 1080, 3.0, 1.0, [96, 72, 0, 63]),
    ("phone-landscape-buttons", 1280, 720, 2.0, 1.0, [0, 48, 96, 0]),
    ("fold-closed", 968, 2376, 2.625, 1.0, [0, 90, 0, 63]),
    ("fold-open", 1968, 2184, 2.625, 1.0, [0, 90, 0, 63]),
    ("fold-open-landscape", 2176, 1812, 2.625, 1.0, [0, 72, 0, 63]),
    ("tablet", 1752, 2800, 2.125, 1.0, [0, 51, 0, 102]),
    ("tablet-landscape", 2800, 1752, 2.125, 1.0, [0, 51, 0, 102]),
    ("tablet-big-text", 1752, 2800, 2.125, 1.5, [0, 51, 0, 102]),
    ("tablet-small", 800, 1280, 1.333, 1.0, [0, 32, 0, 64]),
    ("tablet-old", 1280, 800, 1.0, 1.0, [0, 24, 0, 48]),
    ("half-phone", 1080, 1150, 3.0, 1.0, [0, 84, 0, 0]),
    ("half-tablet", 1390, 1752, 2.125, 1.0, [0, 51, 0, 102]),
    ("sliver", 500, 1752, 2.125, 1.0, [0, 51, 0, 102]),
];

/// Draws one scene and returns what is wrong with it.
fn draw_scene((scene, set_up): Scene, lang: LangPref, theme: ThemeMode, device: Device, px: &mut [u32]) -> Vec<String> {
    let (name, w, h, density, font_scale, [left, top, right, bottom]) = device;
    reset_state();
    let mut ui = AppUiModel::fixture(lang, theme);
    ui.display = Display { density, font_scale, left, top, right, bottom };
    set_up(&mut ui);
    ui.anim.tab_pill = Spring::nav(ui.tab.index());
    let mut cv = FrameCanvas { pixels: px, width: w, height: h, stride: w, clip_y0: 0, clip_y1: h, stroke: 1.0 };
    // The width of the status chip is known after the first frame.
    ui.settle(120);
    ui.draw(&mut cv);
    if !ui.toast_msg.is_empty() {
        ui.anim.toast.show();
    }
    ui.settle(30);
    let seen = record(|| ui.draw(&mut cv));
    assert!(seen.len() > 20, "{scene} draws only {} items", seen.len());
    // Cards may go on below the window, where the user scrolls to them.
    let below = ui.max_scroll as i32;
    let window = UiRect::new(left, top, w - right, h - bottom + below);
    let rules = Rules { unit: ui.unit, window, card_pad: space::CARD_PAD, may_cut: &[LONG_NAME] };
    let mut problems = seen.problems(&rules);
    for (rc, _) in &ui.zones {
        if rc.y1 > h || rc.x0 < 0 || rc.x1 > w {
            problems.push(format!("touch target outside the window: {rc:?}"));
        }
    }
    let code = if lang == LangPref::Ko { "ko" } else { "en" };
    // The app draws red first, BMP files hold blue first.
    if std::env::var_os("SOUNDLINK_SHOTS").is_some() {
        let bgr: Vec<u32> = cv.pixels.iter().map(|p| p & 0xff00_ff00 | (p & 0xff) << 16 | p >> 16 & 0xff).collect();
        save(&format!("{name}-{scene}-{code}"), &bgr, w, h);
    }
    problems.into_iter().map(|p| format!("{name} {scene} {code}: {p}")).collect()
}

#[test]
fn every_screen_is_tidy_on_every_device() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    // For a look at single screens: parts of their names, separated by commas.
    let only = std::env::var("SOUNDLINK_ONLY").unwrap_or_default();
    let mut problems = Vec::new();
    for (i, device) in DEVICES.into_iter().enumerate() {
        let theme = if i % 2 == 0 { ThemeMode::Light } else { ThemeMode::Dark };
        let mut px = vec![0u32; (device.1 * device.2) as usize];
        for (lang, code) in [(LangPref::Ko, "ko"), (LangPref::En, "en")] {
            for scene in SCENES {
                let name = format!("{}-{}-{code}", device.0, scene.0);
                if only.split(',').any(|part| name.contains(part)) {
                    problems.extend(draw_scene(scene, lang, theme, device, &mut px));
                }
            }
        }
    }
    reset_state();
    assert!(problems.is_empty(), "{} problems\n{}", problems.len(), problems.join("\n"));
}

/// Split screens, free-form windows and devices to come: any size, ratio, density and text size.
#[test]
fn every_screen_is_tidy_in_any_window() {
    const WINDOWS: u64 = 120;
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let mut seed = 1u64;
    let mut between = |low: i32, high: i32| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        low + ((seed >> 33) % (high - low + 1) as u64) as i32
    };
    let mut problems = Vec::new();
    for i in 0..WINDOWS {
        let density = between(100, 400) as f32 / 100.0;
        let font_scale = between(85, 200) as f32 / 100.0;
        let size = |dp: i32| ((dp as f32 * density) as i32).min(2400);
        // Android does not make windows smaller than 220 dp.
        let (w, h) = (size(between(220, 1400)), size(between(220, 1400)));
        let (edge, bar) = (between(0, 48), (h / 8).min(130));
        let name: &'static str = format!("{w}x{h}@{density}x{font_scale}").leak();
        let device = (name, w, h, density, font_scale, [edge, between(0, bar), 48 - edge, between(0, bar)]);
        let (lang, theme) = if i % 2 == 0 { (LangPref::Ko, ThemeMode::Light) } else { (LangPref::En, ThemeMode::Dark) };
        let mut px = vec![0u32; (w * h) as usize];
        for step in 0..3 {
            let scene = SCENES[(i as usize * 3 + step) % SCENES.len()];
            problems.extend(draw_scene(scene, lang, theme, device, &mut px));
        }
    }
    reset_state();
    assert!(problems.is_empty(), "{} problems\n{}", problems.len(), problems.join("\n"));
}
