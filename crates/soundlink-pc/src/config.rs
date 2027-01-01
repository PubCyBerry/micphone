//! Zero-dependency persistent settings (`%APPDATA%\Soundlink\settings.ini`)
//! and Windows 10+ native On-Startup Registry integration (`HKCU\...\Run\Soundlink`).

#![allow(non_snake_case)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use soundlink_core::design::ThemeMode;
use soundlink_core::i18n::{Lang, LangPref};
use crate::net::{set_target_buffer_ms, STATE};
use crate::shortcut::Shortcut;
use soundlink_core::protocol::{clip_device_name, is_device_name_char, DEFAULT_UDP_PORT};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedPeer {
    pub ip: Ipv4Addr,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    /// Name shown on other devices. Empty means the Windows computer name.
    pub device_name: String,
    pub lang: LangPref,
    pub theme: ThemeMode,
    pub port: u16,
    pub pin: u32,
    pub gain_pct: u32,
    pub target_buffer_ms: u32,
    pub noise_gate_permille: u32, // 0 = off, 1..150 (0.001..0.150 amplitude)
    pub denoise_level: u8,        // 0 = Off, 1 = Balanced, 2 = Strong
    pub keyboard_suppress: bool,
    pub soft_limiter: bool,
    pub use_iaudioclient3: bool,
    pub preferred_device_id: String,
    pub start_on_boot: bool,
    pub start_minimized: bool,
    pub minimize_to_tray_on_close: bool,
    pub auto_reconnect: bool,
    /// Installs new versions while the app is not in use.
    pub auto_update: bool,
    /// Latest version the user has been told about.
    pub told_version: String,
    /// Mutes from any window. `None` turns it off.
    pub mute_shortcut: Option<Shortcut>,
    pub last_phone_ip: String,
    pub saved_peers: Vec<SavedPeer>,
    /// Top left corner of the window in pixels. `None` until it has been moved.
    pub window: Option<(i32, i32)>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            device_name: String::new(),
            lang: LangPref::Auto,
            theme: ThemeMode::Auto,
            port: DEFAULT_UDP_PORT,
            pin: 0,
            gain_pct: 100,
            target_buffer_ms: 25,
            noise_gate_permille: 0,
            denoise_level: 1,
            keyboard_suppress: true,
            soft_limiter: true,
            use_iaudioclient3: true,
            preferred_device_id: String::new(),
            start_on_boot: false,
            start_minimized: false,
            minimize_to_tray_on_close: true,
            auto_reconnect: true,
            auto_update: false,
            told_version: String::new(),
            mute_shortcut: Some(Shortcut::DEFAULT),
            last_phone_ip: String::new(),
            saved_peers: Vec::new(),
            window: None,
        }
    }
}

fn settings_file(product: &str) -> PathBuf {
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("LOCALAPPDATA"))
        .unwrap_or_else(|_| String::from("."));
    PathBuf::from(base).join(product).join("settings.ini")
}

fn config_path() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join("soundlink-test-settings.ini");
    }
    settings_file("Soundlink")
}

/// Secret key that identifies this PC. Made by `random` on first use and kept apart from the settings,
/// which people share.
pub fn device_key(random: fn() -> [u8; 32]) -> [u8; 32] {
    if cfg!(test) {
        return random();
    }
    let path = config_path().with_file_name("device.key");
    if let Some(key) = std::fs::read(&path).ok().and_then(|bytes| bytes.try_into().ok()) {
        return key;
    }
    let key = random();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Without the file the key lasts until the app ends, and phones ask about this PC again.
    let _ = std::fs::write(&path, key);
    key
}

/// Product name used by v0.6.0 and earlier for the settings folder, install folder and startup entry.
pub const LEGACY_PRODUCT: &str = "MicPhone";

/// Copies the settings of a MicPhone installation when Soundlink has none yet.
pub fn migrate_legacy_settings() {
    let (old, new) = (settings_file(LEGACY_PRODUCT), config_path());
    if old.exists() && !new.exists() {
        if let Some(dir) = new.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::copy(&old, &new);
    }
}

