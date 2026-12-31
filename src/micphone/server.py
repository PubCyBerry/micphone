"""HTTP & WebSocket server bridging the phone microphone to PC audio output."""

from __future__ import annotations

import asyncio
import json
import logging
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from aiohttp import WSMsgType, web

from .audio import (
    AudioOutputEngine,
    find_device_by_query,
    list_output_devices,
    probe_loopback,
)
from .tailscale import TailscaleServeManager, TailscaleStatus, get_qr_png_bytes, get_tailscale_status

logger = logging.getLogger(__name__)

WEB_DIR = Path(__file__).resolve().parent / "web"


@dataclass
class PhoneClientSession:
    client_id: str
    device_name: str
    remote_ip: str
    sample_rate: int
    connected_at: float
    muted: bool = False
    rtt_ms: float | None = None
    ws: web.WebSocketResponse = field(repr=False, default=None)  # type: ignore[assignment]

    def to_dict(self) -> dict[str, Any]:
        return {
            "client_id": self.client_id,
            "device_name": self.device_name,
            "remote_ip": self.remote_ip,
            "sample_rate": self.sample_rate,
            "connected_at": self.connected_at,
            "uptime_s": round(max(0.0, time.time() - self.connected_at), 1),
            "muted": self.muted,
            "rtt_ms": self.rtt_ms,
        }


