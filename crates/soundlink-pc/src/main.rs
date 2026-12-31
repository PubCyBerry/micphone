//! Soundlink Windows 10+ Native Receiver (`soundlink-pc.exe`).
//!
//! 100% pure Rust + x86_64 AVX2/SSE2 Assembly. Zero third-party Cargo crates and zero VPN/Tailscale CLI dependency.
//! Works over any IPv4 network: Wi-Fi LAN, Ethernet, USB Tethering, Tailscale, WireGuard, or direct IP.

mod config;
mod gui_win32;
mod link;
mod net;
mod net_if;
mod shortcut;
mod update;
mod wasapi;

use std::net::Ipv4Addr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use config::AppConfig;
use soundlink_core::asm_dsp::has_x86_64_avx2;
use soundlink_core::protocol::DEFAULT_UDP_PORT;
use net::{
    list_connected_sources, run_udp_receiver, seed_saved_peers, send_connect_invite,
    set_interface_broadcasts, set_local_name, set_target_buffer_ms, total_dropped_packets, STATE,
};
use net_if::query_local_network;
use wasapi::{enumerate_output_devices, probe_virtual_loopback, run_wasapi_render_loop};

#[repr(C)]
#[allow(non_snake_case)]
struct OSVERSIONINFOW {
    dwOSVersionInfoSize: u32,
    dwMajorVersion: u32,
    dwMinorVersion: u32,
    dwBuildNumber: u32,
    dwPlatformId: u32,
    szCSDVersion: [u16; 128],
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(lpVersionInformation: *mut OSVERSIONINFOW) -> i32;
}

fn check_windows_10_or_newer() -> Result<(u32, u32, u32), String> {
    unsafe {
        let mut info: OSVERSIONINFOW = core::mem::zeroed();
        info.dwOSVersionInfoSize = core::mem::size_of::<OSVERSIONINFOW>() as u32;
        if RtlGetVersion(&mut info) == 0 && info.dwMajorVersion < 10 {
            return Err(format!(
                "Soundlink requires Windows 10 or newer (detected Windows {}.{} build {}).",
                info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
            ));
        }
        Ok((info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber))
    }
}

fn print_help() {
    println!(
        "\
Soundlink PC Receiver (Zero-Dep Rust + x86_64 AVX2/SSE2 Assembly + Win10+ WASAPI)

USAGE:
  soundlink-pc.exe [OPTIONS]

MODES:
  (default)          Launch the native GUI and system tray icon
  --cli              Run headless console daemon (~2 MB RAM, 0% GUI overhead)
  --tray             Start minimized directly in the Windows system tray
  --devices          List active WASAPI output endpoints and paired virtual mics
  --doctor           Verify OS/SIMD, local IP adapters, virtual audio cable & loopback
  --install          Install to %LOCALAPPDATA%\\Soundlink and create Start Menu shortcut & installed app entry
  --uninstall        Remove installed binary, Start Menu shortcut, startup & installed app entry

OPTIONS:
  --port <PORT>      UDP listen port (default: {DEFAULT_UDP_PORT})
  --pin <DIGITS>     Optional numeric PIN for packet authentication
  --device <QUERY>   Select output device by index or name substring
  --buffer-ms <MS>   Target jitter buffer in ms (10..200)
  --gain <PCT>       Initial output gain percent (10..300)
  -h, --help         Show this help
"
    );
}

fn cmd_devices() -> i32 {
    let devs = enumerate_output_devices();
    if devs.is_empty() {
        println!("No active WASAPI audio output endpoints found.");
        return 1;
    }
    println!("\nActive WASAPI Render Endpoints (virtual mic cables prioritized):\n");
    for (i, d) in devs.iter().enumerate() {
        let tag = if d.is_virtual {
            format!(" [VIRTUAL: {}]", d.virtual_kind)
        } else {
            String::new()
        };
        println!("  [{i:>2}] {}{tag}", d.name);
        if let Some(ref mic) = d.paired_mic_name {
            println!("       -> Paired Windows Mic: {mic}");
        }
    }
    println!();
    0
}

