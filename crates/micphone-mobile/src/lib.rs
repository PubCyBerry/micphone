//! Zero-dependency mobile audio transmitter (`libmicphone_mobile.so`).
//!
//! Power-saving engineering highlights:
//! 1. Direct Android NDK `AAudio` `i16` C callback -> AArch64 NEON assembly -> UDP `sendto()`
//!    (zero Java/JNI audio copies, zero ART GC allocations during streaming).
//! 2. Discontinuous Transmission (DTX) with 15-frame hangover: stops radio packet bursts
//!    completely during silence, sending only a 20-byte heartbeat once per second so the
//!    phone's Wi-Fi/5G modem enters micro-sleep.
//! 3. Eco Mode (`power_mode = 0`): `AAUDIO_PERFORMANCE_MODE_POWER_SAVING` + 24 kHz wideband +
//!    20 ms frames + 4:1 IMA ADPCM compression (96 kbps, 8x less radio airtime).
//! 4. Hardware DSP offload (`AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION`): offloads AEC/NS to the
//!    SoC's low-power audio DSP rather than main ARM CPU cores.

#[cfg(target_os = "android")]
mod aaudio;

use core::ffi::c_void;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use micphone_core::adpcm::{self, AdpcmState};
use micphone_core::asm_dsp::process_i16_capture_asm;
use micphone_core::protocol::{
    build_packet, build_pcm16_packet, parse_packet, PacketType, AUDIO_SOURCE_UDP_PORT,
    DISCOVERY_UDP_PORT, FLAG_DTX_SILENCE, FLAG_MUTED, HEADER_SIZE, MAX_SAMPLES_PER_PACKET,
    MAX_UDP_PACKET_SIZE,
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    /// 24 kHz, 20 ms bursts, AAudio POWER_SAVING, 4:1 IMA ADPCM, DTX Silence Suppression
    Eco = 0,
    /// 48 kHz, 10 ms bursts, AAudio NONE, PCM16, DTX Silence Suppression
    Balanced = 1,
    /// 48 kHz, 5 ms bursts, AAudio LOW_LATENCY, PCM16, Always-on stream
    UltraLowLatency = 2,
}

impl PowerMode {
    pub fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Eco,
            2 => Self::UltraLowLatency,
            _ => Self::Balanced,
        }
    }

    pub fn requested_sample_rate(self) -> u32 {
        match self {
            Self::Eco => 24_000,
            Self::Balanced | Self::UltraLowLatency => 48_000,
        }
    }

    pub fn frame_duration_ms(self) -> u32 {
        match self {
            Self::Eco => 20,
            Self::Balanced => 10,
            Self::UltraLowLatency => 5,
        }
    }
}

struct MobileShared {
    running: AtomicBool,
    discovery_running: AtomicBool,
    muted: AtomicBool,
    dtx_active: AtomicBool,
    server_alive: AtomicBool,
    remote_stop_req: AtomicBool,
    gain_q12: AtomicI32,          // 4096 = 100%
    gate_peak: AtomicU32,         // 0..8000 in i16 amplitude units
    peak_permille: AtomicU32,     // 0..1000 for UI meter (read only while screen is on)
    rtt_tenths_ms: AtomicU32,     // 0.1 ms units
    tx_packets: AtomicU32,
    last_pong_ms: AtomicU64,
    discovered_pc_ip: AtomicU32,
    discovered_pc_port: AtomicU32,
    invite_pc_ip: AtomicU32,
    invite_pc_port: AtomicU32,
}

