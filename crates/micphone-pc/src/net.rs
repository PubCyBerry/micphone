//! Shared lock-free engine state, pure IP-based LAN/USB/VPN discovery, and zero-allocation UDP receiver.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use micphone_core::adpcm;
use micphone_core::protocol::{
    build_packet, parse_packet, PacketType, AUDIO_SOURCE_UDP_PORT, DEFAULT_UDP_PORT,
    DISCOVERY_UDP_PORT, FLAG_DTX_SILENCE, FLAG_MUTED, MAX_SAMPLES_PER_PACKET, MAX_UDP_PACKET_SIZE,
};
use micphone_core::ringbuf::LockFreeJitterBuffer;

use crate::net_if::LocalInterface;

pub const SAMPLE_RATE: u32 = 48_000;

/// Static 64 KB cache-line aligned lock-free jitter buffer (zero heap allocations).
pub static JITTER_RING: LockFreeJitterBuffer = LockFreeJitterBuffer::new(1200); // 25ms @ 48kHz

#[derive(Clone, Debug)]
pub struct DiscoveredPhone {
    pub name: String,
    pub ip: Ipv4Addr,
    pub transport: &'static str,
    pub app_ready: bool,
    pub saved: bool,
    pub last_seen_ms: u64,
}

static DISCOVERED_PHONES: OnceLock<Mutex<Vec<DiscoveredPhone>>> = OnceLock::new();
static SUBNET_BROADCASTS: OnceLock<Mutex<Vec<Ipv4Addr>>> = OnceLock::new();

fn phone_registry() -> &'static Mutex<Vec<DiscoveredPhone>> {
    DISCOVERED_PHONES.get_or_init(|| Mutex::new(Vec::new()))
}

fn broadcast_registry() -> &'static Mutex<Vec<Ipv4Addr>> {
    SUBNET_BROADCASTS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn set_interface_broadcasts(ifaces: &[LocalInterface]) {
    let mut list = broadcast_registry().lock().unwrap_or_else(|e| e.into_inner());
    list.clear();
    for i in ifaces {
        if !list.contains(&i.broadcast) && i.broadcast != Ipv4Addr::BROADCAST {
            list.push(i.broadcast);
        }
    }
}

pub fn seed_saved_peers(saved_ips: &[String]) {
    let mut reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    for raw in saved_ips {
        let Ok(ip) = raw.trim().parse::<Ipv4Addr>() else {
            continue;
        };
        if let Some(existing) = reg.iter_mut().find(|d| d.ip == ip) {
            existing.saved = true;
        } else {
            reg.push(DiscoveredPhone {
                name: format!("Saved Phone ({ip})"),
                ip,
                transport: classify_transport(ip),
                app_ready: false,
                saved: true,
                last_seen_ms: 0,
            });
        }
    }
}

pub fn list_discovered_phones() -> Vec<DiscoveredPhone> {
    let now = monotonic_ms();
    let mut reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    for d in reg.iter_mut() {
        if d.last_seen_ms > 0 && now.saturating_sub(d.last_seen_ms) > 12_000 {
            d.app_ready = false;
        }
    }
    reg.sort_by_key(|d| (!d.app_ready, !d.saved));
    reg.clone()
}

pub fn classify_transport(ip: Ipv4Addr) -> &'static str {
    let oct = ip.octets();
    if oct[0] == 100 && (64..=127).contains(&oct[1]) {
        "VPN"
    } else if oct[0] == 192 && oct[1] == 168 && (oct[2] == 42 || oct[2] == 43 || oct[2] == 137) {
        "USB"
    } else if (oct[0] == 192 && oct[1] == 168)
        || oct[0] == 10
        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
    {
        "LAN"
    } else {
        "IP"
    }
}

