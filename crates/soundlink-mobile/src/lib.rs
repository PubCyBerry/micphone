//! 100% Pure Rust + AArch64 NEON Android 13+ (`arm64-v8a`, API 33+) native app (`libsoundlink_mobile.so`).
//!
//! Zero Java, zero Kotlin, zero C/C++. The one class Android needs for the foreground service comes from
//! `soundlink-dex` and has only native methods.
//!
//! Native Android 13+ & ARMv8-A platform features utilized:
//! 1. `ANativeActivity` + `ANativeWindow` + `ALooper` + `AChoreographer` hardware Vsync (`libandroid.so`)
//! 2. `AAudio` API 33+ native speech stream (`setPackageName`, `setUsage`, `setContentType`,
//!    `setSpatializationBehavior`, `setPrivacySensitive`, `setPerformanceMode`, `setInputPreset`)
//!    with automatic disconnect/route-change recovery
//! 3. Handwritten `aarch64` NEON assembly (`core::arch::asm!`) for single-pass Q12 gain, i16 saturation,
//!    peak metering, exact 64-bit sum-of-squares VAD energy, and RGBA8888 UI scanline fills
//! 4. Real-time zero-allocation spectral ambient denoiser + keyboard click transient suppressor
//! 5. Lock-free multi-PC simulcast (`1 Phone/Tablet -> up to 4 PCs simultaneously`) with live add/remove

#[cfg(target_os = "android")]
mod aaudio;
#[cfg(any(target_os = "android", test))]
mod app;
pub mod font_renderer;
mod link;
pub mod ttf;

#[cfg(target_os = "android")]
use core::ffi::c_void;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use soundlink_core::adpcm::{self, AdpcmState};
use soundlink_core::asm_dsp::process_i16_capture_asm;
use soundlink_core::denoise::{DenoiseLevel, SpeechEnhancer};
use soundlink_core::protocol::{
    build_packet, build_pcm16_packet, clip_device_name, is_device_name_char, parse_packet, PacketType, ParseError,
    AUDIO_SOURCE_UDP_PORT, DEFAULT_UDP_PORT, DISCOVERY_UDP_PORT, FLAG_DTX_SILENCE, FLAG_MUTED, HEADER_SIZE,
    MAX_SAMPLES_PER_PACKET, MAX_UDP_PACKET_SIZE, PROTOCOL_VERSION,
};

use link::Target;

pub const MAX_PC_TARGETS: usize = 4;

/// User-selectable stream audio & latency configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    /// Sample rate in Hz: `16_000` (Voice), `24_000` (Compact), or `48_000` (Studio).
    pub sample_rate: u32,
    /// `true` = lossless uncompressed PCM16; `false` = 4:1 IMA ADPCM compressed.
    pub uncompressed: bool,
    /// Capture burst / frame duration in ms: `5` (Low-Latency), `10` (Balanced), or `20` (Battery Saver).
    pub frame_ms: u32,
    /// Enable Android SoC voice communication DSP (AEC/NS) vs raw unprocessed mic input.
    pub voice_dsp: bool,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            uncompressed: true,
            frame_ms: 10,
            voice_dsp: true,
        }
    }
}