/// Points the startup entry, including one left by MicPhone, at the installed `exe`.
pub fn migrate_startup_entry(exe: &Path) {
    let legacy = run_value_exists(LEGACY_PRODUCT);
    if (legacy || is_windows_startup_enabled())
        && set_windows_startup_for(exe, AppConfig::load().start_minimized).is_ok()
        && legacy
    {
        let _ = delete_run_value(LEGACY_PRODUCT);
    }
}

/// Deletes the settings file `migrate_legacy_settings` already copied, and its folder when nothing else is in it.
pub fn remove_legacy_settings() {
    let old = settings_file(LEGACY_PRODUCT);
    if config_path().exists() && std::fs::remove_file(&old).is_ok() {
        if let Some(dir) = old.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Cleans up a typed or received device name.
pub fn normalize_device_name(raw: &str) -> String {
    let filtered: String = raw.chars().filter(|c| is_device_name_char(*c)).collect();
    clip_device_name(&filtered).to_string()
}

fn parse_saved_peer(entry: &str) -> Option<SavedPeer> {
    let (ip, name) = entry.split_once('|').unwrap_or((entry, ""));
    Some(SavedPeer { ip: ip.trim().parse().ok()?, name: normalize_device_name(name) })
}

impl AppConfig {
    pub fn load() -> Self {
        let mut cfg = Self::default();
        if let Ok(txt) = std::fs::read_to_string(config_path()) {
            for line in txt.lines() {
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                match k.trim() {
                    "device_name" => cfg.device_name = normalize_device_name(v),
                    "lang" => cfg.lang = LangPref::from_str(v),
                    "theme" => cfg.theme = ThemeMode::from_str(v),
                    "port" => cfg.port = v.trim().parse().unwrap_or(DEFAULT_UDP_PORT).max(1),
                    "pin" => cfg.pin = v.trim().parse().unwrap_or(0),
                    "gain_pct" => cfg.gain_pct = v.trim().parse().unwrap_or(100).clamp(10, 300),
                    "target_buffer_ms" => {
                        cfg.target_buffer_ms = v.trim().parse().unwrap_or(25).clamp(5, 200)
                    }
                    "noise_gate_permille" => {
                        cfg.noise_gate_permille = v.trim().parse().unwrap_or(0).min(150)
                    }
                    "denoise_level" => cfg.denoise_level = v.trim().parse().unwrap_or(1).min(2),
                    "keyboard_suppress" => cfg.keyboard_suppress = v.trim() == "1",
                    "soft_limiter" => cfg.soft_limiter = v.trim() == "1",
                    "use_iaudioclient3" => cfg.use_iaudioclient3 = v.trim() == "1",
                    "preferred_device_id" => cfg.preferred_device_id = v.trim().to_string(),
                    "start_minimized" => cfg.start_minimized = v.trim() == "1",
                    "minimize_to_tray_on_close" => cfg.minimize_to_tray_on_close = v.trim() == "1",
                    "auto_reconnect" => cfg.auto_reconnect = v.trim() == "1",
                    "auto_update" => cfg.auto_update = v.trim() == "1",
                    "told_version" => cfg.told_version = v.trim().to_string(),
                    "mute_shortcut" => cfg.mute_shortcut = Shortcut::parse(v),
                    "last_phone_ip" => cfg.last_phone_ip = v.trim().to_string(),
                    "saved_peers" => {
                        cfg.saved_peers = v.split(',').filter_map(parse_saved_peer).take(6).collect();
                    }
                    "window" => cfg.window = v.split_once(',').and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?))),
                    _ => {}
                }
            }
        }
        // Source of truth for On-Startup is the actual Windows HKCU Run registry entry
        cfg.start_on_boot = is_windows_startup_enabled();
        cfg
    }

    pub fn save(&self) {
        let p = config_path();
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let peers: Vec<String> = self.saved_peers.iter().map(|p| format!("{}|{}", p.ip, p.name)).collect();
        let body = format!(
            "device_name={}\n\
             lang={}\n\
             theme={}\n\
             port={}\n\
             pin={}\n\
             gain_pct={}\n\
             target_buffer_ms={}\n\
             noise_gate_permille={}\n\
             denoise_level={}\n\
             keyboard_suppress={}\n\
             soft_limiter={}\n\
             use_iaudioclient3={}\n\
             preferred_device_id={}\n\
             start_minimized={}\n\
             minimize_to_tray_on_close={}\n\
             auto_reconnect={}\n\
             auto_update={}\n\
             told_version={}\n\
             mute_shortcut={}\n\
             last_phone_ip={}\n\
             saved_peers={}\n\
             window={}\n",
            self.device_name,
            self.lang.as_str(),
            self.theme.as_str(),
            self.port,
            self.pin,
            self.gain_pct,
            self.target_buffer_ms,
            self.noise_gate_permille,
            self.denoise_level,
            if self.keyboard_suppress { 1 } else { 0 },
            if self.soft_limiter { 1 } else { 0 },
            if self.use_iaudioclient3 { 1 } else { 0 },
            self.preferred_device_id,
            if self.start_minimized { 1 } else { 0 },
            if self.minimize_to_tray_on_close { 1 } else { 0 },
            if self.auto_reconnect { 1 } else { 0 },
            self.auto_update as u8,
            self.told_version,
            self.mute_shortcut.map_or("off".into(), |s| s.to_string()),
            self.last_phone_ip,
            peers.join(","),
            self.window.map_or(String::new(), |(x, y)| format!("{x},{y}"))
        );
        let _ = std::fs::write(p, body);
    }

    /// These settings with the options of `other`. What belongs to this computer and its devices stays.
    pub fn with_options(&self, other: &Self) -> Self {
        let kept = self.clone();
        Self {
            device_name: kept.device_name,
            preferred_device_id: kept.preferred_device_id,
            told_version: kept.told_version,
            last_phone_ip: kept.last_phone_ip,
            saved_peers: kept.saved_peers,
            window: kept.window,
            ..other.clone()
        }
    }

    /// Hands the sound options to the audio engine.
    pub fn apply_sound(&self) {
        STATE.gain_pct.store(self.gain_pct, Ordering::Relaxed);
        STATE.noise_gate_permille.store(self.noise_gate_permille, Ordering::Relaxed);
        STATE.denoise_level.store(self.denoise_level, Ordering::Relaxed);
        STATE.keyboard_suppress.store(self.keyboard_suppress, Ordering::Relaxed);
        STATE.soft_limiter.store(self.soft_limiter, Ordering::Relaxed);
        STATE.use_iaudioclient3.store(self.use_iaudioclient3, Ordering::Relaxed);
        set_target_buffer_ms(self.target_buffer_ms);
    }

    pub fn effective_name<'a>(&'a self, hostname: &'a str) -> &'a str {
        if self.device_name.is_empty() { hostname } else { &self.device_name }
    }

    /// Moves `ip` to the front of the saved devices, keeping its known name when `name` is empty.
    pub fn remember_peer(&mut self, ip: Ipv4Addr, name: &str) {
        let known = self.saved_peers.iter().position(|p| p.ip == ip).map(|i| self.saved_peers.remove(i).name);
        let name = if name.is_empty() { known.unwrap_or_default() } else { name.to_string() };
        self.last_phone_ip = ip.to_string();
        self.saved_peers.insert(0, SavedPeer { ip, name });
        self.saved_peers.truncate(6);
        self.save();
    }

    /// Drops the saved devices whose address is one of `which`.
    pub fn forget_peers(&mut self, which: impl Fn(Ipv4Addr) -> bool) {
        self.saved_peers.retain(|p| !which(p.ip));
        if self.last_phone_ip.parse().is_ok_and(which) {
            self.last_phone_ip.clear();
        }
    }

    /// Updates the stored name of a saved device after it was renamed. Returns whether it changed.
    pub fn rename_peer(&mut self, ip: Ipv4Addr, name: &str) -> bool {
        match self.saved_peers.iter_mut().find(|p| p.ip == ip && p.name != name) {
            Some(peer) if !name.is_empty() => {
                peer.name = name.to_string();
                true
            }
            _ => false,
        }
    }
}