static SHARED: MobileShared = MobileShared {
    running: AtomicBool::new(false),
    discovery_running: AtomicBool::new(false),
    muted: AtomicBool::new(false),
    dtx_active: AtomicBool::new(false),
    server_alive: AtomicBool::new(false),
    remote_stop_req: AtomicBool::new(false),
    gain_q12: AtomicI32::new(4096),
    gate_peak: AtomicU32::new(180),
    peak_permille: AtomicU32::new(0),
    rtt_tenths_ms: AtomicU32::new(0),
    tx_packets: AtomicU32::new(0),
    last_pong_ms: AtomicU64::new(0),
    discovered_pc_ip: AtomicU32::new(0),
    discovered_pc_port: AtomicU32::new(0),
    invite_pc_ip: AtomicU32::new(0),
    invite_pc_port: AtomicU32::new(0),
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

/// Pre-allocated real-time audio callback state (zero heap allocations inside AAudio callback!).
pub struct RealtimeCaptureProcessor {
    socket: UdpSocket,
    target: SocketAddrV4,
    pin: u32,
    power_mode: PowerMode,
    sample_rate: u32,
    frame_samples: usize,

    accum_buf: [i16; MAX_SAMPLES_PER_PACKET],
    accum_len: usize,
    tx_buf: [u8; MAX_UDP_PACKET_SIZE],
    adpcm_payload: [u8; MAX_SAMPLES_PER_PACKET],
    adpcm_state: AdpcmState,

    seq: u32,
    hangover_frames: u32,
    last_heartbeat_ms: u64,
}

impl RealtimeCaptureProcessor {
    pub fn new(
        socket: UdpSocket,
        target: SocketAddrV4,
        pin: u32,
        power_mode: PowerMode,
        actual_sample_rate: u32,
    ) -> Self {
        let sr = if actual_sample_rate >= 8000 {
            actual_sample_rate
        } else {
            power_mode.requested_sample_rate()
        };
        let frame_samples = (((sr * power_mode.frame_duration_ms()) / 1000) as usize)
            .clamp(120, MAX_SAMPLES_PER_PACKET);

        Self {
            socket,
            target,
            pin,
            power_mode,
            sample_rate: sr,
            frame_samples,
            accum_buf: [0i16; MAX_SAMPLES_PER_PACKET],
            accum_len: 0,
            tx_buf: [0u8; MAX_UDP_PACKET_SIZE],
            adpcm_payload: [0u8; MAX_SAMPLES_PER_PACKET],
            adpcm_state: AdpcmState::default(),
            seq: 1,
            hangover_frames: 15,
            last_heartbeat_ms: 0,
        }
    }

    /// Processes incoming hardware `i16` samples in-place without allocating memory.
    #[inline]
    pub fn on_audio_samples(&mut self, mut input: &[i16]) {
        if !SHARED.running.load(Ordering::Relaxed) {
            return;
        }

        if SHARED.muted.load(Ordering::Relaxed) {
            self.accum_len = 0;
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
                    self.pin,
                    &[],
                    &mut self.tx_buf[..HEADER_SIZE],
                );
                if n > 0 {
                    let _ = self.socket.send_to(&self.tx_buf[..n], self.target);
                }
            }
            return;
        }

        while !input.is_empty() {
            let need = self.frame_samples - self.accum_len;
            let take = need.min(input.len());
            self.accum_buf[self.accum_len..self.accum_len + take]
                .copy_from_slice(&input[..take]);
            self.accum_len += take;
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
        let gain_q12 = SHARED.gain_q12.load(Ordering::Relaxed);
        let gate_peak = SHARED.gate_peak.load(Ordering::Relaxed) as u16;

        // Handwritten AArch64 NEON / x86_64 SSE2 single-pass assembly kernel:
        // Q12 gain + i16 saturation + peak + exact 64-bit sum-of-squares VAD energy!
        let metrics = process_i16_capture_asm(&mut self.accum_buf[..n], gain_q12, gate_peak);
        let permille = ((metrics.peak as u32) * 1000) / 32767;
        SHARED.peak_permille.store(permille, Ordering::Relaxed);

        let dtx_enabled = self.power_mode != PowerMode::UltraLowLatency;
        if dtx_enabled {
            // Voice active if frame was not gated and RMS energy exceeds quiet floor
            let energy_floor = ((gate_peak as u64) * (gate_peak as u64)) / 4;
            if !metrics.gated && metrics.mean_square >= energy_floor.max(1600) {
                // ~150-300ms hangover prevents clipping trailing consonants
                self.hangover_frames = if self.power_mode == PowerMode::Eco { 10 } else { 18 };
            } else if self.hangover_frames > 0 {
                self.hangover_frames -= 1;
            }

            if self.hangover_frames == 0 {
                // DTX silence active: pause UDP stream so Wi-Fi/5G modem sleeps!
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
                        self.pin,
                        &[],
                        &mut self.tx_buf[..HEADER_SIZE],
                    );
                    if pkt_len > 0 {
                        let _ = self.socket.send_to(&self.tx_buf[..pkt_len], self.target);
                    }
                }
                return;
            }
        }

        SHARED.dtx_active.store(false, Ordering::Relaxed);
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let ts = now_us_u32();

        let pkt_len = if self.power_mode == PowerMode::Eco {
            let adpcm_bytes = adpcm::encode_block(
                &self.accum_buf[..n],
                &mut self.adpcm_state,
                &mut self.adpcm_payload,
            );
            build_packet(
                PacketType::AudioAdpcm4,
                0,
                self.sample_rate,
                n as u16,
                seq,
                ts,
                self.pin,
                &self.adpcm_payload[..adpcm_bytes],
                &mut self.tx_buf,
            )
        } else {
            build_pcm16_packet(
                0,
                self.sample_rate,
                seq,
                ts,
                self.pin,
                &self.accum_buf[..n],
                &mut self.tx_buf,
            )
        };

        if pkt_len > 0 && self.socket.send_to(&self.tx_buf[..pkt_len], self.target).is_ok() {
            SHARED.tx_packets.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct ActiveSession {
    #[cfg(target_os = "android")]
    stream_ptr: usize,
    #[cfg(target_os = "android")]
    processor_ptr: usize,
    socket: UdpSocket,
    target: SocketAddrV4,
    pin: u32,
}

static SESSION: Mutex<Option<ActiveSession>> = Mutex::new(None);

#[cfg(target_os = "android")]
unsafe extern "C" fn aaudio_data_callback(
    _stream: *mut aaudio::AAudioStream,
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
        proc_ref.on_audio_samples(samples);
    }
    aaudio::AAUDIO_CALLBACK_RESULT_CONTINUE
}