impl StreamConfig {
    pub fn sanitized(self) -> Self {
        let sr = match self.sample_rate {
            16_000 | 24_000 | 48_000 => self.sample_rate,
            _ => 48_000,
        };
        let fms = match self.frame_ms {
            5 | 10 | 20 => self.frame_ms,
            _ => 10,
        };
        Self {
            sample_rate: sr,
            uncompressed: self.uncompressed,
            frame_ms: fms,
            voice_dsp: self.voice_dsp,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveredPc {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub name: String,
    /// Runs a release that this one cannot talk to.
    pub outdated: bool,
    pub last_seen_ms: u64,
}

#[allow(dead_code)]
pub(crate) struct MobileShared {
    pub running: AtomicBool,
    pub discovery_running: AtomicBool,
    /// The discovery thread exists. It ends some time after `discovery_running` is cleared.
    pub discovery_alive: AtomicBool,
    pub pin: AtomicU32,
    pub muted: AtomicBool,
    pub dtx_enabled: AtomicBool,
    pub dtx_active: AtomicBool,
    pub uncompressed_live: AtomicBool,
    pub denoise_level: AtomicU8, // 0=Off, 1=Balanced, 2=Strong
    pub keyboard_suppress: AtomicBool,
    pub server_alive: AtomicBool,
    pub remote_stop_req: AtomicBool,
    pub stream_restart_req: AtomicBool,
    pub gain_q12: AtomicI32,      // 4096 = 100%
    pub gate_peak: AtomicU32,     // 0..8000 in i16 amplitude units
    pub peak_permille: AtomicU32, // 0..1000
    /// Delay up to the output of the PC in 0.1 ms, measured there. 0 while it is unknown.
    pub delay_tenths_ms: AtomicU32,
    pub tx_packets: AtomicU32,
    pub last_pong_ms: AtomicU64,
}

pub(crate) static SHARED: MobileShared = MobileShared {
    running: AtomicBool::new(false),
    discovery_running: AtomicBool::new(false),
    discovery_alive: AtomicBool::new(false),
    pin: AtomicU32::new(0),
    muted: AtomicBool::new(false),
    dtx_enabled: AtomicBool::new(true),
    dtx_active: AtomicBool::new(false),
    uncompressed_live: AtomicBool::new(true),
    denoise_level: AtomicU8::new(0),
    keyboard_suppress: AtomicBool::new(false),
    server_alive: AtomicBool::new(false),
    remote_stop_req: AtomicBool::new(false),
    stream_restart_req: AtomicBool::new(false),
    gain_q12: AtomicI32::new(4096),
    gate_peak: AtomicU32::new(180),
    peak_permille: AtomicU32::new(0),
    delay_tenths_ms: AtomicU32::new(0),
    tx_packets: AtomicU32::new(0),
    last_pong_ms: AtomicU64::new(0),
};

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[inline]
fn now_us_u32() -> u32 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u32
}

/// Says goodbye to the PC at `ip` and stops sending to it.
#[allow(dead_code)]
pub(crate) fn drop_pc_internal(ip: Ipv4Addr) {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        link::send_bye(&sock, Some(ip));
    }
    link::remove_target(ip);
}

#[cfg(target_os = "android")]
fn configure_android_lowdelay_udp_socket(sock: &UdpSocket) {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn setsockopt(fd: i32, level: i32, optname: i32, optval: *const c_void, optlen: u32) -> i32;
    }
    const IPPROTO_IP: i32 = 0;
    const IP_TOS: i32 = 1;
    const SOL_SOCKET: i32 = 1;
    const SO_SNDBUF: i32 = 7;
    unsafe {
        let fd = sock.as_raw_fd();
        // DSCP EF (0xB8) places UDP voice packets in Wi-Fi WMM AC_VO priority queue
        let tos: i32 = 0xB8;
        let _ = setsockopt(fd, IPPROTO_IP, IP_TOS, (&tos as *const i32).cast(), 4);
        let snd_buf: i32 = 262_144;
        let _ = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, (&snd_buf as *const i32).cast(), 4);
    }
}

/// Pre-allocated real-time audio callback state (zero heap allocations inside AAudio callback!).
pub struct RealtimeCaptureProcessor {
    socket: UdpSocket,
    frame_ms: u32,
    sample_rate: u32,
    frame_samples: usize,

    accum_buf: [i16; MAX_SAMPLES_PER_PACKET],
    accum_len: usize,
    f32_scratch: [f32; MAX_SAMPLES_PER_PACKET],
    enhancer: SpeechEnhancer,

    tx_buf: [u8; MAX_UDP_PACKET_SIZE],
    /// `tx_buf` encrypted for one PC
    sealed_buf: [u8; MAX_UDP_PACKET_SIZE],
    adpcm_payload: [u8; MAX_SAMPLES_PER_PACKET],
    adpcm_state: AdpcmState,

    seq: u32,
    hangover_frames: u32,
    last_heartbeat_ms: u64,
    /// When the next sample of the input was captured.
    captured_us: u32,
}

impl RealtimeCaptureProcessor {
    pub fn new(socket: UdpSocket, cfg: StreamConfig, actual_sample_rate: u32) -> Self {
        let cfg = cfg.sanitized();
        let sr = if actual_sample_rate >= 8000 {
            actual_sample_rate
        } else {
            cfg.sample_rate
        };
        let frame_samples =
            (((sr * cfg.frame_ms) / 1000) as usize).clamp(80, MAX_SAMPLES_PER_PACKET);

        Self {
            socket,
            frame_ms: cfg.frame_ms,
            sample_rate: sr,
            frame_samples,
            accum_buf: [0i16; MAX_SAMPLES_PER_PACKET],
            accum_len: 0,
            f32_scratch: [0.0f32; MAX_SAMPLES_PER_PACKET],
            enhancer: SpeechEnhancer::new(),
            tx_buf: [0u8; MAX_UDP_PACKET_SIZE],
            sealed_buf: [0u8; MAX_UDP_PACKET_SIZE],
            adpcm_payload: [0u8; MAX_SAMPLES_PER_PACKET],
            adpcm_state: AdpcmState::default(),
            seq: 1,
            hangover_frames: 15,
            last_heartbeat_ms: 0,
            captured_us: 0,
        }
    }

    #[inline]
    #[allow(dead_code)]
    fn reconfigure_rate(&mut self, actual_sr: u32) {
        if actual_sr >= 8000 && actual_sr != self.sample_rate {
            self.sample_rate = actual_sr;
            self.frame_samples =
                (((actual_sr * self.frame_ms) / 1000) as usize).clamp(80, MAX_SAMPLES_PER_PACKET);
            self.enhancer.reset();
        }
    }

    /// Sends the packet in `tx_buf[..len]`.
    #[inline]
    fn send_to_all_targets(&mut self, len: usize) -> bool {
        len > 0 && link::send_to_all(&self.socket, &self.tx_buf[..len], &mut self.sealed_buf)
    }

