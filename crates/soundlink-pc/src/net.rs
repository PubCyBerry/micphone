//! Lock-free 4-channel multi-device UDP receiver & audio mixer for Windows 10+.
//!
//! Supports all topologies seamlessly:
//! - 1 PC <- 1 Phone
//! - 1 PC <- 2..4 Phones / Tablets simultaneously (lock-free per-source jitter rings mixed in real time)
//! - Continuous multi-interface IPv4 discovery even while devices are actively streaming

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use soundlink_core::adpcm;
use soundlink_core::latency::encode_delay;
use soundlink_core::protocol::{
    build_packet, clip_device_name, parse_packet, PacketType, ParseError, AUDIO_SOURCE_UDP_PORT, DEFAULT_UDP_PORT,
    DISCOVERY_UDP_PORT, FLAG_DTX_SILENCE, FLAG_MUTED, FLAG_PAIRING, HEADER_SIZE, MAX_SAMPLES_PER_PACKET,
    MAX_UDP_PACKET_SIZE,
};
use soundlink_core::ringbuf::LockFreeJitterBuffer;
use soundlink_core::secure::{self, COMMITMENT_SIZE};

use crate::config::{normalize_device_name, SavedPeer};
use crate::link::{links, Opened};
use crate::net_if::LocalInterface;

pub const SAMPLE_RATE: u32 = 48_000;
pub const MAX_REMOTE_SOURCES: usize = 4;

/// Lock-free per-device receiver slot (zero heap allocations on the audio or UDP hot paths).
pub struct RemoteSourceSlot {
    pub ring: LockFreeJitterBuffer,
    pub ip: AtomicU32,
    pub port: AtomicU16,
    pub last_seen_ms: AtomicU64,
    /// Microseconds from the microphone of the phone to the output of this PC, 0 while it is unknown.
    pub delay_us: AtomicU32,
    /// What to add to the clock of the phone to get the clock of this PC.
    clock_difference: AtomicU32,
    clock_known: AtomicBool,
    pub mode: AtomicU32, // 0=idle, 1=PCM16, 2=ADPCM4, 3=DTX, 4=Muted
    pub sample_rate: AtomicU32,
    pub muted: AtomicBool,
    pub peak_permille: AtomicU32,
}

