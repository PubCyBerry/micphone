"""Audio output engine, jitter buffer, and virtual microphone device discovery."""

from __future__ import annotations

import logging
import struct
import threading
import time
from dataclasses import dataclass
from typing import Any

import numpy as np
import sounddevice as sd

logger = logging.getLogger(__name__)

# Packet binary header: 4-byte magic b"MP01", uint32 seq, uint32 client_ts_ms
PACKET_HEADER_FORMAT = "<4sII"
PACKET_HEADER_SIZE = struct.calcsize(PACKET_HEADER_FORMAT)
PACKET_MAGIC = b"MP01"

# Ordered priority for host APIs when matching virtual audio devices
HOSTAPI_PRIORITY = [
    "Windows WASAPI",
    "Core Audio",
    "PipeWire",
    "PulseAudio",
    "Windows DirectSound",
    "MME",
    "ALSA",
]

# Virtual cable patterns: (priority, output_match, paired_input_match, label)
VIRTUAL_CABLE_PATTERNS: list[tuple[int, str, str, str]] = [
    (1, "cable input", "cable output", "VB-Audio Virtual Cable"),
    (2, "steam streaming microphone", "steam streaming microphone", "Steam Streaming Microphone"),
    (3, "voicemeeter input", "voicemeeter output", "VoiceMeeter"),
    (4, "voicemeeter aux input", "voicemeeter aux output", "VoiceMeeter AUX"),
    (5, "virtual audio cable", "virtual audio cable", "Virtual Audio Cable"),
    (6, "blackhole", "blackhole", "BlackHole"),
]


@dataclass(frozen=True)
class AudioDeviceInfo:
    """Normalized description of a host audio device."""

    index: int
    name: str
    hostapi: str
    max_input_channels: int
    max_output_channels: int
    default_samplerate: int
    is_virtual: bool
    virtual_label: str | None = None
    paired_mic_name: str | None = None
    paired_mic_index: int | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "index": self.index,
            "name": self.name,
            "hostapi": self.hostapi,
            "max_input_channels": self.max_input_channels,
            "max_output_channels": self.max_output_channels,
            "default_samplerate": self.default_samplerate,
            "is_virtual": self.is_virtual,
            "virtual_label": self.virtual_label,
            "paired_mic_name": self.paired_mic_name,
            "paired_mic_index": self.paired_mic_index,
        }


def _hostapi_rank(hostapi_name: str) -> int:
    for idx, name in enumerate(HOSTAPI_PRIORITY):
        if name.lower() in hostapi_name.lower():
            return idx
    if "wdm-ks" in hostapi_name.lower():
        return 999
    return len(HOSTAPI_PRIORITY)


def _match_virtual_pattern(name: str) -> tuple[int, str, str] | None:
    lower = name.lower()
    for priority, out_pat, in_pat, label in VIRTUAL_CABLE_PATTERNS:
        if out_pat in lower:
            return priority, in_pat, label
    return None