    fn duration_us(&self, samples: usize) -> u32 {
        (samples as u64 * 1_000_000 / self.sample_rate as u64) as u32
    }

    /// Takes samples of which the first one was captured at `captured_us`.
    #[inline]
    pub fn on_audio_samples(&mut self, mut input: &[i16], captured_us: u32) {
        self.captured_us = captured_us;
        if !SHARED.running.load(Ordering::Relaxed) {
            return;
        }

        if SHARED.muted.load(Ordering::Relaxed) {
            self.accum_len = 0;
            self.enhancer.drop_sound();
            SHARED.peak_permille.store(0, Ordering::Relaxed);
            SHARED.dtx_active.store(true, Ordering::Relaxed);
            let now = now_ms();
            if now.saturating_sub(self.last_heartbeat_ms) >= 1000 {
                self.last_heartbeat_ms = now;
                let n = build_packet(
                    PacketType::Heartbeat,
                    FLAG_MUTED | FLAG_DTX_SILENCE,
                    self.sample_rate,
                    0,
                    self.seq,
                    now_us_u32(),
                    &[],
                    &mut self.tx_buf[..HEADER_SIZE],
                );
                let _ = self.send_to_all_targets(n);
            }
            return;
        }

        while !input.is_empty() {
            let need = self.frame_samples - self.accum_len;
            let take = need.min(input.len());
            self.accum_buf[self.accum_len..self.accum_len + take]
                .copy_from_slice(&input[..take]);
            self.accum_len += take;
            self.captured_us = self.captured_us.wrapping_add(self.duration_us(take));
            input = &input[take..];

            if self.accum_len == self.frame_samples {
                self.flush_one_frame();
                self.accum_len = 0;
            }
        }
    }