// ============================================================================
// Windows Registry (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`)
// ============================================================================

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
const KEY_READ: u32 = 0x20019;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hKey: isize,
        lpSubKey: *const u16,
        ulOptions: u32,
        samDesired: u32,
        phkResult: *mut isize,
    ) -> i32;
    fn RegQueryValueExW(
        hKey: isize,
        lpValueName: *const u16,
        lpReserved: *const u32,
        lpType: *mut u32,
        lpData: *mut u8,
        lpcbData: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hKey: isize,
        lpValueName: *const u16,
        Reserved: u32,
        dwType: u32,
        lpData: *const u8,
        cbData: u32,
    ) -> i32;
    fn RegDeleteValueW(hKey: isize, lpValueName: *const u16) -> i32;
    fn RegCreateKeyExW(
        hKey: isize,
        lpSubKey: *const u16,
        Reserved: u32,
        lpClass: *const u16,
        dwOptions: u32,
        samDesired: u32,
        lpSecurityAttributes: *const u8,
        phkResult: *mut isize,
        lpdwDisposition: *mut u32,
    ) -> i32;
    fn RegDeleteTreeW(hKey: isize, lpSubKey: *const u16) -> i32;
    fn RegCloseKey(hKey: isize) -> i32;
}

fn wide_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "Soundlink";
const UNINSTALL_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Soundlink";