fn cmd_doctor() -> i32 {
    println!("\n=== Soundlink Native Diagnostics (Rust + AVX2/SSE2 + Win10+ IAudioClient3) ===\n");
    if let Ok((maj, min, build)) = check_windows_10_or_newer() {
        let simd = if has_x86_64_avx2() {
            "x86_64 AVX2 (256-bit YMM) + SSE2"
        } else {
            "x86_64 SSE2 (128-bit XMM)"
        };
        println!("[OK]   OS & SIMD:      Windows {maj}.{min} (Build {build}) | {simd}");
    }

    let net_info = query_local_network();
    println!("[OK]   Device Name:    {}", AppConfig::load().effective_name(&net_info.hostname));
    if net_info.interfaces.is_empty() {
        println!("[WARN] No active IPv4 network adapters detected.");
    } else {
        println!("[OK]   IPv4 Adapters:");
        for iface in &net_info.interfaces {
            println!("         - {:<5} {:<15} ({})", iface.kind, iface.ip, iface.adapter_name);
        }
    }

    println!();
    let devs = enumerate_output_devices();
    let Some(best) = devs.first() else {
        println!("[FAIL] No active WASAPI output endpoints found.");
        return 1;
    };

    if !best.is_virtual {
        println!("[WARN] No virtual audio loopback cable detected.");
        println!("       Install VB-Audio Virtual Cable (https://vb-audio.com/Cable/)");
        return 1;
    }

    println!("[OK]   Virtual Render: {}", best.name);
    if let (Some(ref mic_id), Some(ref mic_name)) = (&best.paired_mic_id, &best.paired_mic_name) {
        println!("[OK]   Paired Mic:     {mic_name}");
        match probe_virtual_loopback(&best.id, mic_id) {
            Ok(peak) if peak > 0.01 => {
                println!("[OK]   WASAPI Loopback Verified! (captured peak = {peak:.4})");
                0
            }
            Ok(peak) => {
                println!("[WARN] Loopback probe returned near-silence (peak = {peak:.4}).");
                1
            }
            Err(e) => {
                println!("[FAIL] Loopback probe error: {e}");
                1
            }
        }
    } else {
        println!("[WARN] Paired virtual capture microphone not found.");
        1
    }
}

#[link(name = "shell32")]
extern "system" {
    fn SHChangeNotify(wEventId: i32, uFlags: u32, dwItem1: *const core::ffi::c_void, dwItem2: *const core::ffi::c_void);
}

/// Makes Explorer and the taskbar drop cached icons of a replaced executable.
fn refresh_shell_icons() {
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, 0, core::ptr::null(), core::ptr::null()) }
}

fn install_dir(product: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(product))
}

fn start_menu_shortcut(product: &str) -> Option<PathBuf> {
    let programs = PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs");
    Some(programs.join(format!("{product}.lnk")))
}

fn stop_other_instances(image: &str) {
    let _ = Command::new("taskkill")
        .args(["/F", "/FI", &format!("IMAGENAME eq {image}"), "/FI", &format!("PID ne {}", std::process::id())])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    thread::sleep(Duration::from_millis(400));
}

/// Removes what a MicPhone installation left behind. Unknown files in its folders are kept.
fn remove_legacy_install() {
    if let Some(dir) = install_dir(config::LEGACY_PRODUCT).filter(|d| d.exists()) {
        stop_other_instances("micphone-pc.exe");
        let _ = std::fs::remove_file(dir.join("micphone-pc.exe"));
        let _ = std::fs::remove_dir(&dir);
        println!("  Replaced: {}", dir.display());
    }
    if let Some(lnk) = start_menu_shortcut(config::LEGACY_PRODUCT) {
        let _ = std::fs::remove_file(lnk);
    }
    config::remove_legacy_settings();
}

fn cmd_install() -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("Failed to locate current executable.");
        return 1;
    };
    let (Some(dir), Some(shortcut)) = (install_dir("Soundlink"), start_menu_shortcut("Soundlink")) else {
        eprintln!("LOCALAPPDATA or APPDATA not set.");
        return 1;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("Failed to create {}: {e}", dir.display());
        return 1;
    }
    let dst_exe = dir.join("soundlink-pc.exe");
    if exe != dst_exe {
        let copied = std::fs::copy(&exe, &dst_exe).or_else(|_| {
            stop_other_instances("soundlink-pc.exe");
            std::fs::copy(&exe, &dst_exe)
        });
        if let Err(e) = copied {
            eprintln!("Failed to copy binary to {}: {e}", dst_exe.display());
            return 1;
        }
    }

    let ps_cmd = format!(
        "$s=(New-Object -COM WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Description='Soundlink wireless microphone';$s.Save()",
        shortcut.display(),
        dst_exe.display(),
        dir.display()
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-Command", &ps_cmd])
        .status();

    println!("Installed Soundlink:");
    println!("  Binary:   {}", dst_exe.display());
    println!("  Shortcut: {}", shortcut.display());
    if let Err(e) = config::register_installed_app(&dst_exe, &dir) {
        eprintln!("Failed to add Soundlink to the installed apps of Windows: {e}");
    }
    config::migrate_legacy_settings();
    config::migrate_startup_entry(&dst_exe);
    remove_legacy_install();
    refresh_shell_icons();
    0
}