    #[inline]
    fn flush_one_frame(&mut self) {
        let n = self.frame_samples;

        // Optional on-device spectral ambient noise removal & keyboard click suppression
        let denoise = DenoiseLevel::from_u8(SHARED.denoise_level.load(Ordering::Relaxed));
        let kb_sup = SHARED.keyboard_suppress.load(Ordering::Relaxed);
        if denoise != DenoiseLevel::Off || kb_sup {
            let inv = 1.0f32 / 32768.0f32;
            for i in 0..n {
                self.f32_scratch[i] = (self.accum_buf[i] as f32) * inv;
            }
            self.enhancer.process_in_place(&mut self.f32_scratch[..n], denoise, kb_sup);
            for i in 0..n {
                self.accum_buf[i] = (self.f32_scratch[i].clamp(-1.0, 1.0) * 32767.0) as i16;
            }
        }

        let gain_q12 = SHARED.gain_q12.load(Ordering::Relaxed);
        let gate_peak = SHARED.gate_peak.load(Ordering::Relaxed) as u16;

        // Handwritten AArch64 NEON single-pass assembly kernel (gain + saturate + peak + VAD energy)
        let metrics = process_i16_capture_asm(&mut self.accum_buf[..n], gain_q12, gate_peak);
        let permille = ((metrics.peak as u32) * 1000) / 32767;
        SHARED.peak_permille.store(permille, Ordering::Relaxed);

        let dtx_enabled = self.frame_ms > 5 && SHARED.dtx_enabled.load(Ordering::Relaxed);
        if dtx_enabled {
            let energy_floor = ((gate_peak as u64) * (gate_peak as u64)) / 4;
            if !metrics.gated && metrics.mean_square >= energy_floor.max(1600) {
                self.hangover_frames = if self.frame_ms >= 20 { 10 } else { 18 };
            } else if self.hangover_frames > 0 {
                self.hangover_frames -= 1;
            }

            if self.hangover_frames == 0 {
                SHARED.dtx_active.store(true, Ordering::Relaxed);
                let now = now_ms();
                if now.saturating_sub(self.last_heartbeat_ms) >= 1000 {
                    self.last_heartbeat_ms = now;
                    let pkt_len = build_packet(
                        PacketType::Heartbeat,
                        FLAG_DTX_SILENCE,
                        self.sample_rate,
                        0,
                        self.seq,
                        now_us_u32(),
                        &[],
                        &mut self.tx_buf[..HEADER_SIZE],
                    );
                    let _ = self.send_to_all_targets(pkt_len);
                }
                return;
            }
        }

        SHARED.dtx_active.store(false, Ordering::Relaxed);
        // When the first sample was captured. The noise suppression gives out what it got a little earlier.
        let ts = self.captured_us.wrapping_sub(self.duration_us(n + SpeechEnhancer::delay(denoise)));
        let uncompressed = SHARED.uncompressed_live.load(Ordering::Relaxed);

        if uncompressed {
            // Keep each uncompressed UDP datagram <= 980 bytes (480 samples) so zero IP fragmentation over VPN/Wi-Fi
            const MTU_SAFE_PCM_CHUNK: usize = 480;
            let mut offset = 0usize;
            while offset < n {
                let chunk_len = (n - offset).min(MTU_SAFE_PCM_CHUNK);
                let seq = self.seq;
                self.seq = self.seq.wrapping_add(1);
                let pkt_len = build_pcm16_packet(
                    0,
                    self.sample_rate,
                    seq,
                    ts.wrapping_add(self.duration_us(offset)),
                    &self.accum_buf[offset..offset + chunk_len],
                    &mut self.tx_buf,
                );
                if self.send_to_all_targets(pkt_len) {
                    SHARED.tx_packets.fetch_add(1, Ordering::Relaxed);
                }
                offset += chunk_len;
            }
        } else {
            let seq = self.seq;
            self.seq = self.seq.wrapping_add(1);
            let adpcm_bytes = adpcm::encode_block(
                &self.accum_buf[..n],
                &mut self.adpcm_state,
                &mut self.adpcm_payload,
            );
            let pkt_len = build_packet(
                PacketType::AudioAdpcm4,
                0,
                self.sample_rate,
                n as u16,
                seq,
                ts,
                &self.adpcm_payload[..adpcm_bytes],
                &mut self.tx_buf,
            );
            if self.send_to_all_targets(pkt_len) {
                SHARED.tx_packets.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

struct ActiveSession {
    #[cfg(target_os = "android")]
    stream_ptr: usize,
    #[cfg(target_os = "android")]
    processor_ptr: usize,
    socket: UdpSocket,
    /// Ends the threads of this session. `SHARED.running` may be set again before they look at it.
    live: Arc<AtomicBool>,
}

static SESSION: Mutex<Option<ActiveSession>> = Mutex::new(None);
static DISCOVERED_PCS: OnceLock<Mutex<Vec<DiscoveredPc>>> = OnceLock::new();

fn discovered_pcs_lock() -> &'static Mutex<Vec<DiscoveredPc>> {
    DISCOVERED_PCS.get_or_init(|| Mutex::new(Vec::with_capacity(6)))
}

fn upsert_discovered_pc(ip: Ipv4Addr, port: u16, name: String, outdated: bool) {
    let now = now_ms();
    let mut list = discovered_pcs_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(item) = list.iter_mut().find(|x| x.ip == ip) {
        item.port = port;
        if !name.is_empty() {
            item.name = name;
        }
        item.outdated = outdated;
        item.last_seen_ms = now;
    } else {
        if list.len() >= 6 {
            list.remove(0);
        }
        list.push(DiscoveredPc {
            ip,
            port,
            name,
            outdated,
            last_seen_ms: now,
        });
    }
}

#[allow(dead_code)]
pub fn list_discovered_pcs_internal() -> Vec<DiscoveredPc> {
    let now = now_ms();
    let mut list = discovered_pcs_lock().lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|pc| now.saturating_sub(pc.last_seen_ms) <= 15_000);
    list.clone()
}

static LOCAL_NAME: Mutex<String> = Mutex::new(String::new());

/// Sets the name this device announces. Beacon replies pick it up immediately.
#[allow(dead_code)]
pub(crate) fn set_local_name(name: &str) {
    *LOCAL_NAME.lock().unwrap_or_else(|e| e.into_inner()) = clip_device_name(name).to_string();
}

fn local_name() -> String {
    LOCAL_NAME.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Cleans up a typed or received device name.
pub(crate) fn clean_device_name(raw: &str) -> String {
    let filtered: String = raw.chars().filter(|c| is_device_name_char(*c)).collect();
    clip_device_name(&filtered).to_string()
}

#[cfg(target_os = "android")]
pub(crate) fn model_name() -> String {
    extern "C" {
        fn __system_property_get(name: *const u8, value: *mut u8) -> i32;
    }
    let keys: [&[u8]; 3] = [
        b"ro.product.vendor.marketname\0",
        b"ro.product.marketname\0",
        b"ro.product.model\0",
    ];
    for key in keys {
        let mut buf = [0u8; 96];
        let n = unsafe { __system_property_get(key.as_ptr(), buf.as_mut_ptr()) };
        if n > 0 {
            let s = String::from_utf8_lossy(&buf[..(n as usize).min(buf.len())]).trim().to_string();
            if !s.is_empty() && s != "unknown" {
                return s;
            }
        }
    }
    String::from("Android")
}

#[cfg(target_os = "android")]
unsafe extern "C" fn aaudio_data_callback(
    stream: *mut aaudio::AAudioStream,
    user_data: *mut c_void,
    audio_data: *mut c_void,
    num_frames: i32,
) -> aaudio::aaudio_data_callback_result_t {
    if !SHARED.running.load(Ordering::Relaxed) || user_data.is_null() || audio_data.is_null() {
        return aaudio::AAUDIO_CALLBACK_RESULT_STOP;
    }
    if num_frames > 0 {
        let proc_ref = &mut *(user_data as *mut RealtimeCaptureProcessor);
        let samples = core::slice::from_raw_parts(audio_data as *const i16, num_frames as usize);
        let captured_us = captured_us(stream, samples.len(), proc_ref.sample_rate);
        proc_ref.on_audio_samples(samples, captured_us);
    }
    aaudio::AAUDIO_CALLBACK_RESULT_CONTINUE
}

/// When the first of the `count` samples that were just read was captured.
#[cfg(target_os = "android")]
unsafe fn captured_us(stream: *mut aaudio::AAudioStream, count: usize, sample_rate: u32) -> u32 {
    let (now_ns, now) = (aaudio::monotonic_ns(), now_us_u32());
    let (mut frame, mut frame_ns) = (0, 0);
    let known = aaudio::AAudioStream_getTimestamp(stream, aaudio::CLOCK_MONOTONIC, &mut frame, &mut frame_ns);
    let first = aaudio::AAudioStream_getFramesRead(stream) - count as i64;
    let age_us = if known == aaudio::AAUDIO_OK {
        (now_ns - frame_ns) / 1000 - (first - frame) * 1_000_000 / sample_rate as i64
    } else {
        count as i64 * 1_000_000 / sample_rate as i64
    };
    now.wrapping_sub(age_us as u32)
}

#[cfg(target_os = "android")]
unsafe extern "C" fn aaudio_error_callback(
    _stream: *mut aaudio::AAudioStream,
    _user_data: *mut c_void,
    _error: aaudio::aaudio_result_t,
) {
    // Request a clean automatic stream restart on audio route change (headset/Bluetooth plug/unplug)
    if SHARED.running.load(Ordering::Relaxed) {
        SHARED.stream_restart_req.store(true, Ordering::Release);
        wake_ui();
    }
}

/// The UI thread handles what the network and audio threads leave in `SHARED`.
fn wake_ui() {
    #[cfg(target_os = "android")]
    app::android::wake_ui();
}

/// Keeps the links to the PCs alive and handles what they send, while `live` is set.
fn spawn_link_threads(sock: UdpSocket, live: Arc<AtomicBool>) {
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));

    let rx_sock = match sock.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };

