"""Unit tests for audio framing, jitter buffering, resampling, and virtual device matching."""

from __future__ import annotations

import numpy as np
import pytest

from micphone import audio


def test_packet_encode_decode_roundtrip():
    samples = np.array([0.0, 0.5, -0.5, 1.0, -1.0], dtype=np.float32)
    pkt = audio.encode_audio_packet(samples, seq=42, client_ts_ms=12345)
    seq, ts, decoded = audio.decode_audio_packet(pkt)

    assert seq == 42
    assert ts == 12345
    assert decoded.shape == samples.shape
    np.testing.assert_allclose(decoded, samples, atol=1e-4)


def test_decode_raw_pcm_fallback():
    raw = np.array([0, 16384, -16384], dtype="<i2").tobytes()
    seq, ts, decoded = audio.decode_audio_packet(raw)
    assert seq == -1
    assert ts == 0
    np.testing.assert_allclose(decoded, [0.0, 0.5, -0.5], atol=1e-4)


def test_resample_linear_length_and_continuity():
    src_rate = 44100
    dst_rate = 48000
    t = np.arange(4410, dtype=np.float32) / src_rate
    sine = np.sin(2.0 * np.pi * 440.0 * t).astype(np.float32)
    out = audio.resample_linear(sine, src_rate, dst_rate)
    assert out.shape == (4800,)
    assert abs(float(np.max(out)) - 1.0) < 0.02


def test_jitter_buffer_prebuffer_and_drain():
    buf = audio.AudioJitterBuffer(sample_rate=1000, target_buffer_ms=40.0)
    # 20ms pushed -> not primed yet, should output silence
    chunk1 = np.full(20, 0.25, dtype=np.float32)
    buf.push(chunk1, seq=0)
    out1 = buf.pop(10)
    assert np.all(out1 == 0.0)

    # Another 20ms -> reaches 40ms target, now primed
    chunk2 = np.full(20, 0.5, dtype=np.float32)
    buf.push(chunk2, seq=1)
    out2 = buf.pop(20)
    np.testing.assert_allclose(out2, chunk1, atol=1e-6)
    out3 = buf.pop(20)
    np.testing.assert_allclose(out3, chunk2, atol=1e-6)

    # Drained -> triggers underrun on next pop
    out4 = buf.pop(10)
    assert np.all(out4 == 0.0)
    assert buf.stats()["underruns"] == 1


def test_jitter_buffer_packet_loss_and_overrun():
    buf = audio.AudioJitterBuffer(sample_rate=1000, target_buffer_ms=20.0, max_capacity_ms=200.0)
    buf.push(np.ones(20, dtype=np.float32) * 0.1, seq=10)
    buf.push(np.ones(20, dtype=np.float32) * 0.1, seq=13)  # missed 11, 12
    assert buf.stats()["packets_lost"] == 2

    # Push burst exceeding max_samples (240ms clamped to capacity-1 = 199)
    for seq in range(14, 30):
        buf.push(np.ones(20, dtype=np.float32) * 0.2, seq=seq)
    assert buf.stats()["overruns"] > 0
    assert buf.stats()["buffer_ms"] <= 200.0


def test_jitter_buffer_mute_and_gain():
    buf = audio.AudioJitterBuffer(sample_rate=1000, target_buffer_ms=10.0)
    buf.configure(gain=2.0)
    buf.push(np.full(20, 0.2, dtype=np.float32), seq=0)
    out = buf.pop(10)
    np.testing.assert_allclose(out, 0.4, atol=1e-6)

    buf.configure(muted=True)
    out_muted = buf.pop(10)
    assert np.all(out_muted == 0.0)


def test_virtual_device_matching_korean_windows(monkeypatch: pytest.MonkeyPatch):
    fake_hostapis = [
        {"name": "MME"},
        {"name": "Windows WASAPI"},
    ]
    fake_devices = [
        {"name": "스피커(Realtek(R) Audio)", "hostapi": 1, "max_input_channels": 0, "max_output_channels": 2, "default_samplerate": 48000.0},
        {"name": "스피커(Steam Streaming Microphone)", "hostapi": 1, "max_input_channels": 0, "max_output_channels": 2, "default_samplerate": 48000.0},
        {"name": "마이크(Steam Streaming Microphone)", "hostapi": 1, "max_input_channels": 1, "max_output_channels": 0, "default_samplerate": 44100.0},
        {"name": "CABLE Input (VB-Audio Virtual Cable)", "hostapi": 1, "max_input_channels": 0, "max_output_channels": 2, "default_samplerate": 48000.0},
        {"name": "CABLE Output (VB-Audio Virtual Cable)", "hostapi": 1, "max_input_channels": 2, "max_output_channels": 0, "default_samplerate": 48000.0},
    ]

    monkeypatch.setattr(audio.sd, "query_hostapis", lambda *a, **kw: fake_hostapis)
    monkeypatch.setattr(audio.sd, "query_devices", lambda *a, **kw: fake_devices)

    devices = audio.list_output_devices()
    assert len(devices) == 3
    best = audio.find_best_virtual_output(devices)
    assert best is not None
    # VB-Audio Virtual Cable has top priority when present
    assert best.virtual_label == "VB-Audio Virtual Cable"
    assert best.paired_mic_name == "CABLE Output (VB-Audio Virtual Cable)"

    steam = audio.find_device_by_query("Steam Streaming Microphone")
    assert steam is not None
    assert steam.paired_mic_name == "마이크(Steam Streaming Microphone)"