#[cfg(target_os = "android")]
unsafe extern "C" fn aaudio_error_callback(
    _stream: *mut aaudio::AAudioStream,
    _user_data: *mut c_void,
    _error: aaudio::aaudio_result_t,
) {
    // Disconnected audio route (e.g. Bluetooth headset unplugged); signal stop cleanly
    SHARED.running.store(false, Ordering::Release);
}

fn spawn_keepalive_and_ping_loop(sock: UdpSocket, target: SocketAddrV4, pin: u32) {
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));

    let rx_sock = match sock.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };

    // Low-frequency ping thread (once every 2.5s -> minimal wakeups!)
    thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut ping_seq: u32 = 1;
        // Initial Hello handshake
        let hello_len = build_packet(
            PacketType::Hello,
            0,
            48_000,
            0,
            0,
            now_us_u32(),
            pin,
            b"MicPhone-Android",
            &mut buf,
        );
        if hello_len > 0 {
            let _ = sock.send_to(&buf[..hello_len], target);
        }

        while SHARED.running.load(Ordering::Relaxed) {
            let last_rtt = SHARED.rtt_tenths_ms.load(Ordering::Relaxed).min(65535) as u16;
            let n = build_packet(
                PacketType::Ping,
                0,
                48_000,
                last_rtt,
                ping_seq,
                now_us_u32(),
                pin,
                &[],
                &mut buf,
            );
            ping_seq = ping_seq.wrapping_add(1);
            if n > 0 {
                let _ = sock.send_to(&buf[..n], target);
            }

            // Sleep in 250ms slices only to react promptly to stop, or check server timeout
            for _ in 0..10 {
                if !SHARED.running.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(250));
            }

            let last_pong = SHARED.last_pong_ms.load(Ordering::Relaxed);
            if last_pong == 0 || now_ms().saturating_sub(last_pong) > 6000 {
                SHARED.server_alive.store(false, Ordering::Relaxed);
            }
        }
    });

    // Blocking kernel recv loop for Welcome / Pong / remote Mute
    thread::spawn(move || {
        let mut rx = [0u8; 128];
        while SHARED.running.load(Ordering::Relaxed) {
            let Ok((len, _)) = rx_sock.recv_from(&mut rx) else {
                continue;
            };
            let Ok((hdr, _)) = parse_packet(&rx[..len], pin) else {
                continue;
            };
            match hdr.pkt_type {
                PacketType::Welcome | PacketType::Pong => {
                    SHARED.last_pong_ms.store(now_ms(), Ordering::Relaxed);
                    SHARED.server_alive.store(true, Ordering::Relaxed);
                    if hdr.pkt_type == PacketType::Pong {
                        let rtt_us = now_us_u32().wrapping_sub(hdr.timestamp_us);
                        if rtt_us < 5_000_000 {
                            SHARED.rtt_tenths_ms.store(rtt_us / 100, Ordering::Relaxed);
                        }
                    }
                }
                PacketType::Bye => {
                    SHARED.remote_stop_req.store(true, Ordering::Release);
                    break;
                }
                _ => {}
            }
        }
    });
}