    let rx_live = live.clone();
    thread::spawn(move || {
        const TICKS_PER_PING: u32 = 8;
        for tick in 0u32.. {
            if !live.load(Ordering::Acquire) {
                return;
            }
            link::tick(&sock, tick % TICKS_PER_PING == 0);

            let last_pong = SHARED.last_pong_ms.load(Ordering::Relaxed);
            if (last_pong == 0 || now_ms().saturating_sub(last_pong) > 6000) && SHARED.server_alive.swap(false, Ordering::Relaxed) {
                wake_ui();
            }
            thread::sleep(Duration::from_millis(250));
        }
    });

    thread::spawn(move || {
        let mut rx = [0u8; 256];
        while rx_live.load(Ordering::Acquire) {
            let Ok((len, SocketAddr::V4(src))) = rx_sock.recv_from(&mut rx) else { continue };
            let ip = *src.ip();
            let packet = &mut rx[..len];
            let Ok((hdr, payload)) = parse_packet(packet) else { continue };
            match hdr.pkt_type {
                PacketType::Welcome => {
                    let pin = SHARED.pin.load(Ordering::Relaxed);
                    if let Some(name) = link::on_welcome(&rx_sock, ip, payload, pin) {
                        upsert_discovered_pc(ip, src.port(), name, false);
                        wake_ui();
                    }
                    continue;
                }
                PacketType::Refused => {
                    link::on_refused(ip, payload);
                    continue;
                }
                kind if !kind.is_sealed() => continue,
                _ => {}
            }
            let Some(hdr) = link::open(ip, packet) else { continue };
            match hdr.pkt_type {
                PacketType::Pong => {
                    SHARED.last_pong_ms.store(now_ms(), Ordering::Relaxed);
                    SHARED.delay_tenths_ms.store(hdr.sample_count as u32, Ordering::Relaxed);
                    if !SHARED.server_alive.swap(true, Ordering::Relaxed) {
                        wake_ui();
                    }
                }
                PacketType::Bye => {
                    let remaining = link::remove_target(ip);
                    if remaining == 0 {
                        SHARED.remote_stop_req.store(true, Ordering::Release);
                    }
                    wake_ui();
                }
                _ => {}
            }
        }
    });
}

pub fn stop_engine() {
    SHARED.running.store(false, Ordering::Release);
    SHARED.stream_restart_req.store(false, Ordering::Relaxed);
    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sess) = guard.take() {
        sess.live.store(false, Ordering::Release);
        #[cfg(target_os = "android")]
        unsafe {
            let stream = sess.stream_ptr as *mut aaudio::AAudioStream;
            if !stream.is_null() {
                let _ = aaudio::AAudioStream_requestStop(stream);
                let _ = aaudio::AAudioStream_close(stream);
            }
            if sess.processor_ptr != 0 {
                drop(Box::from_raw(sess.processor_ptr as *mut RealtimeCaptureProcessor));
            }
        }

        link::send_bye(&sess.socket, None);
    }
    link::set_targets(&[]);
    SHARED.peak_permille.store(0, Ordering::Relaxed);
    SHARED.server_alive.store(false, Ordering::Relaxed);
    SHARED.dtx_active.store(false, Ordering::Relaxed);
}