fn note_phone_ready(ip: Ipv4Addr, name_bytes: &[u8]) {
    let raw_name = String::from_utf8_lossy(name_bytes).trim().to_string();
    let mut reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    let now = monotonic_ms();
    if let Some(d) = reg.iter_mut().find(|x| x.ip == ip) {
        if !raw_name.is_empty() {
            d.name = raw_name;
        }
        d.app_ready = true;
        d.last_seen_ms = now;
    } else {
        reg.push(DiscoveredPhone {
            name: if raw_name.is_empty() {
                format!("Phone ({ip})")
            } else {
                raw_name
            },
            ip,
            transport: classify_transport(ip),
            app_ready: true,
            saved: false,
            last_seen_ms: now,
        });
    }
}

pub struct EngineState {
    pub running: AtomicBool,
    pub port: AtomicU16,
    pub pin: AtomicU32,
    pub gain_pct: AtomicU32,
    pub target_buffer_ms: AtomicU32,
    pub noise_gate_permille: AtomicU32,
    pub soft_limiter: AtomicBool,
    pub use_iaudioclient3: AtomicBool,
    pub selected_device_idx: AtomicUsize,
    pub device_switch_seq: AtomicU32,

    pub last_peak_permille: AtomicU32,
    pub client_ip: AtomicU32,
    pub client_port: AtomicU16,
    pub client_last_seen_ms: AtomicU64,
    pub client_rtt_us: AtomicU32,
    pub client_mode: AtomicU32, // 0 = idle, 1 = PCM16, 2 = ADPCM4, 3 = DTX Silence, 4 = Muted
    pub active_wasapi_ac3: AtomicBool,
}

pub static STATE: EngineState = EngineState {
    running: AtomicBool::new(true),
    port: AtomicU16::new(DEFAULT_UDP_PORT),
    pin: AtomicU32::new(0),
    gain_pct: AtomicU32::new(100),
    target_buffer_ms: AtomicU32::new(25),
    noise_gate_permille: AtomicU32::new(0),
    soft_limiter: AtomicBool::new(true),
    use_iaudioclient3: AtomicBool::new(true),
    selected_device_idx: AtomicUsize::new(0),
    device_switch_seq: AtomicU32::new(0),

    last_peak_permille: AtomicU32::new(0),
    client_ip: AtomicU32::new(0),
    client_port: AtomicU16::new(0),
    client_last_seen_ms: AtomicU64::new(0),
    client_rtt_us: AtomicU32::new(0),
    client_mode: AtomicU32::new(0),
    active_wasapi_ac3: AtomicBool::new(false),
};

static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();
static CLIENT_NAME: OnceLock<Mutex<String>> = OnceLock::new();

#[inline]
pub fn monotonic_ms() -> u64 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[inline]
pub fn monotonic_us_u32() -> u32 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u32
}

pub fn set_target_buffer_ms(ms: u32) {
    let clamped = ms.clamp(10, 200);
    STATE.target_buffer_ms.store(clamped, Ordering::Relaxed);
    let samples = ((SAMPLE_RATE as usize) * (clamped as usize)) / 1000;
    JITTER_RING.set_target_samples(samples);
}

pub fn client_connected() -> Option<(Ipv4Addr, u16, String, &'static str)> {
    let last = STATE.client_last_seen_ms.load(Ordering::Relaxed);
    if last == 0 || monotonic_ms().saturating_sub(last) > 3500 {
        return None;
    }
    let ip_u32 = STATE.client_ip.load(Ordering::Relaxed);
    if ip_u32 == 0 {
        return None;
    }
    let ip = Ipv4Addr::from(ip_u32);
    let name = CLIENT_NAME
        .get_or_init(|| Mutex::new(String::from("Phone")))
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| String::from("Phone"));
    Some((
        ip,
        STATE.client_port.load(Ordering::Relaxed),
        name,
        classify_transport(ip),
    ))
}

/// Sends a direct IP `ConnectInvite` packet to invite a phone at `target_ip` to stream to this PC.
pub fn send_connect_invite(target_ip: Ipv4Addr, hostname: &str) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return;
    };
    let port = STATE.port.load(Ordering::Relaxed);
    let pin = STATE.pin.load(Ordering::Relaxed);
    let mut buf = [0u8; 128];
    let hb = hostname.as_bytes();
    let n = build_packet(
        PacketType::ConnectInvite,
        0,
        SAMPLE_RATE,
        port,
        1,
        monotonic_us_u32(),
        pin,
        &hb[..hb.len().min(64)],
        &mut buf,
    );
    if n > 0 {
        let _ = sock.send_to(&buf[..n], SocketAddrV4::new(target_ip, DISCOVERY_UDP_PORT));
    }
}