impl RemoteSourceSlot {
    const fn new() -> Self {
        Self {
            ring: LockFreeJitterBuffer::new(1200), // 25 ms @ 48 kHz
            ip: AtomicU32::new(0),
            port: AtomicU16::new(0),
            last_seen_ms: AtomicU64::new(0),
            delay_us: AtomicU32::new(0),
            clock_difference: AtomicU32::new(0),
            clock_known: AtomicBool::new(false),
            mode: AtomicU32::new(0),
            sample_rate: AtomicU32::new(SAMPLE_RATE),
            muted: AtomicBool::new(false),
            peak_permille: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn is_active(&self, now_ms: u64) -> bool {
        let last = self.last_seen_ms.load(Ordering::Relaxed);
        last != 0 && self.ip.load(Ordering::Relaxed) != 0 && now_ms.saturating_sub(last) <= 3500
    }

    /// The time on this PC at which the phone captured something at `phone_us`.
    fn captured_us(&self, phone_us: u32) -> Option<u32> {
        let known = self.clock_known.load(Ordering::Relaxed);
        known.then(|| phone_us.wrapping_add(self.clock_difference.load(Ordering::Relaxed)))
    }

    /// Forgets everything about the sound so far. The phone starts over.
    fn restart(&self) {
        self.ring.reset_counters_and_stream();
        self.delay_us.store(0, Ordering::Relaxed);
        self.clock_known.store(false, Ordering::Relaxed);
    }

    pub fn clear(&self) {
        self.restart();
        self.last_seen_ms.store(0, Ordering::Relaxed);
        self.ip.store(0, Ordering::Relaxed);
        self.port.store(0, Ordering::Relaxed);
        self.mode.store(0, Ordering::Relaxed);
        self.peak_permille.store(0, Ordering::Relaxed);
        self.muted.store(false, Ordering::Relaxed);
    }
}

/// Static lock-free 4-channel remote microphone bank (mixed seamlessly on WASAPI thread).
pub static SOURCES: [RemoteSourceSlot; MAX_REMOTE_SOURCES] = [
    RemoteSourceSlot::new(),
    RemoteSourceSlot::new(),
    RemoteSourceSlot::new(),
    RemoteSourceSlot::new(),
];

static SOURCE_NAMES: OnceLock<Mutex<[String; MAX_REMOTE_SOURCES]>> = OnceLock::new();

fn source_names() -> &'static Mutex<[String; MAX_REMOTE_SOURCES]> {
    SOURCE_NAMES.get_or_init(|| {
        Mutex::new([
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ])
    })
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct ConnectedSourceInfo {
    pub slot: usize,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub name: String,
    pub transport: &'static str,
    pub delay_us: u32,
    pub mode: u32,
    pub sample_rate: u32,
    pub muted: bool,
    pub peak_permille: u32,
}

#[derive(Clone, Debug)]
pub struct DiscoveredPhone {
    pub name: String,
    pub ip: Ipv4Addr,
    pub transport: &'static str,
    pub app_ready: bool,
    pub saved: bool,
    /// Runs a release that this one cannot talk to.
    pub outdated: bool,
    pub last_seen_ms: u64,
}

static LOCAL_NAME: Mutex<String> = Mutex::new(String::new());

/// Sets the name this PC announces. Beacons and replies pick it up immediately.
pub fn set_local_name(name: &str) {
    *LOCAL_NAME.lock().unwrap_or_else(|e| e.into_inner()) = clip_device_name(name).to_string();
}

fn local_name() -> String {
    LOCAL_NAME.lock().unwrap_or_else(|e| e.into_inner()).clone()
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

/// A phone that has not answered for this long is not on the network.
const PHONE_GONE_MS: u64 = 12_000;

/// Marks the phones of `saved` on the list. One that was saved before leaves it, unless it is on the network.
pub fn set_saved_peers(saved: &[SavedPeer]) {
    let now = monotonic_ms();
    let mut reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.retain_mut(|d| {
        let was_saved = core::mem::replace(&mut d.saved, saved.iter().any(|p| p.ip == d.ip));
        d.saved || !was_saved || d.last_seen_ms > 0 && now.saturating_sub(d.last_seen_ms) <= PHONE_GONE_MS
    });
    for peer in saved {
        if !reg.iter().any(|d| d.ip == peer.ip) {
            reg.push(DiscoveredPhone {
                name: peer.name.clone(),
                ip: peer.ip,
                transport: classify_transport(peer.ip),
                app_ready: false,
                saved: true,
                outdated: false,
                last_seen_ms: 0,
            });
        }
    }
}

pub fn list_discovered_phones() -> Vec<DiscoveredPhone> {
    let now = monotonic_ms();
    let mut reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    for d in reg.iter_mut() {
        if d.last_seen_ms > 0 && now.saturating_sub(d.last_seen_ms) > PHONE_GONE_MS {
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
    note_phone(ip, name_bytes, false);
}

fn note_phone(ip: Ipv4Addr, name_bytes: &[u8], outdated: bool) {
    let name = normalize_device_name(&String::from_utf8_lossy(name_bytes));
    if !name.is_empty() {
        let ip_u32 = u32::from(ip);
        if let Some(idx) = SOURCES.iter().position(|s| s.ip.load(Ordering::Relaxed) == ip_u32) {
            source_names().lock().unwrap_or_else(|e| e.into_inner())[idx] = name.clone();
        }
    }
    let mut reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    let now = monotonic_ms();
    if let Some(d) = reg.iter_mut().find(|x| x.ip == ip) {
        if !name.is_empty() {
            d.name = name;
        }
        d.app_ready = !outdated;
        d.outdated = outdated;
        d.last_seen_ms = now;
    } else {
        reg.push(DiscoveredPhone {
            name,
            ip,
            transport: classify_transport(ip),
            app_ready: !outdated,
            saved: false,
            outdated,
            last_seen_ms: now,
        });
    }
}

fn lookup_known_name(ip: Ipv4Addr) -> String {
    let reg = phone_registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.iter().find(|x| x.ip == ip).map(|d| d.name.clone()).unwrap_or_default()
}

/// Finds or allocates a lock-free mixer slot for `ip` (reusing stale/inactive slots cleanly).
fn acquire_slot_for(ip: Ipv4Addr, now: u64) -> usize {
    let ip_u32 = u32::from(ip);
    // 1. Existing slot for same IP
    for (idx, s) in SOURCES.iter().enumerate() {
        if s.ip.load(Ordering::Relaxed) == ip_u32 {
            return idx;
        }
    }
    // 2. First inactive/empty slot
    for (idx, s) in SOURCES.iter().enumerate() {
        if !s.is_active(now) {
            s.clear();
            s.ip.store(ip_u32, Ordering::Relaxed);
            if let Ok(mut names) = source_names().lock() {
                names[idx] = lookup_known_name(ip);
            }
            return idx;
        }
    }
    // 3. Evict oldest active slot if all 4 slots are busy
    let mut oldest_idx = 0usize;
    let mut oldest_ts = u64::MAX;
    for (idx, s) in SOURCES.iter().enumerate() {
        let ts = s.last_seen_ms.load(Ordering::Relaxed);
        if ts < oldest_ts {
            oldest_ts = ts;
            oldest_idx = idx;
        }
    }
    SOURCES[oldest_idx].clear();
    SOURCES[oldest_idx].ip.store(ip_u32, Ordering::Relaxed);
    if let Ok(mut names) = source_names().lock() {
        names[oldest_idx] = lookup_known_name(ip);
    }
    oldest_idx
}

pub struct EngineState {
    pub running: AtomicBool,
    pub master_muted: AtomicBool,
    pub port: AtomicU16,
    pub pin: AtomicU32,
    pub gain_pct: AtomicU32,
    pub target_buffer_ms: AtomicU32,
    pub noise_gate_permille: AtomicU32,
    pub denoise_level: AtomicU8, // 0=Off, 1=Balanced, 2=Strong
    pub keyboard_suppress: AtomicBool,
    pub soft_limiter: AtomicBool,
    pub use_iaudioclient3: AtomicBool,
    pub selected_device_idx: AtomicUsize,
    pub device_switch_seq: AtomicU32,

    pub last_peak_permille: AtomicU32,
    pub active_wasapi_ac3: AtomicBool,
}

pub static STATE: EngineState = EngineState {
    running: AtomicBool::new(true),
    master_muted: AtomicBool::new(false),
    port: AtomicU16::new(DEFAULT_UDP_PORT),
    pin: AtomicU32::new(0),
    gain_pct: AtomicU32::new(100),
    target_buffer_ms: AtomicU32::new(25),
    noise_gate_permille: AtomicU32::new(0),
    denoise_level: AtomicU8::new(1),
    keyboard_suppress: AtomicBool::new(true),
    soft_limiter: AtomicBool::new(true),
    use_iaudioclient3: AtomicBool::new(true),
    selected_device_idx: AtomicUsize::new(0),
    device_switch_seq: AtomicU32::new(0),

    last_peak_permille: AtomicU32::new(0),
    active_wasapi_ac3: AtomicBool::new(false),
};

static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
pub fn monotonic_ms() -> u64 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[inline]
pub fn monotonic_us_u32() -> u32 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u32
}

pub fn set_target_buffer_ms(ms: u32) {
    let clamped = ms.clamp(5, 200);
    STATE.target_buffer_ms.store(clamped, Ordering::Relaxed);
    let samples = ((SAMPLE_RATE as usize) * (clamped as usize)) / 1000;
    for s in &SOURCES {
        s.ring.set_target_samples(samples);
    }
}

pub fn reset_all_source_rings() {
    for s in &SOURCES {
        s.ring.reset_counters_and_stream();
    }
}

pub fn total_dropped_packets() -> u64 {
    let mut sum = 0u64;
    for s in &SOURCES {
        sum += s.ring.packets_lost.load(Ordering::Relaxed) as u64;
    }
    sum
}

pub fn list_connected_sources() -> Vec<ConnectedSourceInfo> {
    let now = monotonic_ms();
    let names = source_names().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for (idx, s) in SOURCES.iter().enumerate() {
        if !s.is_active(now) {
            continue;
        }
        let ip = Ipv4Addr::from(s.ip.load(Ordering::Relaxed));
        out.push(ConnectedSourceInfo {
            slot: idx,
            ip,
            port: s.port.load(Ordering::Relaxed),
            name: names[idx].clone(),
            transport: classify_transport(ip),
            delay_us: s.delay_us.load(Ordering::Relaxed),
            mode: s.mode.load(Ordering::Relaxed),
            sample_rate: s.sample_rate.load(Ordering::Relaxed),
            muted: s.muted.load(Ordering::Relaxed),
            peak_permille: s.peak_permille.load(Ordering::Relaxed),
        });
    }
    out
}

pub fn toggle_source_mute(ip: Ipv4Addr) {
    let ip_u32 = u32::from(ip);
    for s in &SOURCES {
        if s.ip.load(Ordering::Relaxed) == ip_u32 {
            let next = !s.muted.load(Ordering::Relaxed);
            s.muted.store(next, Ordering::Relaxed);
            break;
        }
    }
}

pub fn disconnect_source_by_ip(ip: Ipv4Addr) {
    let ip_u32 = u32::from(ip);
    let Some(slot) = SOURCES.iter().find(|s| s.ip.load(Ordering::Relaxed) == ip_u32) else { return };
    let to = SocketAddrV4::new(ip, slot.port.load(Ordering::Relaxed));
    let mut links = links();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        // Nothing confirms it, so a second one covers a lost packet.
        for _ in 0..2 {
            let mut buf = [0u8; 64];
            let n = build_packet(PacketType::Bye, 0, SAMPLE_RATE, 0, 0, monotonic_us_u32(), &[], &mut buf);
            let n = links.seal(ip, &mut buf, n);
            if n > 0 {
                let _ = sock.send_to(&buf[..n], to);
            }
        }
    }
    links.forget(ip);
    slot.clear();
}

/// Applies a new PIN. Connected phones have to prove that they know it.
pub fn set_pin(pin: u32) {
    if STATE.pin.swap(pin, Ordering::Relaxed) != pin {
        links().forget_all();
    }
}

pub fn disconnect_all_sources() {
    let active = list_connected_sources();
    for c in active {
        disconnect_source_by_ip(c.ip);
    }
    STATE.last_peak_permille.store(0, Ordering::Relaxed);
}

/// Asks the phone at `target_ip` to stream to this PC. `quiet` hides that it does not answer.
pub fn send_connect_invite(target_ip: Ipv4Addr, quiet: bool) {
    links().invite(target_ip, quiet, monotonic_ms());
}

fn send_due_invite(sock: &UdpSocket, port: u16) {
    let Some((ip, commitment)) = links().next_invite(monotonic_ms()) else { return };
    let name = local_name();
    let mut payload = commitment.to_vec();
    payload.extend_from_slice(name.as_bytes());
    let mut buf = [0u8; HEADER_SIZE + COMMITMENT_SIZE + 64];
    let n = build_packet(PacketType::ConnectInvite, 0, SAMPLE_RATE, port, 1, monotonic_us_u32(), &payload, &mut buf);
    let _ = sock.send_to(&buf[..n], SocketAddrV4::new(ip, DISCOVERY_UDP_PORT));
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

fn broadcast_beacons(sock: &UdpSocket, port: u16, seq: u32) {
    let mut pkt = [0u8; 128];
    let n = build_packet(
        PacketType::PcBeacon,
        0,
        SAMPLE_RATE,
        port,
        seq,
        monotonic_us_u32(),
        local_name().as_bytes(),
        &mut pkt,
    );
    if n == 0 {
        return;
    }
    let _ = sock.send_to(&pkt[..n], SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_UDP_PORT));
    let bcasts = broadcast_registry().lock().map(|g| g.clone()).unwrap_or_default();
    for bcast in bcasts {
        let _ = sock.send_to(&pkt[..n], SocketAddrV4::new(bcast, DISCOVERY_UDP_PORT));
    }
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
        let rcv_buf: i32 = 524_288; // 512 KB for up to 4 simultaneous high-bitrate PCM streams
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, (&rcv_buf as *const i32).cast(), 4);
        let dscp_ef: i32 = 0xB8;
        let _ = setsockopt(raw, IPPROTO_IP, IP_TOS, (&dscp_ef as *const i32).cast(), 4);
    }
}

/// The port that another program has, or 0.
static TAKEN_PORT: AtomicU16 = AtomicU16::new(0);

/// Whether nothing can arrive, because another program has the port.
pub fn is_port_taken() -> bool {
    TAKEN_PORT.load(Ordering::Relaxed) == STATE.port.load(Ordering::Relaxed)
}

/// Receives on another port, unless another program has it. The phones that were connected are asked to come along.
pub fn move_to_port(port: u16) -> bool {
    if UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).is_err() {
        return false;
    }
    let connected = list_connected_sources();
    disconnect_all_sources();
    STATE.port.store(port, Ordering::Relaxed);
    links().invite_again(connected.iter().map(|phone| phone.ip).collect());
    true
}