pub fn stop_engine() {
    SHARED.running.store(false, Ordering::Release);
    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sess) = guard.take() {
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

        let mut bye = [0u8; HEADER_SIZE];
        let n = build_packet(
            PacketType::Bye,
            0,
            48_000,
            0,
            0,
            now_us_u32(),
            sess.pin,
            &[],
            &mut bye,
        );
        if n > 0 {
            let _ = sess.socket.send_to(&bye[..n], sess.target);
        }
    }
    SHARED.peak_permille.store(0, Ordering::Relaxed);
    SHARED.server_alive.store(false, Ordering::Relaxed);
    SHARED.dtx_active.store(false, Ordering::Relaxed);
}

pub fn start_engine(
    target_ip: Ipv4Addr,
    port: u16,
    pin: u32,
    power_mode: PowerMode,
    voice_dsp: bool,
) -> Result<(), i32> {
    stop_engine();

    // Bind deterministic source port 48767 first so PC's outbound Tailscale beacon to :48767
    // punches Windows Defender Firewall statefully without requiring admin firewall rules!
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, AUDIO_SOURCE_UDP_PORT))
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .map_err(|_| -10)?;
    let _ = sock.set_nonblocking(true);
    let target = SocketAddrV4::new(target_ip, port);

    SHARED.tx_packets.store(0, Ordering::Relaxed);
    SHARED.rtt_tenths_ms.store(0, Ordering::Relaxed);
    SHARED.last_pong_ms.store(0, Ordering::Relaxed);
    SHARED.server_alive.store(false, Ordering::Relaxed);
    SHARED.dtx_active.store(false, Ordering::Relaxed);
    SHARED.remote_stop_req.store(false, Ordering::Relaxed);
    SHARED.muted.store(false, Ordering::Relaxed);
    SHARED.running.store(true, Ordering::Release);

    #[cfg(target_os = "android")]
    let (stream_ptr, processor_ptr) = unsafe {
        let mut builder: *mut aaudio::AAudioStreamBuilder = core::ptr::null_mut();
        let rc = aaudio::AAudio_createStreamBuilder(&mut builder);
        if rc != aaudio::AAUDIO_OK || builder.is_null() {
            SHARED.running.store(false, Ordering::Release);
            return Err(-20);
        }

        let req_sr = power_mode.requested_sample_rate() as i32;
        let frames_cb = ((req_sr as u32 * power_mode.frame_duration_ms()) / 1000) as i32;
        let perf = match power_mode {
            PowerMode::Eco => aaudio::AAUDIO_PERFORMANCE_MODE_POWER_SAVING,
            PowerMode::Balanced => aaudio::AAUDIO_PERFORMANCE_MODE_NONE,
            PowerMode::UltraLowLatency => aaudio::AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
        };
        let preset = if voice_dsp {
            aaudio::AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION
        } else {
            aaudio::AAUDIO_INPUT_PRESET_UNPROCESSED
        };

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
        let proc_box = Box::new(RealtimeCaptureProcessor::new(
            cb_sock,
            target,
            pin,
            power_mode,
            req_sr as u32,
        ));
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

        // Update actual hardware negotiated sample rate if device overrode requested rate
        let actual_sr = aaudio::AAudioStream_getSampleRate(stream);
        if actual_sr >= 8000 {
            (*proc_raw).sample_rate = actual_sr as u32;
            (*proc_raw).frame_samples =
                (((actual_sr as u32 * power_mode.frame_duration_ms()) / 1000) as usize)
                    .clamp(120, MAX_SAMPLES_PER_PACKET);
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

    #[cfg(not(target_os = "android"))]
    let _ = (power_mode, voice_dsp);

    if let Ok(ctrl_sock) = sock.try_clone() {
        let _ = ctrl_sock.set_nonblocking(false);
        spawn_keepalive_and_ping_loop(ctrl_sock, target, pin);
    }

    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(ActiveSession {
        #[cfg(target_os = "android")]
        stream_ptr,
        #[cfg(target_os = "android")]
        processor_ptr,
        socket: sock,
        target,
        pin,
    });

    Ok(())
}

// ============================================================================
// Raw JNI C ABI Exports (zero `jni` crate dependency, zero JNI allocations!)
// ============================================================================

#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeStart(
    _env: *mut c_void,
    _cls: *mut c_void,
    ip_packed: i32,
    port: i32,
    pin: i32,
    power_mode: i32,
    voice_dsp: u8,
) -> i32 {
    let ip = Ipv4Addr::from(ip_packed as u32);
    let p = (port as u16).max(1);
    let pin_u32 = pin.max(0) as u32;
    match start_engine(ip, p, pin_u32, PowerMode::from_i32(power_mode), voice_dsp != 0) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeStop(
    _env: *mut c_void,
    _cls: *mut c_void,
) {
    stop_engine();
}

#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeSetMuted(
    _env: *mut c_void,
    _cls: *mut c_void,
    muted: u8,
) {
    SHARED.muted.store(muted != 0, Ordering::Relaxed);
}