def list_output_devices(include_wdm_ks: bool = False) -> list[AudioDeviceInfo]:
    """Return all available output devices, annotating detected virtual mic cables."""
    hostapis = sd.query_hostapis()
    raw_devices = sd.query_devices()

    inputs_by_api: list[tuple[int, str, str]] = []
    for idx, dev in enumerate(raw_devices):
        if dev["max_input_channels"] > 0:
            api_name = hostapis[dev["hostapi"]]["name"]
            inputs_by_api.append((idx, dev["name"], api_name))

    results: list[AudioDeviceInfo] = []
    for idx, dev in enumerate(raw_devices):
        if dev["max_output_channels"] <= 0:
            continue
        api_name = hostapis[dev["hostapi"]]["name"]
        if not include_wdm_ks and "wdm-ks" in api_name.lower():
            continue

        match = _match_virtual_pattern(dev["name"])
        is_virtual = match is not None
        virtual_label = match[2] if match else None
        paired_mic_name: str | None = None
        paired_mic_index: int | None = None

        if match is not None:
            in_pat = match[1]
            # Prefer matching input in the same host API first, then any input
            same_api = [
                (i_idx, i_name)
                for i_idx, i_name, i_api in inputs_by_api
                if in_pat in i_name.lower() and i_api == api_name
            ]
            any_api = [
                (i_idx, i_name)
                for i_idx, i_name, _ in inputs_by_api
                if in_pat in i_name.lower()
            ]
            candidates = same_api or any_api
            if candidates:
                paired_mic_index, paired_mic_name = candidates[0]

        results.append(
            AudioDeviceInfo(
                index=idx,
                name=dev["name"],
                hostapi=api_name,
                max_input_channels=int(dev["max_input_channels"]),
                max_output_channels=int(dev["max_output_channels"]),
                default_samplerate=int(round(dev["default_samplerate"])),
                is_virtual=is_virtual,
                virtual_label=virtual_label,
                paired_mic_name=paired_mic_name,
                paired_mic_index=paired_mic_index,
            )
        )

    results.sort(
        key=lambda d: (
            0 if d.is_virtual else 1,
            _match_virtual_pattern(d.name)[0] if _match_virtual_pattern(d.name) else 99,
            _hostapi_rank(d.hostapi),
            d.index,
        )
    )
    return results


def find_device_by_query(query: str | int | None) -> AudioDeviceInfo | None:
    """Find an output device by numeric index or case-insensitive substring."""
    devices = list_output_devices()
    if query is None:
        return find_best_virtual_output(devices)

    if isinstance(query, int) or (isinstance(query, str) and query.isdigit()):
        target_idx = int(query)
        for dev in devices:
            if dev.index == target_idx:
                return dev
        return None

    q = query.lower().strip()
    matches = [d for d in devices if q in d.name.lower()]
    if not matches:
        return None
    matches.sort(key=lambda d: (_hostapi_rank(d.hostapi), d.index))
    return matches[0]


def find_best_virtual_output(devices: list[AudioDeviceInfo] | None = None) -> AudioDeviceInfo | None:
    """Pick the best virtual loopback output device, or None if no virtual cable exists."""
    devs = devices if devices is not None else list_output_devices()
    virtuals = [d for d in devs if d.is_virtual]
    if not virtuals:
        return None
    return virtuals[0]


def probe_loopback(out_device_index: int, in_device_index: int, duration_s: float = 0.25) -> float:
    """Verify whether writing audio to out_device_index arrives at in_device_index.

    Returns the peak amplitude observed on the paired input device.
    """
    out_info = sd.query_devices(out_device_index)
    in_info = sd.query_devices(in_device_index)
    out_sr = int(round(out_info["default_samplerate"])) or 48000
    in_sr = int(round(in_info["default_samplerate"])) or 48000
    out_ch = min(2, int(out_info["max_output_channels"]))
    in_ch = min(2, int(in_info["max_input_channels"]))

    t = np.arange(int(out_sr * duration_s), dtype=np.float32) / out_sr
    tone = (0.15 * np.sin(2.0 * np.pi * 440.0 * t)).astype(np.float32)
    out_buf = np.column_stack([tone] * out_ch) if out_ch > 1 else tone[:, None]

    with sd.InputStream(device=in_device_index, samplerate=in_sr, channels=in_ch) as istream:
        with sd.OutputStream(device=out_device_index, samplerate=out_sr, channels=out_ch) as ostream:
            ostream.write(out_buf)
            recorded, _ = istream.read(int(in_sr * duration_s))

    return float(np.max(np.abs(recorded))) if recorded.size else 0.0