pub fn start_engine_multi(targets: &[Target], cfg: StreamConfig) -> Result<(), i32> {
    if targets.is_empty() {
        return Err(-1);
    }
    // A restart, for example after a headset is unplugged, must not turn a muted microphone back on.
    let muted = SHARED.running.load(Ordering::Relaxed) && SHARED.muted.load(Ordering::Relaxed);
    stop_engine();

    let cfg = cfg.sanitized();
    link::set_targets(targets);

    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, AUDIO_SOURCE_UDP_PORT))
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .map_err(|_| -10)?;
    #[cfg(target_os = "android")]
    configure_android_lowdelay_udp_socket(&sock);
    let _ = sock.set_nonblocking(true);

    SHARED.tx_packets.store(0, Ordering::Relaxed);
    SHARED.delay_tenths_ms.store(0, Ordering::Relaxed);
    SHARED.last_pong_ms.store(0, Ordering::Relaxed);
    SHARED.server_alive.store(false, Ordering::Relaxed);
    SHARED.dtx_active.store(false, Ordering::Relaxed);
    SHARED.remote_stop_req.store(false, Ordering::Relaxed);
    SHARED.stream_restart_req.store(false, Ordering::Relaxed);
    SHARED.muted.store(muted, Ordering::Relaxed);
    SHARED.uncompressed_live.store(cfg.uncompressed, Ordering::Relaxed);
    SHARED.running.store(true, Ordering::Release);

    #[cfg(target_os = "android")]
    let (stream_ptr, processor_ptr) = unsafe {
        let mut builder: *mut aaudio::AAudioStreamBuilder = core::ptr::null_mut();
        let rc = aaudio::AAudio_createStreamBuilder(&mut builder);
        if rc != aaudio::AAUDIO_OK || builder.is_null() {
            SHARED.running.store(false, Ordering::Release);
            return Err(-20);
        }

        let req_sr = cfg.sample_rate as i32;
        // With voice processing, phones deliver 20 ms at once. Asking for less gets it earlier.
        let callback_ms = if cfg.voice_dsp && cfg.frame_ms == 10 { 5 } else { cfg.frame_ms };
        let frames_cb = ((cfg.sample_rate * callback_ms) / 1000) as i32;
        let perf = match cfg.frame_ms {
            20 => aaudio::AAUDIO_PERFORMANCE_MODE_POWER_SAVING,
            // Not every phone has this together with voice processing. It falls back by itself.
            _ => aaudio::AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
        };
        let preset = if cfg.voice_dsp {
            aaudio::AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION
        } else {
            aaudio::AAUDIO_INPUT_PRESET_UNPROCESSED
        };

        // Android 13+ (API 33+) native stream attributes
        aaudio::AAudioStreamBuilder_setPackageName(builder, b"com.soundlink.app\0".as_ptr());
        aaudio::AAudioStreamBuilder_setUsage(builder, aaudio::AAUDIO_USAGE_VOICE_COMMUNICATION);
        aaudio::AAudioStreamBuilder_setContentType(builder, aaudio::AAUDIO_CONTENT_TYPE_SPEECH);
        aaudio::AAudioStreamBuilder_setSpatializationBehavior(
            builder,
            aaudio::AAUDIO_SPATIALIZATION_BEHAVIOR_NEVER,
        );
        aaudio::AAudioStreamBuilder_setPrivacySensitive(builder, true);

        aaudio::AAudioStreamBuilder_setDirection(builder, aaudio::AAUDIO_DIRECTION_INPUT);
        aaudio::AAudioStreamBuilder_setSharingMode(builder, aaudio::AAUDIO_SHARING_MODE_SHARED);
        aaudio::AAudioStreamBuilder_setFormat(builder, aaudio::AAUDIO_FORMAT_PCM_I16);
        aaudio::AAudioStreamBuilder_setChannelCount(builder, 1);
        aaudio::AAudioStreamBuilder_setSampleRate(builder, req_sr);
        aaudio::AAudioStreamBuilder_setPerformanceMode(builder, perf);
        aaudio::AAudioStreamBuilder_setInputPreset(builder, preset);
        aaudio::AAudioStreamBuilder_setFramesPerDataCallback(builder, frames_cb);

        let cb_sock = sock.try_clone().map_err(|_| {
            let _ = aaudio::AAudioStreamBuilder_delete(builder);
            SHARED.running.store(false, Ordering::Release);
            -11
        })?;
        let proc_box = Box::new(RealtimeCaptureProcessor::new(cb_sock, cfg, cfg.sample_rate));
        let proc_raw = Box::into_raw(proc_box);

        aaudio::AAudioStreamBuilder_setDataCallback(
            builder,
            aaudio_data_callback,
            proc_raw as *mut c_void,
        );
        aaudio::AAudioStreamBuilder_setErrorCallback(
            builder,
            aaudio_error_callback,
            core::ptr::null_mut(),
        );

        let mut stream: *mut aaudio::AAudioStream = core::ptr::null_mut();
        let open_rc = aaudio::AAudioStreamBuilder_openStream(builder, &mut stream);
        let _ = aaudio::AAudioStreamBuilder_delete(builder);
        if open_rc != aaudio::AAUDIO_OK || stream.is_null() {
            drop(Box::from_raw(proc_raw));
            SHARED.running.store(false, Ordering::Release);
            return Err(open_rc.min(-21));
        }

        let actual_sr = aaudio::AAudioStream_getSampleRate(stream);
        if actual_sr >= 8000 {
            (*proc_raw).reconfigure_rate(actual_sr as u32);
        }

        let start_rc = aaudio::AAudioStream_requestStart(stream);
        if start_rc != aaudio::AAUDIO_OK {
            let _ = aaudio::AAudioStream_close(stream);
            drop(Box::from_raw(proc_raw));
            SHARED.running.store(false, Ordering::Release);
            return Err(start_rc.min(-22));
        }

        (stream as usize, proc_raw as usize)
    };

    let live = Arc::new(AtomicBool::new(true));
    if let Ok(ctrl_sock) = sock.try_clone() {
        let _ = ctrl_sock.set_nonblocking(false);
        spawn_link_threads(ctrl_sock, live.clone());
    }

    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(ActiveSession {
        #[cfg(target_os = "android")]
        stream_ptr,
        #[cfg(target_os = "android")]
        processor_ptr,
        socket: sock,
        live,
    });

    Ok(())
}

