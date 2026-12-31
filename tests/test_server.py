"""Integration tests for the MicPhone HTTP and WebSocket server."""

from __future__ import annotations

import numpy as np
import pytest
from aiohttp.test_utils import TestClient, TestServer

from micphone.audio import AudioDeviceInfo, AudioJitterBuffer, encode_audio_packet
from micphone.server import MicPhoneServer
from micphone.tailscale import TailscaleStatus


class FakeAudioEngine:
    def __init__(self) -> None:
        self.buffer = AudioJitterBuffer(sample_rate=48000, target_buffer_ms=40.0)
        self.sample_rate = 48000
        self.device = AudioDeviceInfo(
            index=27,
            name="스피커(Steam Streaming Microphone)",
            hostapi="Windows WASAPI",
            max_input_channels=0,
            max_output_channels=2,
            default_samplerate=48000,
            is_virtual=True,
            virtual_label="Steam Streaming Microphone",
            paired_mic_name="마이크(Steam Streaming Microphone)",
            paired_mic_index=28,
        )

    def push_pcm_packet(self, payload: bytes, client_sample_rate: int = 48000) -> None:
        from micphone.audio import decode_audio_packet

        seq, _ts, samples = decode_audio_packet(payload)
        self.buffer.push(samples, seq=seq)

    def switch_device(self, device_index: int) -> AudioDeviceInfo:
        return self.device


@pytest.mark.asyncio
async def test_http_endpoints_and_qr(monkeypatch: pytest.MonkeyPatch):
    monkeypatch.setattr("micphone.server.list_output_devices", lambda: [FakeAudioEngine().device])
    engine = FakeAudioEngine()
    ts = TailscaleStatus(
        installed=True,
        running=True,
        hostname="home-com",
        dns_name="home-com.tailnet.ts.net",
        ipv4="100.64.55.106",
        https_enabled=True,
    )
    server = MicPhoneServer(
        engine,  # type: ignore[arg-type]
        pin="2468",
        public_url="https://home-com.tailnet.ts.net:8765",
        local_url="http://127.0.0.1:8766",
        tailscale_status=ts,
    )

    async with TestClient(TestServer(server.app)) as client:
        for path in ("/", "/pc", "/manifest.webmanifest", "/static/pcm-processor.js"):
            resp = await client.get(path)
            assert resp.status == 200

        status_resp = await client.get("/api/status")
        assert status_resp.status == 200
        status_data = await status_resp.json()
        assert status_data["pin_required"] is True
        assert status_data["connect_url"] == "https://home-com.tailnet.ts.net:8765?pin=2468"

        qr_resp = await client.get("/api/qr.png")
        assert qr_resp.status == 200
        assert qr_resp.content_type == "image/png"
        png = await qr_resp.read()
        assert png.startswith(b"\x89PNG")

        cfg_resp = await client.post("/api/config", json={"gain": 1.5, "target_buffer_ms": 60, "noise_gate": 0.01})
        assert cfg_resp.status == 200
        cfg_data = await cfg_resp.json()
        assert cfg_data["audio"]["stats"]["gain"] == 1.5
        assert cfg_data["audio"]["stats"]["target_buffer_ms"] == 60.0


@pytest.mark.asyncio
async def test_ws_audio_streaming_and_pin_auth(monkeypatch: pytest.MonkeyPatch):
    monkeypatch.setattr("micphone.server.list_output_devices", lambda: [FakeAudioEngine().device])
    engine = FakeAudioEngine()
    server = MicPhoneServer(engine, pin="1234")  # type: ignore[arg-type]

    async with TestClient(TestServer(server.app)) as client:
        # Wrong PIN should block audio until valid auth message
        async with client.ws_connect("/ws/audio") as ws:
            welcome = await ws.receive_json()
            assert welcome["type"] == "welcome"
            assert welcome["authenticated"] is False

            await ws.send_json({"type": "auth", "pin": "0000"})
            err = await ws.receive_json()
            assert err["type"] == "auth_error"

            await ws.send_json({"type": "auth", "pin": "1234"})
            ok = await ws.receive_json()
            assert ok["type"] == "auth_ok"

            await ws.send_json({"type": "hello", "deviceName": "Galaxy S25", "sampleRate": 48000})
            pkt = encode_audio_packet(np.full(480, 0.25, dtype=np.float32), seq=1, client_ts_ms=10)
            await ws.send_bytes(pkt)

            await ws.send_json({"type": "ping", "t": 100.0, "rttMs": 14.2})
            pong = await ws.receive_json()
            assert pong["type"] == "pong"
            assert pong["t"] == 100.0

            stats = engine.buffer.stats()
            assert stats["packets_received"] == 1
            assert stats["rms"] > 0.2
            assert server.active_client is not None
            assert server.active_client.device_name == "Galaxy S25"