class MicPhoneServer:
    """Async aiohttp application serving the Phone Mic PWA, PC Dashboard, and WS streams."""

    def __init__(
        self,
        audio_engine: AudioOutputEngine,
        *,
        pin: str | None = None,
        public_url: str | None = None,
        local_url: str | None = None,
        tailscale_status: TailscaleStatus | None = None,
    ):
        self.audio = audio_engine
        self.pin = pin.strip() if pin else None
        self.public_url = public_url
        self.local_url = local_url
        self.tailscale_status = tailscale_status or TailscaleStatus(installed=False, running=False)

        self.active_client: PhoneClientSession | None = None
        self.dashboard_sockets: set[web.WebSocketResponse] = set()
        self._telemetry_task: asyncio.Task[None] | None = None

        self.app = web.Application()
        self._setup_routes()

    def _setup_routes(self) -> None:
        self.app.router.add_get("/", self._handle_phone_page)
        self.app.router.add_get("/pc", self._handle_dashboard_page)
        self.app.router.add_get("/dashboard", self._handle_dashboard_page)
        self.app.router.add_get("/manifest.webmanifest", self._handle_manifest)
        self.app.router.add_get("/api/status", self._handle_status)
        self.app.router.add_post("/api/config", self._handle_config)
        self.app.router.add_post("/api/probe", self._handle_probe)
        self.app.router.add_post("/api/disconnect-client", self._handle_disconnect_client)
        self.app.router.add_get("/api/qr.png", self._handle_qr)
        self.app.router.add_get("/ws/audio", self._handle_audio_ws)
        self.app.router.add_get("/ws/dashboard", self._handle_dashboard_ws)
        self.app.router.add_static("/static", WEB_DIR, show_index=False)

        self.app.on_startup.append(self._on_startup)
        self.app.on_cleanup.append(self._on_cleanup)

    async def _on_startup(self, _app: web.Application) -> None:
        self._telemetry_task = asyncio.create_task(self._telemetry_loop())

    async def _on_cleanup(self, _app: web.Application) -> None:
        if self._telemetry_task is not None:
            self._telemetry_task.cancel()
            try:
                await self._telemetry_task
            except asyncio.CancelledError:
                pass

        if self.active_client and not self.active_client.ws.closed:
            await self.active_client.ws.close(code=1001, message=b"Server shutting down")
        for ws in list(self.dashboard_sockets):
            if not ws.closed:
                await ws.close(code=1001, message=b"Server shutting down")

    def build_status_payload(self) -> dict[str, Any]:
        dev = self.audio.device
        devices = [d.to_dict() for d in list_output_devices()]
        share_url = self.public_url or self.local_url or ""
        if self.pin and share_url and "pin=" not in share_url:
            sep = "&" if "?" in share_url else "?"
            share_url_with_pin = f"{share_url}{sep}pin={self.pin}"
        else:
            share_url_with_pin = share_url

        return {
            "public_url": self.public_url,
            "local_url": self.local_url,
            "connect_url": share_url_with_pin,
            "pin_required": bool(self.pin),
            "tailscale": self.tailscale_status.to_dict(),
            "audio": {
                "current_device": dev.to_dict() if dev else None,
                "sample_rate": self.audio.sample_rate,
                "stats": self.audio.buffer.stats(),
                "devices": devices,
            },
            "client": self.active_client.to_dict() if self.active_client else None,
        }

    async def _telemetry_loop(self) -> None:
        while True:
            await asyncio.sleep(0.15)
            stats = self.audio.buffer.stats()
            if self.active_client and not self.active_client.ws.closed:
                try:
                    await self.active_client.ws.send_json(
                        {
                            "type": "telemetry",
                            "stats": stats,
                            "device": self.audio.device.name if self.audio.device else None,
                        }
                    )
                except Exception:
                    pass

            if self.dashboard_sockets:
                payload = {
                    "type": "telemetry",
                    "stats": stats,
                    "client": self.active_client.to_dict() if self.active_client else None,
                    "current_device": self.audio.device.to_dict() if self.audio.device else None,
                }
                dead: list[web.WebSocketResponse] = []
                for ws in list(self.dashboard_sockets):
                    if ws.closed:
                        dead.append(ws)
                        continue
                    try:
                        await ws.send_json(payload)
                    except Exception:
                        dead.append(ws)
                for ws in dead:
                    self.dashboard_sockets.discard(ws)

    async def _handle_phone_page(self, _request: web.Request) -> web.FileResponse:
        return web.FileResponse(WEB_DIR / "phone.html")

    async def _handle_dashboard_page(self, _request: web.Request) -> web.FileResponse:
        return web.FileResponse(WEB_DIR / "dashboard.html")

    async def _handle_manifest(self, _request: web.Request) -> web.FileResponse:
        return web.FileResponse(
            WEB_DIR / "manifest.webmanifest",
            headers={"Content-Type": "application/manifest+json"},
        )

    async def _handle_status(self, request: web.Request) -> web.Response:
        if request.query.get("refresh") == "1":
            self.tailscale_status = await asyncio.to_thread(get_tailscale_status)
        return web.json_response(self.build_status_payload())

    async def _handle_qr(self, _request: web.Request) -> web.Response:
        payload = self.build_status_payload()
        url = payload["connect_url"] or "http://127.0.0.1"
        png = await asyncio.to_thread(get_qr_png_bytes, url)
        return web.Response(body=png, content_type="image/png")

    async def _handle_config(self, request: web.Request) -> web.Response:
        try:
            body = await request.json()
        except Exception:
            return web.json_response({"error": "Invalid JSON body"}, status=400)

        if "device_index" in body and body["device_index"] is not None:
            try:
                dev = await asyncio.to_thread(self.audio.switch_device, int(body["device_index"]))
                logger.info("Switched output device to %s", dev.name)
            except Exception as exc:
                return web.json_response({"error": str(exc)}, status=400)

        self.audio.buffer.configure(
            target_buffer_ms=body.get("target_buffer_ms"),
            gain=body.get("gain"),
            noise_gate=body.get("noise_gate"),
            muted=body.get("muted"),
        )
        if "muted" in body and self.active_client and not self.active_client.ws.closed:
            self.active_client.muted = bool(body["muted"])
            try:
                await self.active_client.ws.send_json(
                    {"type": "remote_mute", "muted": self.active_client.muted}
                )
            except Exception:
                pass

        return web.json_response(self.build_status_payload())

    async def _handle_probe(self, request: web.Request) -> web.Response:
        dev = self.audio.device
        try:
            body = await request.json()
        except Exception:
            body = {}

        out_idx = body.get("out_device_index") or (dev.index if dev else None)
        in_idx = body.get("in_device_index") or (dev.paired_mic_index if dev else None)
        if out_idx is None or in_idx is None:
            return web.json_response(
                {
                    "ok": False,
                    "peak": 0.0,
                    "message": "Current output device has no paired virtual microphone to probe.",
                },
                status=400,
            )

        out_dev = find_device_by_query(int(out_idx))
        try:
            peak = await asyncio.to_thread(probe_loopback, int(out_idx), int(in_idx))
        except Exception as exc:
            return web.json_response({"ok": False, "peak": 0.0, "message": str(exc)}, status=500)

        ok = peak > 0.01
        mic_label = out_dev.paired_mic_name if out_dev and out_dev.paired_mic_name else f"input #{in_idx}"
        return web.json_response(
            {
                "ok": ok,
                "peak": round(peak, 4),
                "message": (
                    f"Loopback verified! Select '{mic_label}' as your mic in Discord/Zoom/Windows."
                    if ok
                    else f"No signal detected on '{mic_label}' (peak={peak:.4f})."
                ),
            }
        )

    async def _handle_disconnect_client(self, _request: web.Request) -> web.Response:
        if self.active_client and not self.active_client.ws.closed:
            await self.active_client.ws.close(code=4000, message=b"Disconnected from PC dashboard")
            self.active_client = None
            self.audio.buffer.reset()
        return web.json_response({"ok": True})

    async def _handle_dashboard_ws(self, request: web.Request) -> web.WebSocketResponse:
        ws = web.WebSocketResponse(heartbeat=20.0)
        await ws.prepare(request)
        self.dashboard_sockets.add(ws)
        try:
            await ws.send_json({"type": "init", **self.build_status_payload()})
            async for msg in ws:
                if msg.type == WSMsgType.ERROR:
                    break
        finally:
            self.dashboard_sockets.discard(ws)
        return ws

    async def _handle_audio_ws(self, request: web.Request) -> web.WebSocketResponse:
        ws = web.WebSocketResponse(heartbeat=15.0, max_msg_size=1024 * 1024)
        await ws.prepare(request)

        remote_ip = request.headers.get("X-Forwarded-For") or request.remote or "unknown"
        query_pin = (request.query.get("pin") or "").strip()
        authenticated = self.pin is None or query_pin == self.pin

        client_id = uuid.uuid4().hex[:8]
        session = PhoneClientSession(
            client_id=client_id,
            device_name="Phone Mic",
            remote_ip=remote_ip,
            sample_rate=48000,
            connected_at=time.time(),
            ws=ws,
        )

        async def activate_session() -> None:
            prev = self.active_client
            if prev is not None and prev is not session and not prev.ws.closed:
                try:
                    await prev.ws.send_json({"type": "replaced", "reason": "Another phone connected"})
                    await prev.ws.close(code=4001, message=b"Replaced by another device")
                except Exception:
                    pass
            self.active_client = session
            self.audio.buffer.reset()

        if authenticated:
            await activate_session()

        try:
            await ws.send_json(
                {
                    "type": "welcome",
                    "authenticated": authenticated,
                    "pin_required": bool(self.pin),
                    "server_sample_rate": self.audio.sample_rate,
                    "target_device": self.audio.device.name if self.audio.device else None,
                    "paired_mic": self.audio.device.paired_mic_name if self.audio.device else None,
                    "stats": self.audio.buffer.stats(),
                }
            )

            async for msg in ws:
                if msg.type == WSMsgType.BINARY:
                    if not authenticated:
                        continue
                    self.audio.push_pcm_packet(msg.data, client_sample_rate=session.sample_rate)
                elif msg.type == WSMsgType.TEXT:
                    try:
                        data = json.loads(msg.data)
                    except json.JSONDecodeError:
                        continue

                    mtype = data.get("type")
                    if mtype == "auth":
                        attempt = str(data.get("pin") or "").strip()
                        if self.pin is None or attempt == self.pin:
                            authenticated = True
                            await activate_session()
                            await ws.send_json({"type": "auth_ok"})
                        else:
                            await ws.send_json({"type": "auth_error", "message": "Invalid PIN"})
                    elif mtype == "hello":
                        if not authenticated:
                            attempt = str(data.get("pin") or "").strip()
                            if self.pin is None or attempt == self.pin:
                                authenticated = True
                                await activate_session()
                            else:
                                await ws.send_json({"type": "auth_error", "message": "Invalid PIN"})
                                continue
                        session.device_name = str(data.get("deviceName") or "Phone Mic")[:64]
                        sr = int(data.get("sampleRate") or 48000)
                        if 8000 <= sr <= 192000:
                            session.sample_rate = sr
                        logger.info(
                            "Phone connected: %s (%s, %d Hz)",
                            session.device_name,
                            session.remote_ip,
                            session.sample_rate,
                        )
                    elif mtype == "ping":
                        if data.get("rttMs") is not None:
                            try:
                                session.rtt_ms = round(float(data["rttMs"]), 1)
                            except (TypeError, ValueError):
                                pass
                        await ws.send_json({"type": "pong", "t": data.get("t")})
                    elif mtype == "mute" and authenticated:
                        session.muted = bool(data.get("muted", False))
                        self.audio.buffer.configure(muted=session.muted)
                elif msg.type in (WSMsgType.ERROR, WSMsgType.CLOSE):
                    break
        finally:
            if self.active_client is session:
                self.active_client = None
                self.audio.buffer.reset()
                logger.info("Phone disconnected: %s", session.device_name)

        return ws