#[allow(dead_code)]
pub(crate) fn set_muted_internal(muted: bool) {
    SHARED.muted.store(muted, Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn set_dtx_enabled_internal(enabled: bool) {
    SHARED.dtx_enabled.store(enabled, Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn set_uncompressed_internal(uncompressed: bool) {
    SHARED.uncompressed_live.store(uncompressed, Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn set_denoise_internal(level: u8, keyboard_suppress: bool) {
    SHARED.denoise_level.store(level.min(2), Ordering::Relaxed);
    SHARED.keyboard_suppress.store(keyboard_suppress, Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn set_gain_and_gate_internal(gain_pct: i32, gate_peak: i32) {
    let q12 = ((gain_pct.clamp(0, 400) * 4096) / 100).clamp(0, 16384);
    SHARED.gain_q12.store(q12, Ordering::Relaxed);
    SHARED.gate_peak.store(gate_peak.clamp(0, 8000) as u32, Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn read_telemetry_internal() -> (bool, bool, bool, bool, u32, u32, u32) {
    (
        SHARED.server_alive.load(Ordering::Relaxed),
        SHARED.dtx_active.load(Ordering::Relaxed),
        SHARED.remote_stop_req.load(Ordering::Relaxed),
        SHARED.stream_restart_req.load(Ordering::Relaxed),
        SHARED.delay_tenths_ms.load(Ordering::Relaxed),
        SHARED.peak_permille.load(Ordering::Relaxed),
        SHARED.tx_packets.load(Ordering::Relaxed),
    )
}

#[allow(dead_code)]
pub(crate) fn set_pin_internal(pin: u32) {
    if SHARED.pin.swap(pin, Ordering::Relaxed) != pin {
        link::renew_all();
    }
}

#[allow(dead_code)]
pub(crate) fn start_discovery_internal() {
    SHARED.discovery_running.store(true, Ordering::SeqCst);
    if SHARED.discovery_alive.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::spawn(move || {
        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_UDP_PORT);
        let Ok(sock) = UdpSocket::bind(bind_addr) else {
            SHARED.discovery_alive.store(false, Ordering::SeqCst);
            return;
        };
        let _ = sock.set_broadcast(true);
        let mut rx = [0u8; 256];
        let mut tx = [0u8; 96];

        loop {
            // While nothing is being registered, this only bounds how long the thread outlives
            // `discovery_running`, so it can be long to save power.
            let wait = if link::pairing_tick(&sock) { Duration::from_millis(500) } else { Duration::from_secs(5) };
            let _ = sock.set_read_timeout(Some(wait));
            let received = sock.recv_from(&mut rx);
            if !SHARED.discovery_running.load(Ordering::SeqCst) {
                SHARED.discovery_alive.store(false, Ordering::SeqCst);
                // Discovery may have been started again since the check above.
                if !SHARED.discovery_running.load(Ordering::SeqCst)
                    || SHARED.discovery_alive.swap(true, Ordering::SeqCst)
                {
                    return;
                }
            }
            let Ok((len, src)) = received else {
                continue;
            };
            let SocketAddr::V4(src_v4) = src else {
                continue;
            };
            let packet = &mut rx[..len];
            let (hdr, payload, outdated) = match parse_packet(packet) {
                Ok((hdr, payload)) => (hdr, payload, false),
                Err(ParseError::OtherVersion) => {
                    // The header has kept its layout, which is enough to show the PC in the list.
                    packet[2] = PROTOCOL_VERSION;
                    let Ok((hdr, payload)) = parse_packet(packet) else { continue };
                    if hdr.pkt_type != PacketType::PcBeacon {
                        continue;
                    }
                    (hdr, payload, true)
                }
                Err(_) => continue,
            };
            let pc_ip = *src_v4.ip();
            let pc_port = if hdr.sample_count > 0 {
                hdr.sample_count
            } else {
                DEFAULT_UDP_PORT
            };

            match hdr.pkt_type {
                PacketType::PcBeacon => {
                    let name = clean_device_name(&String::from_utf8_lossy(payload));
                    upsert_discovered_pc(pc_ip, pc_port, name, outdated);
                    let name = local_name();
                    let n = build_packet(PacketType::PhoneReady, 0, 48_000, 0, 1, now_us_u32(), name.as_bytes(), &mut tx);
                    if n > 0 {
                        let _ = sock.send_to(&tx[..n], SocketAddrV4::new(pc_ip, pc_port));
                    }
                }
                PacketType::ConnectInvite => link::on_invite(&sock, (pc_ip, pc_port), payload),
                PacketType::Welcome => link::on_pairing_welcome(&sock, pc_ip, payload, SHARED.pin.load(Ordering::Relaxed)),
                PacketType::Refused => link::on_pairing_refused(pc_ip, payload),
                _ => {}
            }
        }
    });
}

#[allow(dead_code)]
pub(crate) fn stop_discovery_internal() {
    SHARED.discovery_running.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::{connect, Pc};

    pub static TEST_MUTEX: Mutex<()> = Mutex::new(());

    #[test]
    fn threads_end_with_their_session_even_if_the_next_one_has_begun() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        SHARED.running.store(true, Ordering::Release);
        let live = Arc::new(AtomicBool::new(true));
        spawn_link_threads(UdpSocket::bind("127.0.0.1:0").unwrap(), live.clone());
        thread::sleep(Duration::from_millis(300));
        assert_eq!(Arc::strong_count(&live), 3);

        live.store(false, Ordering::Release);
        let end = Instant::now() + Duration::from_secs(3);
        while Arc::strong_count(&live) > 1 && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(Arc::strong_count(&live), 1);
        SHARED.running.store(false, Ordering::Release);
    }

    #[test]
    fn processor_dtx_suppresses_silent_packets() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        connect(&tx, &mut [Pc::new()]);
        SHARED.running.store(true, Ordering::Release);
        SHARED.muted.store(false, Ordering::Relaxed);
        SHARED.dtx_enabled.store(true, Ordering::Relaxed);
        SHARED.uncompressed_live.store(false, Ordering::Relaxed);
        SHARED.denoise_level.store(0, Ordering::Relaxed);
        SHARED.keyboard_suppress.store(false, Ordering::Relaxed);
        SHARED.gain_q12.store(4096, Ordering::Relaxed);
        SHARED.gate_peak.store(200, Ordering::Relaxed);
        SHARED.tx_packets.store(0, Ordering::Relaxed);

        let cfg = StreamConfig {
            sample_rate: 24_000,
            uncompressed: false,
            frame_ms: 20,
            voice_dsp: true,
        };
        let mut proc = RealtimeCaptureProcessor::new(tx, cfg, 24_000);
        proc.hangover_frames = 0;

        let silent = [10i16; 480];
        for _ in 0..10 {
            proc.on_audio_samples(&silent, 0);
        }
        assert_eq!(SHARED.tx_packets.load(Ordering::Relaxed), 0);
        assert!(SHARED.dtx_active.load(Ordering::Relaxed));

        let voice = [4500i16; 480];
        proc.on_audio_samples(&voice, 0);
        assert_eq!(SHARED.tx_packets.load(Ordering::Relaxed), 1);
        assert!(!SHARED.dtx_active.load(Ordering::Relaxed));
    }

    #[test]
    fn processor_simulcasts_to_two_pcs_and_switches_uncompressed_live() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut pcs = [Pc::new(), Pc::new()];
        connect(&tx, &mut pcs);
        SHARED.running.store(true, Ordering::Release);
        SHARED.muted.store(false, Ordering::Relaxed);
        SHARED.dtx_enabled.store(false, Ordering::Relaxed);
        SHARED.uncompressed_live.store(true, Ordering::Relaxed);
        SHARED.denoise_level.store(1, Ordering::Relaxed);
        SHARED.keyboard_suppress.store(true, Ordering::Relaxed);
        SHARED.gain_q12.store(4096, Ordering::Relaxed);
        SHARED.gate_peak.store(0, Ordering::Relaxed);

        let cfg = StreamConfig {
            sample_rate: 48_000,
            uncompressed: true,
            frame_ms: 10,
            voice_dsp: true,
        };
        let mut proc = RealtimeCaptureProcessor::new(tx, cfg, 48_000);
        let voice = [3200i16; 480];
        proc.on_audio_samples(&voice[..240], 100_000);
        proc.on_audio_samples(&voice[240..], 105_000);

        // The time of the first sample, and 512 samples less for the noise suppression.
        for pc in &mut pcs {
            let header = pc.recv().expect("both PCs must receive PCM16");
            assert_eq!((header.pkt_type, header.sample_count), (PacketType::AudioPcm16, 480));
            assert_eq!(header.timestamp_us, 100_000 - 10_666);
        }

        // Live toggle from Uncompressed PCM16 -> Compressed ADPCM4 without restarting stream
        set_uncompressed_internal(false);
        proc.on_audio_samples(&voice, 0);
        for pc in &mut pcs {
            assert_eq!(pc.recv().expect("both PCs must receive ADPCM4").pkt_type, PacketType::AudioAdpcm4);
        }
    }
}
