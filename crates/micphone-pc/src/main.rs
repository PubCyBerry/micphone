//! MicPhone Windows Native Receiver (`micphone-pc.exe`).
//!
//! Zero external crate dependencies. Supports:
//! - Native Win32 GUI + System Tray (default when launched without `--cli`)
//! - Headless ultra-low-footprint CLI mode (`--cli`)
//! - Diagnostics & WASAPI virtual loopback probe (`--doctor`, `--devices`)
//! - Local user install / uninstall (`--install`, `--uninstall`)

mod gui_win32;
mod net;
mod tailscale;
mod wasapi;

use std::process::Command;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use micphone_core::asm_dsp::has_x86_64_avx2;
use micphone_core::protocol::DEFAULT_UDP_PORT;
use net::{
    client_connected, run_udp_receiver, seed_tailscale_peers, set_target_buffer_ms, JITTER_RING,
    SAMPLE_RATE, STATE,
};
use tailscale::query_tailscale;
use wasapi::{enumerate_output_devices, probe_virtual_loopback, run_wasapi_render_loop};

fn print_help() {
    println!(
        "\
MicPhone PC Receiver v0.2.0 (Zero-Dep Rust + x86_64 SSE2 Assembly + WASAPI)

USAGE:
  micphone-pc.exe [OPTIONS]

MODES:
  (default)          Launch native Win32 control window + system tray (~2 MB RAM)
  --cli              Run headless console daemon (~1.4 MB RAM, 0% GUI overhead)
  --tray             Start minimized directly in the Windows system tray
  --devices          List active WASAPI output endpoints and paired virtual mics
  --doctor           Verify Tailscale IP, virtual audio cable, and WASAPI loopback
  --install          Install to %LOCALAPPDATA%\\MicPhone and create Start Menu shortcut
  --uninstall        Remove installed binary and Start Menu shortcut

OPTIONS:
  --port <PORT>      UDP listen port (default: {DEFAULT_UDP_PORT})
  --pin <DIGITS>     Optional numeric PIN (1..99999999) for packet authentication
  --device <QUERY>   Select output device by index or name substring
  --buffer-ms <MS>   Target jitter buffer in ms (10..200, default: 25)
  --gain <PCT>       Initial output gain percent (10..300, default: 100)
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
                "MicPhone requires Windows 10 or newer (detected Windows {}.{} build {}).",
                info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
            ));
        }
        Ok((info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber))
    }
}