pub fn disconnect_active_client() {
    if let Some((ip, cport, _, _)) = client_connected() {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            let pin = STATE.pin.load(Ordering::Relaxed);
            let mut buf = [0u8; 32];
            let n = build_packet(
                PacketType::Bye,
                0,
                SAMPLE_RATE,
                0,
                0,
                monotonic_us_u32(),
                pin,
                &[],
                &mut buf,
            );
            if n > 0 {
                let _ = sock.send_to(&buf[..n], SocketAddrV4::new(ip, cport));
                let _ = sock.send_to(&buf[..n], SocketAddrV4::new(ip, DISCOVERY_UDP_PORT));
            }
        }
    }
    JITTER_RING.reset_counters_and_stream();
    STATE.client_last_seen_ms.store(0, Ordering::Relaxed);
    STATE.client_mode.store(0, Ordering::Relaxed);
    STATE.last_peak_permille.store(0, Ordering::Relaxed);
}

#[inline]
fn resample_into_48k(
    src: &[i16],
    src_rate: u32,
    dst: &mut [i16; MAX_SAMPLES_PER_PACKET * 3],
) -> usize {
    if src.is_empty() {
        return 0;
    }
    if src_rate == SAMPLE_RATE || src_rate == 0 {
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
        return n;
    }
    let out_len = (((src.len() as u64) * (SAMPLE_RATE as u64)) / (src_rate as u64))
        .max(1)
        .min(dst.len() as u64) as usize;
    let step_fp = (((src.len() as u64) << 16) / (out_len as u64)).max(1);
    let mut pos_fp: u64 = 0;
    for slot in dst.iter_mut().take(out_len) {
        let idx = ((pos_fp >> 16) as usize).min(src.len() - 1);
        let next = (idx + 1).min(src.len() - 1);
        let frac = (pos_fp & 0xFFFF) as i32;
        let s0 = src[idx] as i32;
        let s1 = src[next] as i32;
        *slot = (s0 + (((s1 - s0) * frac) >> 16)) as i16;
        pos_fp += step_fp;
    }
    out_len
}

fn broadcast_idle_beacons(sock: &UdpSocket, host_slice: &[u8], port: u16, pin: u32, seq: u32) {
    let mut pkt = [0u8; 128];
    let n = build_packet(
        PacketType::PcBeacon,
        0,
        SAMPLE_RATE,
        port,
        seq,
        monotonic_us_u32(),
        pin,
        host_slice,
        &mut pkt,
    );
    if n == 0 {
        return;
    }
    // 1. Global + per-adapter subnet broadcast (discovers Wi-Fi LAN & USB Tethering phones automatically)
    let _ = sock.send_to(
        &pkt[..n],
        SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_UDP_PORT),
    );
    let bcasts = broadcast_registry()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    for bcast in bcasts {
        let _ = sock.send_to(&pkt[..n], SocketAddrV4::new(bcast, DISCOVERY_UDP_PORT));
    }

    // 2. Direct unicast beacons to saved/recent phone IPs (works across VPN / Tailscale / routed networks
    //    without any VPN CLI dependency, and punches Windows Firewall statefully on port 48767!)
    let peers = list_discovered_phones();
    for p in peers {
        let _ = sock.send_to(&pkt[..n], SocketAddrV4::new(p.ip, DISCOVERY_UDP_PORT));
        let _ = sock.send_to(&pkt[..n], SocketAddrV4::new(p.ip, AUDIO_SOURCE_UDP_PORT));
    }
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAIoctl(
        s: usize,
        dwIoControlCode: u32,
        lpvInBuffer: *const core::ffi::c_void,
        cbInBuffer: u32,
        lpvOutBuffer: *mut core::ffi::c_void,
        cbOutBuffer: u32,
        lpcbBytesReturned: *mut u32,
        lpOverlapped: *mut core::ffi::c_void,
        lpCompletionRoutine: *const core::ffi::c_void,
    ) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
}

