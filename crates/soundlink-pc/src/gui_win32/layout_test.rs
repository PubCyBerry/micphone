//! Draws every screen of the window in every language and at every scale, and checks the layout.

use std::time::Duration;

use soundlink_core::update::Release;
use soundlink_uicheck::{record, save, Rules};

use super::*;
use crate::config::SavedPeer;
use crate::net::tests::{stage_source, GLOBAL_STATE};
use crate::net::SOURCES;
use crate::net_if::LocalInterface;

const LONG_NAME: &str = "Living room phone with a name that never ends 거실 핸드폰";

fn newer() -> Release {
    Release { version: Version::parse("10.20.30").unwrap(), size: 1, sha256: [0; 32] }
}

/// Puts the window into one situation.
type Scene = (&'static str, fn(&mut UiState));

const SCENES: [Scene; 22] = [
    ("player-empty", |ui| {
        ui.devices.clear();
        ui.phones_cache.clear();
    }),
    ("player-live", |_| {
        stage_source(0, Ipv4Addr::new(192, 168, 0, 24), "Pixel 10", false);
        stage_source(1, Ipv4Addr::new(100, 100, 100, 100), LONG_NAME, true);
    }),
    ("player-muted", |ui| {
        STATE.selected_device_idx.store(1, Ordering::Relaxed);
        STATE.master_muted.store(true, Ordering::Relaxed);
        STATE.gain_pct.store(300, Ordering::Relaxed);
        set_target_buffer_ms(150);
        stage_source(0, Ipv4Addr::new(192, 168, 100, 100), "Pixel 10", false);
        SOURCES[0].ring.packets_lost.store(99_999, Ordering::Relaxed);
        ui.focus = TextField::ConnectIp;
        ui.ip_input = "192.168.100.100".into();
    }),
    ("player-many", |ui| {
        let phone = ui.phones_cache[0].clone();
        ui.phones_cache.extend((40..47).map(|n| DiscoveredPhone { ip: Ipv4Addr::new(192, 168, 0, n), saved: true, ..phone.clone() }));
        ui.entry_page = 1;
        ui.devices[0].connected = false;
    }),
    ("player-help", |ui| ui.show_help(&[HelpCard::Output])),
    ("audio", |ui| ui.tab = Tab::Audio),
    ("audio-values", |ui| {
        ui.tab = Tab::Audio;
        STATE.noise_gate_permille.store(150, Ordering::Relaxed);
        ui.anim.gate_anim = Spring::control(1.0);
        ui.probe_status = ui.tr().pc_test_need_vmic.into();
    }),
    ("audio-help", |ui| {
        ui.tab = Tab::Audio;
        ui.show_help(&[HelpCard::Buffer, HelpCard::Processing, HelpCard::Test]);
    }),
    ("settings", |ui| ui.tab = Tab::Settings),
    ("settings-values", |ui| {
        ui.tab = Tab::Settings;
        ui.name_input = LONG_NAME.into();
        ui.cfg.mute_shortcut = Shortcut::parse("Ctrl+Alt+Shift+Win+ScrLk");
        ui.shortcut_taken = true;
        ui.update = Status::Downloading(newer(), 45);
    }),
    ("settings-latest", |ui| {
        ui.tab = Tab::Settings;
        ui.update = Status::Latest;
    }),
    ("settings-keys", |ui| {
        ui.tab = Tab::Settings;
        ui.focus = TextField::Shortcut;
        ui.held_mods = 3;
        ui.update = Status::Available(newer());
    }),
    ("settings-help", |ui| {
        ui.tab = Tab::Settings;
        ui.show_help(&[HelpCard::General, HelpCard::Update]);
    }),
    ("settings-edit", |ui| {
        ui.tab = Tab::Settings;
        ui.name_input = LONG_NAME.into();
        ui.focus_field(TextField::DeviceName);
        ui.field().map(|(text, cursor, _)| *cursor = Cursor::all(text));
        ui.update = Status::Checking;
    }),
    ("network", |ui| ui.tab = Tab::Network),
    ("network-values", |ui| {
        ui.tab = Tab::Network;
        ui.port_input = "65535".into();
        ui.port_taken = true;
        ui.pin_input = "99999999".into();
        ui.net_info.interfaces.clear();
    }),
    ("network-help", |ui| {
        ui.tab = Tab::Network;
        ui.show_help(&[HelpCard::Network]);
    }),
    ("player-pairing", |ui| {
        ui.phones_cache[2].outdated = true;
        let waiting = Pairing::Waiting(42_917);
        unsafe { ui.follow_pairing(Some((ui.phones_cache[0].ip, waiting)), None) };
    }),
    ("toast-long", |ui| {
        ui.tab = Tab::Settings;
        ui.update = Status::Failed(None);
        ui.show_toast(ui.tr().toast_no_sound_settings);
    }),
    ("toast-undo", |ui| {
        let gone = ui.phones_cache.remove(1);
        let peer = SavedPeer { ip: gone.ip, name: gone.name };
        ui.show_undo(ui.tr().toast_forgot_phone, Undo::Phone { at: 0, peer, was_last: true });
    }),
    ("toast-reset", |ui| {
        ui.tab = Tab::Settings;
        ui.update = Status::Failed(Some(newer()));
        let before = ui.cfg.clone();
        ui.show_undo(ui.tr().toast_reset, Undo::Options(Box::new(before)));
    }),
    ("toast-invite", |ui| ui.show_toast(format!("{} (100.100.100.100)", ui.tr().toast_invited))),
];

impl UiState {
    fn settle(&mut self, frames: usize) {
        for _ in 0..frames {
            self.anim.last_tick = Instant::now() - Duration::from_millis(35);
            self.step_animations();
        }
    }

    fn show_help(&mut self, cards: &[HelpCard]) {
        for card in cards {
            self.anim.help[*card as usize] = Spring::control(1.0);
        }
    }

    fn fixture(lang: LangPref, theme: ThemeMode) -> Self {
        let peer = |n, name: &str| SavedPeer { ip: Ipv4Addr::new(192, 168, 0, n), name: name.into() };
        let cfg = AppConfig { lang, theme, ..AppConfig::default() };
        let adapter = |name: &str, ip, kind| LocalInterface { adapter_name: name.into(), ip, broadcast: Ipv4Addr::BROADCAST, kind };
        let net_info = HostNetworkInfo {
            hostname: "STUDIO-PC".into(),
            interfaces: vec![
                adapter("Ethernet", Ipv4Addr::new(192, 168, 100, 100), "LAN"),
                adapter("Wi-Fi 2", Ipv4Addr::new(100, 100, 100, 100), "VPN"),
            ],
        };
        let device = |name: &str, mic: Option<&str>| WasapiEndpoint {
            id: name.into(),
            name: name.into(),
            is_virtual: mic.is_some(),
            virtual_kind: "",
            paired_mic_id: None,
            paired_mic_name: mic.map(String::from),
            connected: true,
        };
        let devices = vec![
            device("CABLE Input (VB-Audio Virtual Cable)", Some("CABLE Output (VB-Audio Virtual Cable)")),
            device("Speakers (High Definition Audio)", None),
        ];
        let mut ui = Self::new(cfg, net_info, devices, String::new());
        ui.phones_cache = [peer(30, "Galaxy Tab"), peer(31, ""), peer(32, LONG_NAME)]
            .into_iter()
            .enumerate()
            .map(|(i, p)| DiscoveredPhone { name: p.name, ip: p.ip, transport: "LAN", app_ready: i == 0, saved: i == 1, outdated: false, last_seen_ms: 0 })
            .collect();
        // Devices on the list are known already, so drawing does not save them again.
        ui.last_recorded_clients = SOURCES.iter().map(|s| s.ip.load(Ordering::Relaxed)).collect();
        ui
    }
}

fn reset_state() {
    for source in &SOURCES {
        source.clear();
        source.ring.packets_lost.store(0, Ordering::Relaxed);
    }
    STATE.selected_device_idx.store(0, Ordering::Relaxed);
    STATE.master_muted.store(false, Ordering::Relaxed);
    STATE.gain_pct.store(100, Ordering::Relaxed);
    STATE.noise_gate_permille.store(0, Ordering::Relaxed);
    set_target_buffer_ms(25);
}

#[test]
fn every_screen_is_tidy() {
    let _state = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut problems = Vec::new();
    for (dpi, theme) in [(96, 2), (120, 1), (144, 1), (168, 2), (192, 1), (240, 2)] {
        let (w, h) = (scale_dpi(BASE_W, dpi), scale_dpi(BASE_H, dpi));
        unsafe {
            create_dpi_fonts(dpi);
            assert!((*core::ptr::addr_of_mut!(BACKBUF)).ensure(null_mut(), w, h));
        }
        for (lang, code) in [(LangPref::Ko, "ko"), (LangPref::En, "en")] {
            for (scene, set_up) in SCENES {
                reset_state();
                let theme = if theme == 1 { ThemeMode::Light } else { ThemeMode::Dark };
                let mut ui = UiState::fixture(lang, theme);
                ui.dpi = dpi;
                set_up(&mut ui);
                ui.connected_cache = list_connected_sources();
                ui.last_recorded_clients = ui.connected_cache.iter().map(|c| u32::from(c.ip)).collect();
                ui.anim.tab_pill = Spring::nav(ui.tab.index());
                ui.settle(120);
                if !ui.toast_msg.is_empty() {
                    ui.anim.toast.show();
                    ui.settle(20);
                }
                match UI.get() {
                    Some(shared) => *shared.lock().unwrap_or_else(|e| e.into_inner()) = ui,
                    None => drop(UI.set(Mutex::new(ui))),
                }
                let message = match scene {
                    "player-live" => Some(osd::Message::Muted(false)),
                    "player-muted" => Some(osd::Message::Muted(true)),
                    "player-pairing" => Some(osd::Message::Code(42_917)),
                    _ => None,
                };
                if let Some(message) = message {
                    let shared = &mut *UI.get().unwrap().lock().unwrap_or_else(|e| e.into_inner());
                    let mut size = (0, 0);
                    let seen = unsafe { osd::draw_for_test(shared, message, |px, w, h| {
                        size = (w, h);
                        save(&format!("pc-message-{scene}-{code}-{dpi}"), px, w, h);
                    }) };
                    let rules = Rules { unit: dpi as f32 / 96.0, window: Rect::new(0, 0, size.0, size.1), card_pad: 16, may_cut: &[] };
                    problems.extend(seen.problems(&rules).into_iter().map(|p| format!("message {scene} {code} {dpi} dpi: {p}")));
                }
                let px = unsafe { core::slice::from_raw_parts_mut(BACKBUF.bits_ptr, (w * h) as usize) };
                let seen = record(|| unsafe { render_frame(BACKBUF.mem_dc, &mut DibCanvas { px: &mut *px, w, h }) });
                assert!(seen.len() > 20, "{scene} draws only {} items", seen.len());
                let rules = Rules {
                    unit: dpi as f32 / 96.0,
                    window: Rect::new(0, 0, w, h),
                    card_pad: space::CARD_PAD,
                    may_cut: &[LONG_NAME],
                };
                problems.extend(seen.problems(&rules).into_iter().map(|p| format!("{scene} {code} {dpi} dpi: {p}")));
                if let Some(mode) = [(144, "light"), (168, "dark")].iter().find(|(at, _)| *at == dpi).map(|(_, mode)| mode) {
                    unsafe { GdiFlush() };
                    save(&format!("pc-{scene}-{code}-{mode}"), px, w, h);
                }
            }
        }
    }
    reset_state();
    assert!(problems.is_empty(), "{} problems\n{}", problems.len(), problems.join("\n"));
}

#[test]
fn a_deleted_phone_leaves_and_comes_back() {
    let _state = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    reset_state();
    let peer = |n| SavedPeer { ip: Ipv4Addr::new(10, 9, 8, n), name: format!("Phone {n}") };
    let mut ui = UiState::fixture(LangPref::En, ThemeMode::Light);
    ui.cfg.saved_peers = vec![peer(1), peer(2)];
    ui.cfg.last_phone_ip = "10.9.8.1".into();
    set_saved_peers(&ui.cfg.saved_peers);
    let listed = |ui: &UiState| {
        let ips = ui.device_entries().into_iter().filter(|e| e.ip.octets()[0] == 10 && e.removable);
        ips.map(|e| e.ip.octets()[3]).collect::<Vec<u8>>()
    };
    ui.phones_cache = list_discovered_phones();
    assert_eq!(listed(&ui), [1, 2]);

    ui.forget_phone(peer(1).ip);
    assert_eq!((listed(&ui), ui.cfg.last_phone_ip.as_str()), (vec![2], ""));
    assert_eq!(AppConfig::load().saved_peers, [peer(2)], "the file forgets it too");

    let Some(Undo::Phone { at, peer: gone, was_last }) = ui.undo.take() else { panic!("nothing to undo") };
    ui.remember_phone(at, gone, was_last);
    assert_eq!((listed(&ui), ui.cfg.last_phone_ip.as_str()), (vec![1, 2], "10.9.8.1"), "at its old place");
    assert_eq!(AppConfig::load().saved_peers, [peer(1), peer(2)]);

    // Only the newest ones stay saved, and the list follows.
    for n in 3..8 {
        ui.cfg.remember_peer(peer(n).ip, &peer(n).name);
    }
    ui.share_saved_phones();
    assert_eq!(listed(&ui), [7, 6, 5, 4, 3, 1]);
    assert!(ui.phones_cache.iter().all(|p| p.ip != peer(2).ip));
    set_saved_peers(&[]);
}

#[test]
fn the_chosen_output_of_a_session_is_not_replaced_by_the_saved_one() {
    let _state = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    reset_state();
    let mut ui = UiState::fixture(LangPref::En, ThemeMode::Light);
    ui.chosen_output = ui.devices[0].id.clone();
    ui.cfg.preferred_device_id = ui.devices[1].id.clone();
    assert!(!ui.take_outputs(ui.devices.clone()));
    assert_eq!(STATE.selected_device_idx.load(Ordering::Relaxed), 0);
}

#[test]
fn the_window_opens_where_it_can_be_seen() {
    let screen = RECT::new(0, 0, 1920, 1040);
    let size = (620, 668);
    assert_eq!(place_in(&screen, size, None), (650, 186));
    assert_eq!(place_in(&screen, size, Some((300, 20))), (300, 20));
    assert_eq!(place_in(&screen, size, Some((1900, -50))), (1300, 0));
    // A monitor to the left, and one that is smaller than the window.
    assert_eq!(place_in(&RECT::new(-1280, 0, 0, 984), size, Some((-3000, 900))), (-1280, 316));
    assert_eq!(place_in(&RECT::new(0, 40, 1366, 600), size, None).1, 40);
}

#[test]
fn muted_tray_icon_is_the_app_icon_in_gray() {
    const SIZE: usize = 64;
    let draw = |bg| {
        let mut px = vec![0u32; SIZE * SIZE];
        rasterize_badge(&mut px, SIZE, bg);
        px
    };
    let (usual, muted) = (draw(BRAND_BG), draw(BRAND_MUTED));
    save("pc-tray-muted", &muted, SIZE as i32, SIZE as i32);
    for (a, b) in usual.iter().zip(&muted) {
        assert_eq!(a >> 24, b >> 24, "same outline");
    }
    let count = |px: &[u32], color: Rgb| px.iter().filter(|&&p| p == color.bgra() | 0xFF00_0000).count();
    assert_eq!(count(&usual, BRAND_FG), count(&muted, BRAND_FG));
    assert!(count(&muted, BRAND_MUTED) > SIZE * SIZE / 3 && count(&muted, BRAND_BG) == 0);
}

#[test]
fn the_window_fits_on_small_monitors() {
    let work = |w, h| RECT::new(0, 0, w, h);
    // Enough room: the scale that Windows asks for.
    assert_eq!(fitting_dpi(144, &work(2560, 1392)), 144);
    assert_eq!(fitting_dpi(96, &work(1366, 720)), 96);
    for (dpi, w, h) in [(168, 1920, 1008), (192, 1920, 984), (120, 1280, 672), (96, 1024, 560)] {
        let fit = fitting_dpi(dpi, &work(w, h));
        assert!(fit < dpi && scale_dpi(BASE_W, fit) <= w && scale_dpi(BASE_H, fit) <= h, "{fit} on {w}x{h}");
    }
    assert_eq!(fitting_dpi(96, &work(400, 300)), MIN_DPI);
}