#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeSetGainAndGate(
    _env: *mut c_void,
    _cls: *mut c_void,
    gain_pct: i32,
    gate_peak: i32,
) {
    let q12 = ((gain_pct.clamp(0, 400) * 4096) / 100).clamp(0, 16384);
    SHARED.gain_q12.store(q12, Ordering::Relaxed);
    SHARED.gate_peak.store(gate_peak.clamp(0, 8000) as u32, Ordering::Relaxed);
}

/// Packs live telemetry into a single 64-bit integer register return:
/// - Bit 62: `server_alive` (1 if PC responded within last 6s)
/// - Bit 61: `dtx_active` (1 if radio is sleeping in DTX silence mode)
/// - Bit 60: `remote_stop_req` (1 if PC clicked Stop)
/// - Bits 48..59 (12 bits): RTT in 0.1 ms units (0..409.5 ms)
/// - Bits 32..47 (16 bits): Peak level permille (0..1000)
/// - Bits 0..31  (32 bits): Total transmitted audio packets
#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeReadTelemetry(
    _env: *mut c_void,
    _cls: *mut c_void,
) -> i64 {
    let alive = (SHARED.server_alive.load(Ordering::Relaxed) as u64) << 62;
    let dtx = (SHARED.dtx_active.load(Ordering::Relaxed) as u64) << 61;
    let rstop = (SHARED.remote_stop_req.load(Ordering::Relaxed) as u64) << 60;
    let rtt = ((SHARED.rtt_tenths_ms.load(Ordering::Relaxed).min(4095)) as u64) << 48;
    let peak = ((SHARED.peak_permille.load(Ordering::Relaxed).min(1000)) as u64) << 32;
    let pkts = SHARED.tx_packets.load(Ordering::Relaxed) as u64;
    (alive | dtx | rstop | rtt | peak | pkts) as i64
}

/// Starts background UDP discovery listener on `DISCOVERY_UDP_PORT` (48766) while UI is open.
/// Receives `PcBeacon` (over Tailscale or LAN/USB) and `ConnectInvite` (when user clicks Connect on PC).
#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeStartDiscovery(
    _env: *mut c_void,
    _cls: *mut c_void,
    pin: i32,
) {
    if SHARED.discovery_running.swap(true, Ordering::AcqRel) {
        return;
    }
    let pin_u32 = pin.max(0) as u32;
    thread::spawn(move || {
        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_UDP_PORT);
        let Ok(sock) = UdpSocket::bind(bind_addr) else {
            SHARED.discovery_running.store(false, Ordering::Release);
            return;
        };
        let _ = sock.set_broadcast(true);
        let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));
        let mut rx = [0u8; 256];
        let mut tx = [0u8; 96];

        while SHARED.discovery_running.load(Ordering::Relaxed) {
            let Ok((len, src)) = sock.recv_from(&mut rx) else {
                continue;
            };
            let std::net::SocketAddr::V4(src_v4) = src else {
                continue;
            };
            let Ok((hdr, _payload)) = parse_packet(&rx[..len], pin_u32) else {
                continue;
            };
            let pc_ip_u32 = u32::from(*src_v4.ip());
            let pc_port = if hdr.sample_count > 0 {
                hdr.sample_count as u32
            } else {
                48765
            };

            match hdr.pkt_type {
                PacketType::PcBeacon | PacketType::DiscoverResp => {
                    SHARED.discovered_pc_ip.store(pc_ip_u32, Ordering::Relaxed);
                    SHARED.discovered_pc_port.store(pc_port, Ordering::Relaxed);

                    // Reply PhoneReady so this phone lights up as "App Ready" in PC's Servers list!
                    let n = build_packet(
                        PacketType::PhoneReady,
                        0,
                        48_000,
                        0,
                        1,
                        now_us_u32(),
                        pin_u32,
                        b"Android MicPhone",
                        &mut tx,
                    );
                    if n > 0 {
                        let _ = sock.send_to(
                            &tx[..n],
                            SocketAddrV4::new(*src_v4.ip(), pc_port as u16),
                        );
                    }
                }
                PacketType::ConnectInvite => {
                    SHARED.discovered_pc_ip.store(pc_ip_u32, Ordering::Relaxed);
                    SHARED.discovered_pc_port.store(pc_port, Ordering::Relaxed);
                    SHARED.invite_pc_ip.store(pc_ip_u32, Ordering::Relaxed);
                    SHARED.invite_pc_port.store(pc_port, Ordering::Release);
                }
                PacketType::Bye => {
                    if SHARED.running.load(Ordering::Relaxed) {
                        SHARED.remote_stop_req.store(true, Ordering::Release);
                    }
                }
                _ => {}
            }
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeStopDiscovery(
    _env: *mut c_void,
    _cls: *mut c_void,
) {
    SHARED.discovery_running.store(false, Ordering::Release);
}

/// Polls discovered PC & pending PC-initiated ConnectInvite in one `jlong`:
/// - Bit 62: `1` if PC clicked Connect (`ConnectInvite` pending — auto-consumed on read!)
/// - Bits 32..47: PC UDP audio port
/// - Bits 0..31:  PC packed IPv4 (`u32`)
#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativePollDiscovery(
    _env: *mut c_void,
    _cls: *mut c_void,
) -> i64 {
    let inv_port = SHARED.invite_pc_port.swap(0, Ordering::AcqRel);
    if inv_port > 0 {
        let inv_ip = SHARED.invite_pc_ip.swap(0, Ordering::Relaxed) as u64;
        return ((1u64 << 62) | ((inv_port as u64) << 32) | inv_ip) as i64;
    }
    let ip = SHARED.discovered_pc_ip.load(Ordering::Relaxed) as u64;
    let port = SHARED.discovered_pc_port.load(Ordering::Relaxed) as u64;
    if ip == 0 {
        return 0;
    }
    (((port & 0xFFFF) << 32) | ip) as i64
}