/// Windows cannot delete a running executable, so a hidden shell removes the folder once this process has exited.
fn remove_dir_after_exit(dir: &Path) -> std::io::Result<()> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("cmd.exe")
        .raw_arg(format!("/d /c \"ping -n 3 127.0.0.1 >nul & rd /s /q \"{}\"\"", dir.display()))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

fn cmd_uninstall() -> i32 {
    let _ = config::set_windows_startup(false, false);
    stop_other_instances("soundlink-pc.exe");
    if let Some(dir) = install_dir("Soundlink") {
        let running_inside = std::env::current_exe().is_ok_and(|exe| exe.starts_with(&dir));
        let removed = if running_inside { remove_dir_after_exit(&dir) } else { std::fs::remove_dir_all(&dir) };
        match removed {
            Ok(()) => println!("Removed {}", dir.display()),
            Err(e) => {
                eprintln!("Failed to remove {}: {e}", dir.display());
                return 1;
            }
        }
    }
    if let Some(shortcut) = start_menu_shortcut("Soundlink") {
        let _ = std::fs::remove_file(&shortcut);
        println!("Removed {}", shortcut.display());
    }
    config::unregister_installed_app();
    refresh_shell_icons();
    0
}

/// Waits for the replaced version to end and shows the new number in the installed apps of Windows.
fn finish_update() {
    update::finish();
    if let (Ok(exe), Some(dir)) = (std::env::current_exe(), install_dir("Soundlink")) {
        if exe.starts_with(&dir) {
            let _ = config::register_installed_app(&exe, &dir);
        }
    }
}

