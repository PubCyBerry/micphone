//! Zero-dependency persistent settings (`%APPDATA%\Soundlink\settings.ini`)
//! and Windows 10+ native On-Startup Registry integration (`HKCU\...\Run\Soundlink`).

#![allow(non_snake_case)]

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::path::PathBuf;

use soundlink_core::design::ThemeId;
use soundlink_core::i18n::{Lang, LangPref};
use soundlink_core::protocol::DEFAULT_UDP_PORT;

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub lang: LangPref,
    pub theme: ThemeId,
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
    pub last_phone_ip: String,
    pub saved_peers: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            lang: LangPref::Auto,
            theme: ThemeId::CarbonAmber,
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
            last_phone_ip: String::new(),
            saved_peers: Vec::new(),
        }
    }
}

fn config_path() -> PathBuf {
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("LOCALAPPDATA"))
        .unwrap_or_else(|_| String::from("."));
    PathBuf::from(base).join("Soundlink").join("settings.ini")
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
                    "lang" => cfg.lang = LangPref::from_str(v),
                    "theme" => cfg.theme = ThemeId::from_str(v),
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
                    "last_phone_ip" => cfg.last_phone_ip = v.trim().to_string(),
                    "saved_peers" => {
                        cfg.saved_peers = v
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .take(6)
                            .collect();
                    }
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
        let peers_csv = self.saved_peers.join(",");
        let body = format!(
            "lang={}\n\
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
             last_phone_ip={}\n\
             saved_peers={}\n",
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
            self.last_phone_ip,
            peers_csv
        );
        let _ = std::fs::write(p, body);
    }

    pub fn remember_peer_ip(&mut self, ip: &str) {
        let s = ip.trim().to_string();
        if s.is_empty() {
            return;
        }
        self.last_phone_ip = s.clone();
        self.saved_peers.retain(|x| x != &s);
        self.saved_peers.insert(0, s);
        self.saved_peers.truncate(6);
        self.save();
    }
}

// ============================================================================
// Windows Registry (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`)
// ============================================================================

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
const KEY_READ: u32 = 0x20019;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;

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
    fn RegCloseKey(hKey: isize) -> i32;
}

fn wide_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "Soundlink";

pub fn is_windows_startup_enabled() -> bool {
    unsafe {
        let mut hkey: isize = 0;
        let sub = wide_null(RUN_KEY_PATH);
        if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let val = wide_null(RUN_VALUE_NAME);
        let mut cb: u32 = 0;
        let rc = RegQueryValueExW(hkey, val.as_ptr(), null(), null_mut(), null_mut(), &mut cb);
        RegCloseKey(hkey);
        rc == 0 && cb > 0
    }
}

pub fn set_windows_startup(enabled: bool, start_minimized: bool) -> Result<(), String> {
    unsafe {
        let mut hkey: isize = 0;
        let sub = wide_null(RUN_KEY_PATH);
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if rc != 0 {
            return Err(format!("RegOpenKeyExW failed ({rc})"));
        }
        let val_name = wide_null(RUN_VALUE_NAME);
        let result = if enabled {
            let exe_path = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| String::from("soundlink-pc.exe"));
            let cmd = if start_minimized {
                format!("\"{exe_path}\" --tray")
            } else {
                format!("\"{exe_path}\"")
            };
            let wcmd = wide_null(&cmd);
            let bytes = (wcmd.len() * 2) as u32;
            let set_rc = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                wcmd.as_ptr() as *const u8,
                bytes,
            );
            if set_rc == 0 {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed ({set_rc})"))
            }
        } else {
            let del_rc = RegDeleteValueW(hkey, val_name.as_ptr());
            // ERROR_FILE_NOT_FOUND (2) is fine if already absent
            if del_rc == 0 || del_rc == 2 {
                Ok(())
            } else {
                Err(format!("RegDeleteValueW failed ({del_rc})"))
            }
        };
        RegCloseKey(hkey);
        result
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