def decode_audio_packet(payload: bytes) -> tuple[int, int, np.ndarray]:
    """Decode a binary audio frame into (seq, client_ts_ms, float32 mono samples).

    Supports both framed MP01 packets and raw int16 little-endian PCM frames.
    """
    if len(payload) >= PACKET_HEADER_SIZE and payload[:4] == PACKET_MAGIC:
        _, seq, client_ts_ms = struct.unpack(PACKET_HEADER_FORMAT, payload[:PACKET_HEADER_SIZE])
        pcm_bytes = payload[PACKET_HEADER_SIZE:]
    else:
        seq = -1
        client_ts_ms = 0
        pcm_bytes = payload

    usable_len = len(pcm_bytes) - (len(pcm_bytes) % 2)
    if usable_len <= 0:
        return seq, client_ts_ms, np.zeros(0, dtype=np.float32)

    pcm_i16 = np.frombuffer(pcm_bytes[:usable_len], dtype="<i2")
    samples = pcm_i16.astype(np.float32) / 32768.0
    return seq, client_ts_ms, samples


def encode_audio_packet(samples: np.ndarray, seq: int = 0, client_ts_ms: int = 0) -> bytes:
    """Encode float32 [-1.0, 1.0] mono samples into an MP01 binary packet."""
    clipped = np.clip(samples, -1.0, 1.0)
    pcm_i16 = np.round(clipped * 32767.0).astype("<i2")
    header = struct.pack(PACKET_HEADER_FORMAT, PACKET_MAGIC, seq & 0xFFFFFFFF, client_ts_ms & 0xFFFFFFFF)
    return header + pcm_i16.tobytes()


def resample_linear(samples: np.ndarray, src_rate: int, dst_rate: int) -> np.ndarray:
    """Resample 1D float32 audio cleanly when client and device rates differ."""
    if src_rate == dst_rate or samples.size == 0:
        return samples
    dst_len = max(1, int(round(samples.size * dst_rate / src_rate)))
    x_old = np.linspace(0.0, 1.0, num=samples.size, endpoint=False)
    x_new = np.linspace(0.0, 1.0, num=dst_len, endpoint=False)
    return np.interp(x_new, x_old, samples).astype(np.float32)