fn configure_win10_realtime_udp_socket(sock: &UdpSocket) {
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_RCVBUF: i32 = 0x1002;
    const IPPROTO_IP: i32 = 0;
    const IP_TOS: i32 = 3;

    unsafe {
        let raw = sock.as_raw_socket() as usize;
        let disable: u32 = 0;
        let mut bytes_ret: u32 = 0;
        let _ = WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            (&disable as *const u32).cast(),
            4,
            core::ptr::null_mut(),
            0,
            &mut bytes_ret,
            core::ptr::null_mut(),
            core::ptr::null(),
        );
        let rcv_buf: i32 = 262_144;
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, (&rcv_buf as *const i32).cast(), 4);
        let dscp_ef: i32 = 0xB8;
        let _ = setsockopt(raw, IPPROTO_IP, IP_TOS, (&dscp_ef as *const i32).cast(), 4);
    }
}

pub fn run_udp_receiver(hostname: String) -> Result<(), String> {
    let port = STATE.port.load(Ordering::Relaxed);
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    let sock =
        UdpSocket::bind(bind_addr).map_err(|e| format!("Failed to bind UDP {bind_addr}: {e}"))?;
    configure_win10_realtime_udp_socket(&sock);
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));

    let mut rx_buf = [0u8; MAX_UDP_PACKET_SIZE + 64];
    let mut tx_buf = [0u8; 128];
    let mut pcm_scratch = [0i16; MAX_SAMPLES_PER_PACKET];
    let mut resampled_scratch = [0i16; MAX_SAMPLES_PER_PACKET * 3];
    let host_bytes = hostname.as_bytes();
    let host_slice = &host_bytes[..host_bytes.len().min(64)];
    let mut last_beacon_ms: u64 = 0;
    let mut beacon_seq: u32 = 1;

    while STATE.running.load(Ordering::Relaxed) {
        if client_connected().is_none() {
            let now = monotonic_ms();
            if last_beacon_ms == 0 || now.saturating_sub(last_beacon_ms) >= 2500 {
                last_beacon_ms = now.max(1);
                let pin = STATE.pin.load(Ordering::Relaxed);
                broadcast_idle_beacons(&sock, host_slice, port, pin, beacon_seq);
                beacon_seq = beacon_seq.wrapping_add(1);
            }
        }

        let (len, src_addr) = match sock.recv_from(&mut rx_buf) {
            Ok(v) => v,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if client_connected().is_none() {
                    STATE.last_peak_permille.store(0, Ordering::Relaxed);
                    STATE.client_mode.store(0, Ordering::Relaxed);
                }
                continue;
            }
            Err(_) => continue,
        };

        let expected_pin = STATE.pin.load(Ordering::Relaxed);
        let (hdr, payload) = match parse_packet(&rx_buf[..len], expected_pin) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };

        let src_v4 = match src_addr {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => continue,
        };

        match hdr.pkt_type {
            PacketType::DiscoverReq => {
                note_phone_ready(*src_v4.ip(), payload);
                let n = build_packet(
                    PacketType::DiscoverResp,
                    0,
                    SAMPLE_RATE,
                    port,
                    hdr.seq,
                    monotonic_us_u32(),
                    expected_pin,
                    host_slice,
                    &mut tx_buf,
                );
                if n > 0 {
                    let _ = sock.send_to(&tx_buf[..n], src_addr);
                }
                continue;
            }
            PacketType::PhoneReady => {
                note_phone_ready(*src_v4.ip(), payload);
                continue;
            }
            _ => {}
        }

        STATE.client_ip.store(u32::from(*src_v4.ip()), Ordering::Relaxed);
        STATE.client_port.store(src_v4.port(), Ordering::Relaxed);
        STATE.client_last_seen_ms.store(monotonic_ms(), Ordering::Relaxed);

        match hdr.pkt_type {
            PacketType::Hello => {
                if !payload.is_empty() {
                    let cname = String::from_utf8_lossy(payload).trim().to_string();
                    note_phone_ready(*src_v4.ip(), payload);
                    if let Ok(mut g) = CLIENT_NAME
                        .get_or_init(|| Mutex::new(String::from("Phone")))
                        .lock()
                    {
                        if !cname.is_empty() {
                            *g = cname;
                        }
                    }
                }
                JITTER_RING.reset_counters_and_stream();
                let n = build_packet(
                    PacketType::Welcome,
                    0,
                    SAMPLE_RATE,
                    0,
                    hdr.seq,
                    hdr.timestamp_us,
                    expected_pin,
                    host_slice,
                    &mut tx_buf,
                );
                if n > 0 {
                    let _ = sock.send_to(&tx_buf[..n], src_addr);
                }
            }
            PacketType::Ping => {
                if hdr.sample_count > 0 {
                    STATE
                        .client_rtt_us
                        .store((hdr.sample_count as u32) * 100, Ordering::Relaxed);
                }
                let n = build_packet(
                    PacketType::Pong,
                    if JITTER_RING.is_muted() { FLAG_MUTED } else { 0 },
                    SAMPLE_RATE,
                    0,
                    hdr.seq,
                    hdr.timestamp_us,
                    expected_pin,
                    &[],
                    &mut tx_buf,
                );
                if n > 0 {
                    let _ = sock.send_to(&tx_buf[..n], src_addr);
                }
            }
            PacketType::Heartbeat => {
                if (hdr.flags & FLAG_MUTED) != 0 {
                    STATE.client_mode.store(4, Ordering::Relaxed);
                } else if (hdr.flags & FLAG_DTX_SILENCE) != 0 {
                    STATE.client_mode.store(3, Ordering::Relaxed);
                }
                JITTER_RING.mark_dtx_silence();
                STATE.last_peak_permille.store(0, Ordering::Relaxed);
            }
            PacketType::Bye => {
                JITTER_RING.reset_counters_and_stream();
                STATE.client_last_seen_ms.store(0, Ordering::Relaxed);
                STATE.client_mode.store(0, Ordering::Relaxed);
                STATE.last_peak_permille.store(0, Ordering::Relaxed);
            }
            PacketType::AudioPcm16 => {
                if (hdr.flags & FLAG_MUTED) != 0 {
                    STATE.client_mode.store(4, Ordering::Relaxed);
                    JITTER_RING.mark_dtx_silence();
                    continue;
                }
                let count = (hdr.sample_count as usize)
                    .min(payload.len() / 2)
                    .min(MAX_SAMPLES_PER_PACKET);
                for i in 0..count {
                    pcm_scratch[i] = i16::from_le_bytes([payload[i * 2], payload[i * 2 + 1]]);
                }
                let out_n =
                    resample_into_48k(&pcm_scratch[..count], hdr.sample_rate, &mut resampled_scratch);
                JITTER_RING.push_frame(&resampled_scratch[..out_n], hdr.seq);
                STATE.client_mode.store(1, Ordering::Relaxed);
            }
            PacketType::AudioAdpcm4 => {
                if (hdr.flags & FLAG_MUTED) != 0 {
                    STATE.client_mode.store(4, Ordering::Relaxed);
                    JITTER_RING.mark_dtx_silence();
                    continue;
                }
                let count = (hdr.sample_count as usize).min(MAX_SAMPLES_PER_PACKET);
                let dec = adpcm::decode_block(payload, count, &mut pcm_scratch);
                if dec > 0 {
                    let out_n = resample_into_48k(
                        &pcm_scratch[..dec],
                        hdr.sample_rate,
                        &mut resampled_scratch,
                    );
                    JITTER_RING.push_frame(&resampled_scratch[..out_n], hdr.seq);
                    STATE.client_mode.store(2, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }

    Ok(())
}