/// Sends a fast `DiscoverReq` probe to `candidate_ip:port` and returns `1` if a valid
/// MicPhone PC receiver responds within `timeout_ms`, else `0`.
#[no_mangle]
pub extern "system" fn Java_com_micphone_app_NativeEngine_nativeProbeHost(
    _env: *mut c_void,
    _cls: *mut c_void,
    ip_packed: i32,
    port: i32,
    pin: i32,
    timeout_ms: i32,
) -> i32 {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return 0;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(timeout_ms.clamp(50, 2000) as u64)));
    let target = SocketAddrV4::new(Ipv4Addr::from(ip_packed as u32), (port as u16).max(1));
    let pin_u32 = pin.max(0) as u32;

    let mut buf = [0u8; 96];
    let n = build_packet(
        PacketType::DiscoverReq,
        0,
        48_000,
        0,
        1,
        now_us_u32(),
        pin_u32,
        &[],
        &mut buf,
    );
    if n == 0 || sock.send_to(&buf[..n], target).is_err() {
        return 0;
    }
    if let Ok((rlen, _)) = sock.recv_from(&mut buf) {
        if let Ok((hdr, _)) = parse_packet(&buf[..rlen], pin_u32) {
            if hdr.pkt_type == PacketType::DiscoverResp {
                return 1;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_dtx_suppresses_silent_packets() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_millis(30))).unwrap();
        let target = match rx.local_addr().unwrap() {
            std::net::SocketAddr::V4(v4) => v4,
            _ => unreachable!(),
        };

        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        SHARED.running.store(true, Ordering::Release);
        SHARED.muted.store(false, Ordering::Relaxed);
        SHARED.gain_q12.store(4096, Ordering::Relaxed);
        SHARED.gate_peak.store(200, Ordering::Relaxed);
        SHARED.tx_packets.store(0, Ordering::Relaxed);

        let mut proc = RealtimeCaptureProcessor::new(tx, target, 0, PowerMode::Eco, 24_000);
        proc.hangover_frames = 0;

        // Feed 10 silent 20ms frames -> should enter DTX immediately and transmit 0 audio packets!
        let silent = [10i16; 480];
        for _ in 0..10 {
            proc.on_audio_samples(&silent);
        }
        assert_eq!(SHARED.tx_packets.load(Ordering::Relaxed), 0);
        assert!(SHARED.dtx_active.load(Ordering::Relaxed));

        // Feed active voice frame -> immediately wakes from DTX and sends ADPCM4 packet!
        let voice = [4500i16; 480];
        proc.on_audio_samples(&voice);
        assert_eq!(SHARED.tx_packets.load(Ordering::Relaxed), 1);
        assert!(!SHARED.dtx_active.load(Ordering::Relaxed));
    }
}