class AudioJitterBuffer:
    """Thread-safe ring buffer with pre-buffering, overrun capping, and DSP."""

    def __init__(self, sample_rate: int = 48000, target_buffer_ms: float = 40.0, max_capacity_ms: float = 500.0):
        self.sample_rate = sample_rate
        self.capacity = max(4096, int(sample_rate * max_capacity_ms / 1000.0))
        self._buf = np.zeros(self.capacity, dtype=np.float32)
        self._read_pos = 0
        self._write_pos = 0
        self._size = 0
        self._lock = threading.Lock()

        self.target_buffer_ms = float(np.clip(target_buffer_ms, 10.0, 250.0))
        self._primed = False
        self._muted = False
        self._gain = 1.0
        self._noise_gate_threshold = 0.0
        self._gate_envelope = 1.0

        self._last_seq: int | None = None
        self.packets_received = 0
        self.packets_lost = 0
        self.underruns = 0
        self.overruns = 0
        self.last_rms = 0.0
        self.last_peak = 0.0
        self.last_packet_time = 0.0

    @property
    def target_samples(self) -> int:
        return int(self.sample_rate * self.target_buffer_ms / 1000.0)

    @property
    def max_samples(self) -> int:
        return min(self.capacity - 1, max(self.target_samples * 4, int(self.sample_rate * 0.24)))

    def set_sample_rate(self, sample_rate: int) -> None:
        with self._lock:
            if sample_rate == self.sample_rate:
                return
            self.sample_rate = sample_rate
            self.capacity = max(4096, int(sample_rate * 0.5))
            self._buf = np.zeros(self.capacity, dtype=np.float32)
            self._read_pos = 0
            self._write_pos = 0
            self._size = 0
            self._primed = False

    def configure(
        self,
        *,
        target_buffer_ms: float | None = None,
        gain: float | None = None,
        noise_gate: float | None = None,
        muted: bool | None = None,
    ) -> None:
        with self._lock:
            if target_buffer_ms is not None:
                self.target_buffer_ms = float(np.clip(target_buffer_ms, 10.0, 250.0))
            if gain is not None:
                self._gain = float(np.clip(gain, 0.0, 4.0))
            if noise_gate is not None:
                self._noise_gate_threshold = float(np.clip(noise_gate, 0.0, 0.2))
            if muted is not None:
                self._muted = bool(muted)

    def reset(self) -> None:
        with self._lock:
            self._read_pos = 0
            self._write_pos = 0
            self._size = 0
            self._primed = False
            self._last_seq = None
            self.last_rms = 0.0
            self.last_peak = 0.0

    def push(self, samples: np.ndarray, seq: int = -1) -> None:
        if samples.size == 0:
            return

        with self._lock:
            self.packets_received += 1
            self.last_packet_time = time.monotonic()
            if seq >= 0:
                if self._last_seq is not None and seq > self._last_seq + 1:
                    self.packets_lost += seq - self._last_seq - 1
                self._last_seq = seq

            if self._muted:
                self.last_rms = 0.0
                self.last_peak = 0.0
                return

            processed = samples
            if self._gain != 1.0:
                processed = processed * self._gain

            rms = float(np.sqrt(np.mean(processed * processed)))
            if self._noise_gate_threshold > 0.0:
                target_env = 1.0 if rms >= self._noise_gate_threshold else 0.0
                alpha = 0.35 if target_env > self._gate_envelope else 0.12
                self._gate_envelope += alpha * (target_env - self._gate_envelope)
                processed = processed * self._gate_envelope
                rms *= self._gate_envelope

            peak = float(np.max(np.abs(processed)))
            if peak > 0.98:
                processed = np.tanh(processed)
                peak = float(np.max(np.abs(processed)))

            self.last_rms = rms
            self.last_peak = peak

            n = processed.size
            if n >= self.capacity:
                processed = processed[-self.max_samples :]
                n = processed.size

            # Drop oldest samples if buffer exceeds latency ceiling
            max_allowed = self.max_samples
            if self._size + n > max_allowed:
                drop = (self._size + n) - self.target_samples
                drop = min(drop, self._size)
                if drop > 0:
                    self._read_pos = (self._read_pos + drop) % self.capacity
                    self._size -= drop
                    self.overruns += 1

            first = min(n, self.capacity - self._write_pos)
            self._buf[self._write_pos : self._write_pos + first] = processed[:first]
            if first < n:
                rem = n - first
                self._buf[0:rem] = processed[first:]
            self._write_pos = (self._write_pos + n) % self.capacity
            self._size += n

            if not self._primed and self._size >= self.target_samples:
                self._primed = True

    def pop(self, frames: int) -> np.ndarray:
        out = np.zeros(frames, dtype=np.float32)
        with self._lock:
            if self._muted:
                self._read_pos = 0
                self._write_pos = 0
                self._size = 0
                self._primed = False
                return out

            if not self._primed:
                if self._size >= self.target_samples:
                    self._primed = True
                else:
                    return out

            if self._size < frames:
                # Partial drain with quick fade-out to avoid click on underrun
                avail = self._size
                if avail > 0:
                    first = min(avail, self.capacity - self._read_pos)
                    out[:first] = self._buf[self._read_pos : self._read_pos + first]
                    if first < avail:
                        out[first:avail] = self._buf[0 : avail - first]
                    fade_len = min(avail, 64)
                    out[avail - fade_len : avail] *= np.linspace(1.0, 0.0, fade_len, dtype=np.float32)
                    self._read_pos = (self._read_pos + avail) % self.capacity
                    self._size = 0
                self._primed = False
                self.underruns += 1
                return out

            first = min(frames, self.capacity - self._read_pos)
            out[:first] = self._buf[self._read_pos : self._read_pos + first]
            if first < frames:
                rem = frames - first
                out[first:] = self._buf[0:rem]
            self._read_pos = (self._read_pos + frames) % self.capacity
            self._size -= frames
            return out

    def stats(self) -> dict[str, Any]:
        with self._lock:
            buf_ms = round((self._size / self.sample_rate) * 1000.0, 1) if self.sample_rate else 0.0
            active = (time.monotonic() - self.last_packet_time) < 0.5 if self.last_packet_time else False
            return {
                "buffer_ms": buf_ms,
                "target_buffer_ms": self.target_buffer_ms,
                "primed": self._primed,
                "muted": self._muted,
                "gain": self._gain,
                "noise_gate": self._noise_gate_threshold,
                "rms": round(self.last_rms, 4),
                "peak": round(self.last_peak, 4),
                "packets_received": self.packets_received,
                "packets_lost": self.packets_lost,
                "underruns": self.underruns,
                "overruns": self.overruns,
                "receiving": active,
            }