/// Lists the installed `exe` among the installed apps of Windows.
pub fn register_installed_app(exe: &Path, dir: &Path) -> Result<(), String> {
    let (path, size) = (exe.display(), std::fs::metadata(exe).map_or(0, |m| m.len()));
    let uninstall = format!("\"{path}\" --uninstall");
    let texts = [
        ("DisplayName", "Soundlink".to_string()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").to_string()),
        ("DisplayIcon", format!("{path},0")),
        ("Publisher", "Soundlink".to_string()),
        ("InstallLocation", dir.display().to_string()),
        ("QuietUninstallString", uninstall.clone()),
        ("UninstallString", uninstall),
    ];
    let numbers = [("EstimatedSize", size.div_ceil(1024) as u32), ("NoModify", 1), ("NoRepair", 1)];
    unsafe {
        let mut hkey: isize = 0;
        let key = wide_null(UNINSTALL_KEY_PATH);
        let rc = RegCreateKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, null(), 0, KEY_SET_VALUE, null(), &mut hkey, null_mut());
        if rc != 0 {
            return Err(format!("RegCreateKeyExW failed ({rc})"));
        }
        let mut result = 0;
        for (name, text) in &texts {
            let data = wide_null(text);
            result |= RegSetValueExW(hkey, wide_null(name).as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32);
        }
        for (name, number) in &numbers {
            result |= RegSetValueExW(hkey, wide_null(name).as_ptr(), 0, REG_DWORD, (number as *const u32).cast(), 4);
        }
        RegCloseKey(hkey);
        if result == 0 { Ok(()) } else { Err("RegSetValueExW failed".to_string()) }
    }
}

pub fn unregister_installed_app() {
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide_null(UNINSTALL_KEY_PATH).as_ptr()); }
}

pub fn is_windows_startup_enabled() -> bool {
    run_value_exists(RUN_VALUE_NAME)
}

fn delete_run_value(name: &str) -> Result<(), String> {
    unsafe {
        let mut hkey: isize = 0;
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, wide_null(RUN_KEY_PATH).as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if rc != 0 {
            return Err(format!("RegOpenKeyExW failed ({rc})"));
        }
        let rc = RegDeleteValueW(hkey, wide_null(name).as_ptr());
        RegCloseKey(hkey);
        // ERROR_FILE_NOT_FOUND (2) is fine if already absent
        if rc == 0 || rc == 2 { Ok(()) } else { Err(format!("RegDeleteValueW failed ({rc})")) }
    }
}

/// Whether Windows apps are set to dark mode.
pub fn windows_prefers_dark() -> bool {
    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    unsafe {
        let mut hkey: isize = 0;
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide_null(PERSONALIZE).as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let (mut light, mut cb) = (1u32, 4u32);
        let rc = RegQueryValueExW(
            hkey,
            wide_null("AppsUseLightTheme").as_ptr(),
            null(),
            null_mut(),
            (&mut light as *mut u32).cast(),
            &mut cb,
        );
        RegCloseKey(hkey);
        rc == 0 && light == 0
    }
}

fn run_value_exists(name: &str) -> bool {
    unsafe {
        let mut hkey: isize = 0;
        let sub = wide_null(RUN_KEY_PATH);
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let val = wide_null(name);
        let mut cb: u32 = 0;
        let rc = RegQueryValueExW(hkey, val.as_ptr(), null(), null_mut(), null_mut(), &mut cb);
        RegCloseKey(hkey);
        rc == 0 && cb > 0
    }
}