/// Receives on `STATE.port` until the app ends. A port that another program has is tried again.
pub fn run_udp_receiver() {
    while STATE.running.load(Ordering::Relaxed) {
        let port = STATE.port.load(Ordering::Relaxed);
        match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)) {
            Ok(sock) => {
                TAKEN_PORT.store(0, Ordering::Relaxed);
                configure_win10_realtime_udp_socket(&sock);
                let _ = sock.set_broadcast(true);
                let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
                serve(&sock, port);
            }
            Err(e) => {
                if TAKEN_PORT.swap(port, Ordering::Relaxed) != port {
                    eprintln!("[ERROR] Failed to bind UDP port {port}: {e}");
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Handles packets until the app ends or the port changes.
fn serve(sock: &UdpSocket, port: u16) {
    let mut rx_buf = [0u8; MAX_UDP_PACKET_SIZE + 64];
    let mut tx_buf = [0u8; 256];
    let mut pcm_scratch = [0i16; MAX_SAMPLES_PER_PACKET];
    let mut resampled_scratch = [0i16; MAX_SAMPLES_PER_PACKET * 3];
    let mut last_beacon_ms: u64 = 0;
    let mut beacon_seq: u32 = 1;

    while STATE.running.load(Ordering::Relaxed) && STATE.port.load(Ordering::Relaxed) == port {
        // 0 stands for "never" in the slots.
        let now = monotonic_ms().max(1);
        // Keep discovering additional phones/tablets even while 1..3 devices are already connected!
        let interval = if list_connected_sources().is_empty() { 2500 } else { 4000 };
        if last_beacon_ms == 0 || now.saturating_sub(last_beacon_ms) >= interval {
            last_beacon_ms = now.max(1);
            broadcast_beacons(sock, port, beacon_seq);
            beacon_seq = beacon_seq.wrapping_add(1);
        }
        send_due_invite(sock, port);

        let (len, src_addr) = match sock.recv_from(&mut rx_buf) {
            Ok(v) => v,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                let mut any_live = false;
                for s in &SOURCES {
                    if s.is_active(now) {
                        any_live = true;
                    } else if s.ip.load(Ordering::Relaxed) != 0 {
                        s.clear();
                    }
                }
                if !any_live {
                    STATE.last_peak_permille.store(0, Ordering::Relaxed);
                }
                continue;
            }
            Err(_) => continue,
        };

        let SocketAddr::V4(src_v4) = src_addr else { continue };
        let ip = *src_v4.ip();
        let packet = &mut rx_buf[..len];
        let (hdr, payload) = match parse_packet(packet) {
            Ok(parsed) => parsed,
            Err(ParseError::OtherVersion) => {
                note_phone(ip, &[], true);
                continue;
            }
            Err(_) => continue,
        };
        if !hdr.pkt_type.is_sealed() {
            match hdr.pkt_type {
                PacketType::PhoneReady => note_phone_ready(ip, payload),
                PacketType::PairRequest => {
                    note_phone_ready(ip, payload);
                    links().invite_on_request(ip, now);
                }
                PacketType::Hello => {
                    note_phone_ready(ip, secure::hello_name(payload));
                    let (name, pin) = (local_name(), STATE.pin.load(Ordering::Relaxed));
                    let mut links = links();
                    if let Some(welcome) = links.greet(ip, hdr.flags & FLAG_PAIRING != 0, payload, &name, pin, now) {
                        let ts = hdr.timestamp_us;
                        let n = build_packet(PacketType::Welcome, 0, SAMPLE_RATE, 0, hdr.seq, ts, welcome, &mut tx_buf);
                        let _ = sock.send_to(&tx_buf[..n], src_addr);
                    }
                }
                _ => {}
            }
            continue;
        }

        let (hdr, first) = match links().open(ip, packet) {
            Opened::Packet { header, first } => (header, first),
            Opened::Refuse(proof) => {
                let n = build_packet(PacketType::Refused, 0, SAMPLE_RATE, 0, hdr.seq, 0, &proof, &mut tx_buf);
                let _ = sock.send_to(&tx_buf[..n], src_addr);
                continue;
            }
            Opened::Nothing => continue,
        };
        let payload = secure::payload(packet);

        let slot_idx = acquire_slot_for(ip, now);
        let slot = &SOURCES[slot_idx];
        slot.port.store(src_v4.port(), Ordering::Relaxed);
        slot.last_seen_ms.store(now, Ordering::Relaxed);
        if first {
            slot.restart();
        }

        match hdr.pkt_type {
            PacketType::Ping | PacketType::Confirm => {
                if let Ok(difference) = payload.try_into() {
                    slot.clock_difference.store(u32::from_le_bytes(difference), Ordering::Relaxed);
                    slot.clock_known.store(true, Ordering::Relaxed);
                }
                let muted_flag = if STATE.master_muted.load(Ordering::Relaxed)
                    || slot.muted.load(Ordering::Relaxed)
                {
                    FLAG_MUTED
                } else {
                    0
                };
                let delay = encode_delay(slot.delay_us.load(Ordering::Relaxed));
                let clock = monotonic_us_u32().to_le_bytes();
                let n = build_packet(
                    PacketType::Pong,
                    muted_flag,
                    SAMPLE_RATE,
                    delay,
                    hdr.seq,
                    hdr.timestamp_us,
                    &clock,
                    &mut tx_buf,
                );
                let n = links().seal(ip, &mut tx_buf, n);
                if n > 0 {
                    let _ = sock.send_to(&tx_buf[..n], src_addr);
                }
            }
            PacketType::Heartbeat => {
                if (hdr.flags & FLAG_MUTED) != 0 {
                    slot.mode.store(4, Ordering::Relaxed);
                } else if (hdr.flags & FLAG_DTX_SILENCE) != 0 {
                    slot.mode.store(3, Ordering::Relaxed);
                }
                slot.ring.mark_dtx_silence();
                slot.peak_permille.store(0, Ordering::Relaxed);
            }
            PacketType::Bye => {
                links().forget(ip);
                slot.clear();
            }
            PacketType::AudioPcm16 => {
                if (hdr.flags & FLAG_MUTED) != 0 {
                    slot.mode.store(4, Ordering::Relaxed);
                    slot.ring.mark_dtx_silence();
                    slot.peak_permille.store(0, Ordering::Relaxed);
                    continue;
                }
                let count = (hdr.sample_count as usize)
                    .min(payload.len() / 2)
                    .min(MAX_SAMPLES_PER_PACKET);
                for i in 0..count {
                    pcm_scratch[i] = i16::from_le_bytes([payload[i * 2], payload[i * 2 + 1]]);
                }
                let sr = if hdr.sample_rate >= 8000 { hdr.sample_rate } else { SAMPLE_RATE };
                let prev_sr = slot.sample_rate.swap(sr, Ordering::Relaxed);
                if prev_sr != sr {
                    slot.ring.reset_counters_and_stream();
                }
                let out_n = resample_into_48k(&pcm_scratch[..count], sr, &mut resampled_scratch);
                slot.ring.push_frame(&resampled_scratch[..out_n], hdr.seq, slot.captured_us(hdr.timestamp_us));
                slot.mode.store(1, Ordering::Relaxed);
            }
            PacketType::AudioAdpcm4 => {
                if (hdr.flags & FLAG_MUTED) != 0 {
                    slot.mode.store(4, Ordering::Relaxed);
                    slot.ring.mark_dtx_silence();
                    slot.peak_permille.store(0, Ordering::Relaxed);
                    continue;
                }
                let count = (hdr.sample_count as usize).min(MAX_SAMPLES_PER_PACKET);
                let dec = adpcm::decode_block(payload, count, &mut pcm_scratch);
                if dec > 0 {
                    let sr = if hdr.sample_rate >= 8000 { hdr.sample_rate } else { SAMPLE_RATE };
                    let prev_sr = slot.sample_rate.swap(sr, Ordering::Relaxed);
                    if prev_sr != sr {
                        slot.ring.reset_counters_and_stream();
                    }
                    let out_n = resample_into_48k(&pcm_scratch[..dec], sr, &mut resampled_scratch);
                    slot.ring.push_frame(&resampled_scratch[..out_n], hdr.seq, slot.captured_us(hdr.timestamp_us));
                    slot.mode.store(2, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Held by tests that use `STATE` or `SOURCES`.
    pub static GLOBAL_STATE: Mutex<()> = Mutex::new(());

    /// Makes slot `idx` look like a connected phone.
    pub fn stage_source(idx: usize, ip: Ipv4Addr, name: &str, muted: bool) {
        let slot = &SOURCES[idx];
        slot.ip.store(u32::from(ip), Ordering::Relaxed);
        slot.last_seen_ms.store(monotonic_ms().max(1), Ordering::Relaxed);
        slot.delay_us.store(123_400, Ordering::Relaxed);
        slot.muted.store(muted, Ordering::Relaxed);
        source_names().lock().unwrap_or_else(|e| e.into_inner())[idx] = name.into();
    }

    #[test]
    fn renamed_phone_updates_the_live_source_without_a_new_hello() {
        let _state = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let ip = Ipv4Addr::new(10, 1, 2, 3);
        note_phone_ready(ip, "Galaxy S25".as_bytes());
        let slot = acquire_slot_for(ip, monotonic_ms().max(1));
        SOURCES[slot].last_seen_ms.store(monotonic_ms().max(1), Ordering::Relaxed);
        let name_of = || list_connected_sources().into_iter().find(|c| c.ip == ip).unwrap().name;
        assert_eq!(name_of(), "Galaxy S25");
        note_phone_ready(ip, "거실 마이크".as_bytes());
        assert_eq!(name_of(), "거실 마이크");
        note_phone_ready(ip, &[]);
        assert_eq!(name_of(), "거실 마이크");
        SOURCES[slot].clear();
    }

    #[test]
    fn a_phone_connects_sends_sound_and_is_disconnected() {
        use soundlink_core::protocol::build_pcm16_packet;
        use soundlink_core::secure::{payload, Greeting, Identity};

        let _state = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let ip = Ipv4Addr::LOCALHOST;
        let (server, phone) = (UdpSocket::bind((ip, 0)).unwrap(), UdpSocket::bind((ip, 0)).unwrap());
        let to = server.local_addr().unwrap();
        for sock in [&server, &phone] {
            sock.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        }
        STATE.running.store(true, Ordering::Relaxed);
        STATE.port.store(to.port(), Ordering::Relaxed);
        let serving = std::thread::spawn(move || serve(&server, to.port()));
        let recv = || {
            let mut buf = [0; 256];
            let (len, _) = phone.recv_from(&mut buf).expect("the PC answers");
            buf[..len].to_vec()
        };
        let connected = || list_connected_sources().iter().any(|c| c.ip == ip);

        let me = Identity::new([7; 32]);
        let greeting = Greeting::new(&me, [8; 32], "Pixel 10");
        let mut buf = [0; MAX_UDP_PACKET_SIZE];
        let n = build_packet(PacketType::Hello, 0, SAMPLE_RATE, 0, 1, 0, greeting.hello(), &mut buf);
        phone.send_to(&buf[..n], to).unwrap();
        let welcome = recv();
        assert!(!connected(), "the phone has proven nothing yet");
        let mut session = greeting.finish(&me, parse_packet(&welcome).unwrap().1, 0).unwrap().session;

        let n = build_packet(PacketType::Confirm, 0, SAMPLE_RATE, 0, 2, 1234, &[], &mut buf);
        let n = session.seal(&mut buf, n);
        phone.send_to(&buf[..n], to).unwrap();
        let pong = session.open(&mut recv()).unwrap();
        assert_eq!((pong.pkt_type, pong.timestamp_us), (PacketType::Pong, 1234));
        assert!(connected());

        let slot = SOURCES.iter().find(|s| s.ip.load(Ordering::Relaxed) == u32::from(ip)).unwrap();

        // The phone tells how far the clocks are apart, and gets the measured delay back.
        slot.delay_us.store(43_210, Ordering::Relaxed);
        let n = build_packet(PacketType::Ping, 0, SAMPLE_RATE, 0, 2, 0, &5_000_000u32.to_le_bytes(), &mut buf);
        let n = session.seal(&mut buf, n);
        phone.send_to(&buf[..n], to).unwrap();
        let mut pong = recv();
        assert_eq!((session.open(&mut pong).unwrap().sample_count, payload(&pong).len()), (433, 4));

        let send_sound = |session: &mut secure::Session, readable: bool| {
            let mut buf = [0; MAX_UDP_PACKET_SIZE];
            let n = build_pcm16_packet(0, SAMPLE_RATE, 3, 700, &[1000; 480], &mut buf);
            let n = if readable { session.seal(&mut buf, n) } else { n };
            phone.send_to(&buf[..n], to).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        };
        send_sound(&mut session, false);
        assert_eq!(slot.ring.buffered_samples(), 0, "sound without encryption is not played");
        send_sound(&mut session, true);
        assert_eq!(slot.ring.buffered_samples(), 480);
        assert_eq!(slot.ring.next_captured_us(), Some(5_000_700));

        disconnect_source_by_ip(ip);
        let mut bye = recv();
        assert_eq!(session.open(&mut bye).unwrap().pkt_type, PacketType::Bye);
        assert!(payload(&bye).is_empty() && !connected());
        send_sound(&mut session, true);
        assert!(!connected(), "it has to connect again");

        // Another port ends it, so that the receiver can open that one.
        STATE.port.store(DEFAULT_UDP_PORT, Ordering::Relaxed);
        serving.join().unwrap();
        STATE.running.store(false, Ordering::Relaxed);
    }
}