fn cmd_doctor() -> i32 {
    println!("\n=== MicPhone Native Diagnostics (Rust + AVX2/SSE2 + Win10+ IAudioClient3) ===\n");
    if let Ok((maj, min, build)) = check_windows_10_or_newer() {
        let simd = if has_x86_64_avx2() {
            "x86_64 AVX2 (256-bit YMM) + SSE2"
        } else {
            "x86_64 SSE2 (128-bit XMM)"
        };
        println!("[OK]   OS & SIMD:      Windows {maj}.{min} (Build {build}) | {simd}");
    }
    let ts = query_tailscale();
    match ts.local_ip {
        Some(ip) => {
            println!("[OK]   Tailscale Host: {} ({ip})", ts.hostname);
            if !ts.peers.is_empty() {
                println!("[OK]   Tailscale Peers:");
                for p in &ts.peers {
                    println!(
                        "         - {} ({}, {}, {})",
                        p.name,
                        p.os,
                        p.ip,
                        if p.online { "online" } else { "offline" }
                    );
                }
            }
        }
        None => {
            println!("[WARN] Could not detect Tailscale IPv4. Ensure Tailscale is connected.");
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

fn cmd_install() -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        eprintln!("Failed to locate current executable.");
        return 1;
    };
    let Ok(local_app) = std::env::var("LOCALAPPDATA") else {
        eprintln!("LOCALAPPDATA not set.");
        return 1;
    };
    let Ok(appdata) = std::env::var("APPDATA") else {
        eprintln!("APPDATA not set.");
        return 1;
    };

    let install_dir = std::path::Path::new(&local_app).join("MicPhone");
    if let Err(e) = std::fs::create_dir_all(&install_dir) {
        eprintln!("Failed to create {}: {e}", install_dir.display());
        return 1;
    }
    let dst_exe = install_dir.join("micphone-pc.exe");
    if exe != dst_exe {
        if let Err(e) = std::fs::copy(&exe, &dst_exe) {
            eprintln!("Failed to copy binary to {}: {e}", dst_exe.display());
            return 1;
        }
    }

    let shortcut = std::path::Path::new(&appdata)
        .join(r"Microsoft\Windows\Start Menu\Programs\MicPhone.lnk");
    let ps_cmd = format!(
        "$s=(New-Object -COM WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Description='MicPhone Tailscale Wireless Mic Receiver';$s.Save()",
        shortcut.display(),
        dst_exe.display(),
        install_dir.display()
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-Command", &ps_cmd])
        .status();

    println!("Installed MicPhone PC Receiver:");
    println!("  Binary:   {}", dst_exe.display());
    println!("  Shortcut: {}", shortcut.display());
    println!("\nNote: If Windows Defender Firewall prompts on first launch, allow Private/Public networks for Tailscale UDP.");
    0
}

fn cmd_uninstall() -> i32 {
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let dir = std::path::Path::new(&local_app).join("MicPhone");
        let _ = std::fs::remove_dir_all(&dir);
        println!("Removed {}", dir.display());
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let shortcut = std::path::Path::new(&appdata)
            .join(r"Microsoft\Windows\Start Menu\Programs\MicPhone.lnk");
        let _ = std::fs::remove_file(&shortcut);
        println!("Removed {}", shortcut.display());
    }
    0
}

fn main() {
    if let Err(msg) = check_windows_10_or_newer() {
        eprintln!("{msg}");
        std::process::exit(1);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cli_mode = false;
    let mut start_tray = false;
    let mut port = DEFAULT_UDP_PORT;
    let mut pin: u32 = 0;
    let mut buffer_ms: u32 = 25;
    let mut gain_pct: u32 = 100;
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
            "--tray" => start_tray = true,
            "--port" if i + 1 < args.len() => {
                i += 1;
                port = args[i].parse().unwrap_or(DEFAULT_UDP_PORT);
            }
            "--pin" if i + 1 < args.len() => {
                i += 1;
                pin = args[i].parse().unwrap_or(0);
            }
            "--buffer-ms" if i + 1 < args.len() => {
                i += 1;
                buffer_ms = args[i].parse().unwrap_or(25);
            }
            "--gain" if i + 1 < args.len() => {
                i += 1;
                gain_pct = args[i].parse().unwrap_or(100).clamp(10, 300);
            }
            "--device" if i + 1 < args.len() => {
                i += 1;
                device_query = Some(args[i].clone());
            }
            _ => {}
        }
        i += 1;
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
    }

    STATE.port.store(port, Ordering::Relaxed);
    STATE.pin.store(pin, Ordering::Relaxed);
    STATE.gain_pct.store(gain_pct, Ordering::Relaxed);
    STATE.selected_device_idx.store(selected_idx, Ordering::Relaxed);
    set_target_buffer_ms(buffer_ms);

    let ts = query_tailscale();
    seed_tailscale_peers(&ts.peers);
    let connect_addr = match ts.local_ip {
        Some(ip) => format!("{ip}:{port}"),
        None => format!("0.0.0.0:{port}"),
    };

    let render_devices = devices.clone();
    let _audio_thread = thread::Builder::new()
        .name("micphone-wasapi".into())
        .spawn(move || run_wasapi_render_loop(render_devices))
        .expect("spawn wasapi thread");

    let host_name = ts.hostname.clone();
    let _net_thread = thread::Builder::new()
        .name("micphone-udp".into())
        .spawn(move || {
            if let Err(e) = run_udp_receiver(host_name) {
                eprintln!("[ERROR] {e}");
                STATE.running.store(false, Ordering::Release);
            }
        })
        .expect("spawn udp thread");

    if cli_mode {
        let sel = &devices[selected_idx];
        println!("============================================================");
        println!("  MicPhone PC Receiver (CLI) — Rust + SSE2 Assembly + WASAPI");
        println!("============================================================");
        println!("  Tailscale UDP Endpoint: {connect_addr}");
        println!("  Output Device:          [{}] {}", selected_idx, sel.name);
        if let Some(ref mic) = sel.paired_mic_name {
            println!("  Windows Mic Input:      {mic}");
        }
        if pin > 0 {
            println!("  PIN Auth:               {pin}");
        }
        println!("  Target Jitter Buffer:   {buffer_ms} ms");
        println!("============================================================");

        while STATE.running.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(2));
            if let Some((ip, cport, cname, transport)) = client_connected() {
                let buf_ms = (JITTER_RING.buffered_samples() * 1000) / (SAMPLE_RATE as usize);
                let rx = JITTER_RING.packets_received.load(Ordering::Relaxed);
                let lost = JITTER_RING.packets_lost.load(Ordering::Relaxed);
                let under = JITTER_RING.underruns.load(Ordering::Relaxed);
                let mode = match STATE.client_mode.load(Ordering::Relaxed) {
                    1 => "PCM16",
                    2 => "ADPCM4-Eco",
                    3 => "DTX-Silence",
                    4 => "Muted",
                    _ => "Idle",
                };
                println!(
                    "[LIVE] {cname} ({ip}:{cport}, {transport}) | {mode} | buf={buf_ms}ms | pkts={rx} lost={lost} underrun={under}"
                );
            }
        }
    } else {
        gui_win32::run_win32_gui(ts, devices, start_tray);
    }
}