pub fn set_windows_startup(enabled: bool, start_minimized: bool) -> Result<(), String> {
    if !enabled {
        return delete_run_value(RUN_VALUE_NAME);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    set_windows_startup_for(&exe, start_minimized)
}

pub fn set_windows_startup_for(exe: &Path, start_minimized: bool) -> Result<(), String> {
    unsafe {
        let mut hkey: isize = 0;
        let sub = wide_null(RUN_KEY_PATH);
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if rc != 0 {
            return Err(format!("RegOpenKeyExW failed ({rc})"));
        }
        let exe = exe.display();
        let cmd = if start_minimized { format!("\"{exe}\" --tray") } else { format!("\"{exe}\"") };
        let wcmd = wide_null(&cmd);
        let rc = RegSetValueExW(
            hkey,
            wide_null(RUN_VALUE_NAME).as_ptr(),
            0,
            REG_SZ,
            wcmd.as_ptr() as *const u8,
            (wcmd.len() * 2) as u32,
        );
        RegCloseKey(hkey);
        if rc == 0 { Ok(()) } else { Err(format!("RegSetValueExW failed ({rc})")) }
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// Detects the Windows UI language natively (`LANG_KOREAN = 0x12`).
pub fn detect_windows_ui_lang() -> Lang {
    let primary = unsafe { GetUserDefaultUILanguage() } & 0x03FF;
    if primary == 0x0012 {
        Lang::Ko
    } else {
        Lang::En
    }
}

#[allow(dead_code)]
fn _keep_cvoid_used(_: *const c_void) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_peers_keep_names_and_read_the_old_format() {
        let ip = Ipv4Addr::new(192, 168, 0, 47);
        assert_eq!(parse_saved_peer("192.168.0.47"), Some(SavedPeer { ip, name: String::new() }));
        assert_eq!(parse_saved_peer(" 192.168.0.47|거실 폰"), Some(SavedPeer { ip, name: "거실 폰".into() }));
        assert_eq!(parse_saved_peer(""), None);
    }

    #[test]
    fn the_computer_itself_is_not_a_saved_device() {
        let phone = Ipv4Addr::new(192, 168, 0, 47);
        let own = [Ipv4Addr::new(192, 168, 0, 26), Ipv4Addr::LOCALHOST];
        let saved = |ip| SavedPeer { ip, name: String::new() };
        let mut cfg = AppConfig { saved_peers: vec![saved(own[0]), saved(phone), saved(own[1])], ..AppConfig::default() };
        cfg.last_phone_ip = own[0].to_string();
        cfg.forget_peers(|ip| own.contains(&ip));
        assert_eq!(cfg.saved_peers, [saved(phone)]);
        assert!(cfg.last_phone_ip.is_empty());
    }

    #[test]
    fn a_reset_keeps_the_devices_and_nothing_else() {
        let phone = SavedPeer { ip: Ipv4Addr::new(192, 168, 0, 47), name: "Pixel 10".into() };
        let mine = AppConfig {
            device_name: "Studio".into(),
            preferred_device_id: "cable".into(),
            last_phone_ip: "192.168.0.47".into(),
            saved_peers: vec![phone.clone()],
            window: Some((-900, 40)),
            port: 50_000,
            pin: 1234,
            gain_pct: 250,
            lang: LangPref::En,
            mute_shortcut: None,
            ..AppConfig::default()
        };
        let reset = mine.with_options(&AppConfig::default());
        assert_eq!((reset.device_name.as_str(), reset.preferred_device_id.as_str()), ("Studio", "cable"));
        assert_eq!((reset.saved_peers, reset.window), (vec![phone], Some((-900, 40))));
        let default = AppConfig::default();
        assert_eq!((reset.port, reset.pin, reset.gain_pct), (default.port, default.pin, default.gain_pct));
        assert_eq!((reset.lang, reset.mute_shortcut), (default.lang, default.mute_shortcut));
    }

    #[test]
    fn device_names_cannot_break_the_settings_file() {
        assert_eq!(normalize_device_name("  Studio\r\npin=0 "), "Studiopin=0");
        assert_eq!(normalize_device_name("A,B|C"), "ABC");
    }
}