fn main() {
    if let Err(msg) = check_windows_10_or_newer() {
        eprintln!("{msg}");
        std::process::exit(1);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    config::migrate_legacy_settings();
    let mut cfg = AppConfig::load();
    let mut cli_mode = false;
    let mut force_tray = false;
    let mut updated = false;
    let mut device_query: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "--devices" => std::process::exit(cmd_devices()),
            "--doctor" => std::process::exit(cmd_doctor()),
            "--install" => std::process::exit(cmd_install()),
            "--uninstall" => std::process::exit(cmd_uninstall()),
            "--cli" => cli_mode = true,
            "--tray" => force_tray = true,
            update::UPDATED_ARG => updated = true,
            "--port" if i + 1 < args.len() => {
                i += 1;
                cfg.port = args[i].parse().unwrap_or(cfg.port).max(1);
            }
            "--pin" if i + 1 < args.len() => {
                i += 1;
                cfg.pin = args[i].parse().unwrap_or(cfg.pin);
            }
            "--buffer-ms" if i + 1 < args.len() => {
                i += 1;
                cfg.target_buffer_ms = args[i].parse().unwrap_or(cfg.target_buffer_ms).clamp(10, 200);
            }
            "--gain" if i + 1 < args.len() => {
                i += 1;
                cfg.gain_pct = args[i].parse().unwrap_or(cfg.gain_pct).clamp(10, 300);
            }
            "--device" if i + 1 < args.len() => {
                i += 1;
                device_query = Some(args[i].clone());
            }
            _ => {}
        }
        i += 1;
    }

    if updated {
        finish_update();
    }
    if !cli_mode && gui_win32::focus_existing_instance() {
        return;
    }

    let devices = enumerate_output_devices();
    if devices.is_empty() {
        eprintln!("No active WASAPI audio output devices available.");
        std::process::exit(1);
    }

    let mut selected_idx = 0usize;
    if let Some(ref q) = device_query {
        if let Ok(num) = q.parse::<usize>() {
            if num < devices.len() {
                selected_idx = num;
            }
        } else {
            let ql = q.to_lowercase();
            if let Some((pos, _)) = devices
                .iter()
                .enumerate()
                .find(|(_, d)| d.name.to_lowercase().contains(&ql))
            {
                selected_idx = pos;
            }
        }
    } else if !cfg.preferred_device_id.is_empty() {
        if let Some((pos, _)) = devices
            .iter()
            .enumerate()
            .find(|(_, d)| d.id == cfg.preferred_device_id)
        {
            selected_idx = pos;
        }
    }

    STATE.port.store(cfg.port, Ordering::Relaxed);
    STATE.pin.store(cfg.pin, Ordering::Relaxed);
    STATE.gain_pct.store(cfg.gain_pct, Ordering::Relaxed);
    STATE
        .noise_gate_permille
        .store(cfg.noise_gate_permille, Ordering::Relaxed);
    STATE
        .denoise_level
        .store(cfg.denoise_level, Ordering::Relaxed);
    STATE
        .keyboard_suppress
        .store(cfg.keyboard_suppress, Ordering::Relaxed);
    STATE
        .soft_limiter
        .store(cfg.soft_limiter, Ordering::Relaxed);
    STATE
        .use_iaudioclient3
        .store(cfg.use_iaudioclient3, Ordering::Relaxed);
    STATE
        .selected_device_idx
        .store(selected_idx, Ordering::Relaxed);
    set_target_buffer_ms(cfg.target_buffer_ms);

    let net_info = query_local_network();
    set_interface_broadcasts(&net_info.interfaces);
    cfg.forget_peers(|ip| net_info.is_own(ip));
    seed_saved_peers(&cfg.saved_peers);
    set_local_name(cfg.effective_name(&net_info.hostname));

    let render_devices = devices.clone();
    let _audio_thread = thread::Builder::new()
        .name("soundlink-wasapi".into())
        .spawn(move || run_wasapi_render_loop(render_devices))
        .expect("spawn wasapi thread");

    let _net_thread = thread::Builder::new()
        .name("soundlink-udp".into())
        .spawn(move || {
            if let Err(e) = run_udp_receiver() {
                eprintln!("[ERROR] {e}");
                STATE.running.store(false, Ordering::Release);
            }
        })
        .expect("spawn udp thread");

    // Auto-reconnect last known phone IP if configured
    if cfg.auto_reconnect && !cfg.last_phone_ip.is_empty() {
        if let Ok(ip) = cfg.last_phone_ip.parse::<Ipv4Addr>() {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(350));
                send_connect_invite(ip, true);
            });
        }
    }

    if cli_mode {
        let sel = &devices[selected_idx];
        println!("============================================================");
        println!("  Soundlink PC Receiver (CLI) - Rust + AVX2/SSE2 + WASAPI");
        println!("============================================================");
        for iface in &net_info.interfaces {
            println!("  Listen Address ({:<5}): {}:{}", iface.kind, iface.ip, cfg.port);
        }
        println!("  Output Device:          [{}] {}", selected_idx, sel.name);
        if let Some(ref mic) = sel.paired_mic_name {
            println!("  Windows Mic Input:      {mic}");
        }
        if cfg.pin > 0 {
            println!("  PIN Auth:               {}", cfg.pin);
        }
        println!("  Target Jitter Buffer:   {} ms", cfg.target_buffer_ms);
        println!("============================================================");

        let mut shown = None;
        while STATE.running.load(Ordering::Relaxed) {
            for _ in 0..8 {
                thread::sleep(Duration::from_millis(250));
                let pairing = link::links().pairing();
                if let Some((ip, link::Pairing::Waiting(code))) = pairing.filter(|p| Some(*p) != shown) {
                    println!("[PAIR] {ip} shows a code. Allow this PC there if it is {code:06}.");
                }
                shown = pairing;
            }
            let active = list_connected_sources();
            if !active.is_empty() {
                let dropped = total_dropped_packets();
                for s in &active {
                    println!(
                        "[LIVE] {} ({}:{}, {}) | {} Hz | delay={} ms | dropped={dropped}",
                        s.name, s.ip, s.port, s.transport, s.sample_rate, s.delay_us.div_ceil(1000)
                    );
                }
            }
        }
    } else {
        gui_win32::run_win32_gui(cfg, net_info, devices, force_tray, updated);
    }
}