class AudioOutputEngine:
    """Manages the PortAudio output stream feeding the virtual microphone cable."""

    def __init__(
        self,
        device_query: str | int | None = None,
        target_buffer_ms: float = 40.0,
        blocksize: int = 256,
    ):
        self.buffer = AudioJitterBuffer(sample_rate=48000, target_buffer_ms=target_buffer_ms)
        self.blocksize = blocksize
        self._stream: sd.OutputStream | None = None
        self._device: AudioDeviceInfo | None = None
        self._channels = 2
        self._sample_rate = 48000
        self._stream_lock = threading.Lock()
        self._initial_query = device_query

    @property
    def device(self) -> AudioDeviceInfo | None:
        return self._device

    @property
    def sample_rate(self) -> int:
        return self._sample_rate

    def start(self, device_query: str | int | None = None) -> AudioDeviceInfo:
        query = device_query if device_query is not None else self._initial_query
        dev = find_device_by_query(query)
        if dev is None:
            devices = list_output_devices()
            if not devices:
                raise RuntimeError("No audio output devices found on this system.")
            # Fallback to system default output if no virtual cable was explicitly found
            default_out = sd.default.device[1]
            dev = next((d for d in devices if d.index == default_out), devices[0])

        return self._open_stream(dev)

    def _open_stream(self, dev: AudioDeviceInfo) -> AudioDeviceInfo:
        with self._stream_lock:
            self._close_stream_locked()

            channels = min(2, max(1, dev.max_output_channels))
            sr = dev.default_samplerate or 48000

            # Try 48000 Hz first if supported by the device for crisp voice quality
            for candidate_sr in ([48000, sr] if sr != 48000 else [48000]):
                try:
                    sd.check_output_settings(device=dev.index, samplerate=candidate_sr, channels=channels)
                    sr = candidate_sr
                    break
                except Exception:
                    continue

            self._device = dev
            self._channels = channels
            self._sample_rate = sr
            self.buffer.set_sample_rate(sr)

            def callback(outdata: np.ndarray, frames: int, _time_info: Any, _status: sd.CallbackFlags) -> None:
                mono = self.buffer.pop(frames)
                if self._channels == 1:
                    outdata[:, 0] = mono
                else:
                    for ch in range(self._channels):
                        outdata[:, ch] = mono

            stream = sd.OutputStream(
                device=dev.index,
                samplerate=sr,
                channels=channels,
                dtype="float32",
                blocksize=self.blocksize,
                latency="low",
                callback=callback,
            )
            stream.start()
            self._stream = stream
            logger.info(
                "Opened audio output stream: [%d] %s (%s, %d Hz, %d ch)",
                dev.index,
                dev.name,
                dev.hostapi,
                sr,
                channels,
            )
            return dev

    def switch_device(self, device_index: int) -> AudioDeviceInfo:
        dev = find_device_by_query(device_index)
        if dev is None:
            raise ValueError(f"Audio output device {device_index} not found.")
        return self._open_stream(dev)

    def push_pcm_packet(self, payload: bytes, client_sample_rate: int = 48000) -> None:
        seq, _ts, samples = decode_audio_packet(payload)
        if samples.size == 0:
            return
        if client_sample_rate != self._sample_rate:
            samples = resample_linear(samples, client_sample_rate, self._sample_rate)
        self.buffer.push(samples, seq=seq)

    def _close_stream_locked(self) -> None:
        if self._stream is not None:
            try:
                self._stream.stop()
                self._stream.close()
            except Exception:
                logger.exception("Error closing audio stream")
            finally:
                self._stream = None

    def stop(self) -> None:
        with self._stream_lock:
            self._close_stream_locked()
            self.buffer.reset()
