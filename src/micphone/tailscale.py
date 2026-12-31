"""Tailscale status discovery and `tailscale serve` HTTPS tunnel management."""

from __future__ import annotations

import json
import logging
import os
import shutil
import subprocess
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

logger = logging.getLogger(__name__)


@dataclass(frozen=True)
class TailscalePeer:
    hostname: str
    dns_name: str
    ipv4: str | None
    os: str
    online: bool
    active: bool

    def to_dict(self) -> dict[str, Any]:
        return {
            "hostname": self.hostname,
            "dns_name": self.dns_name,
            "ipv4": self.ipv4,
            "os": self.os,
            "online": self.online,
            "active": self.active,
        }


@dataclass(frozen=True)
class TailscaleStatus:
    installed: bool
    running: bool
    hostname: str | None = None
    dns_name: str | None = None
    ipv4: str | None = None
    magic_dns_suffix: str | None = None
    https_enabled: bool = False
    peers: list[TailscalePeer] = field(default_factory=list)
    error: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "installed": self.installed,
            "running": self.running,
            "hostname": self.hostname,
            "dns_name": self.dns_name,
            "ipv4": self.ipv4,
            "magic_dns_suffix": self.magic_dns_suffix,
            "https_enabled": self.https_enabled,
            "peers": [p.to_dict() for p in self.peers],
            "error": self.error,
        }


def find_tailscale_bin() -> str | None:
    """Locate the `tailscale` executable across PATH and standard install locations."""
    found = shutil.which("tailscale")
    if found:
        return found

    candidates = [
        r"C:\Program Files\Tailscale\tailscale.exe",
        r"C:\Program Files (x86)\Tailscale\tailscale.exe",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/usr/bin/tailscale",
        "/usr/local/bin/tailscale",
    ]
    for path in candidates:
        if os.path.isfile(path):
            return path
    return None


def parse_tailscale_status_json(raw: dict[str, Any]) -> TailscaleStatus:
    """Parse `tailscale status --json` output into a structured TailscaleStatus."""
    backend_state = raw.get("BackendState", "")
    self_node = raw.get("Self") or {}
    online = bool(self_node.get("Online", False))
    running = backend_state == "Running" or online

    dns_name = (self_node.get("DNSName") or "").rstrip(".") or None
    ips = self_node.get("TailscaleIPs") or []
    ipv4 = next((ip for ip in ips if "." in ip), None)
    cert_domains = raw.get("CertDomains") or []
    https_enabled = bool(cert_domains) or bool(dns_name)

    peers: list[TailscalePeer] = []
    for peer_data in (raw.get("Peer") or {}).values():
        peer_ips = peer_data.get("TailscaleIPs") or []
        peer_ipv4 = next((ip for ip in peer_ips if "." in ip), None)
        peers.append(
            TailscalePeer(
                hostname=peer_data.get("HostName") or "unknown",
                dns_name=(peer_data.get("DNSName") or "").rstrip("."),
                ipv4=peer_ipv4,
                os=peer_data.get("OS") or "unknown",
                online=bool(peer_data.get("Online", False)),
                active=bool(peer_data.get("Active", False)),
            )
        )
    peers.sort(key=lambda p: (0 if p.online else 1, p.hostname.lower()))

    return TailscaleStatus(
        installed=True,
        running=running,
        hostname=self_node.get("HostName"),
        dns_name=dns_name,
        ipv4=ipv4,
        magic_dns_suffix=raw.get("MagicDNSSuffix") or None,
        https_enabled=https_enabled,
        peers=peers,
        error=None if running else f"Tailscale state: {backend_state or 'stopped'}",
    )


def get_tailscale_status() -> TailscaleStatus:
    """Query the local Tailscale daemon for node info, MagicDNS FQDN, and peers."""
    ts_bin = find_tailscale_bin()
    if not ts_bin:
        return TailscaleStatus(
            installed=False,
            running=False,
            error="Tailscale CLI not found. Install Tailscale first.",
        )

    try:
        proc = subprocess.run(
            [ts_bin, "status", "--json"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=5,
            check=False,
        )
    except Exception as exc:
        return TailscaleStatus(installed=True, running=False, error=str(exc))

    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout or "tailscale status failed").strip()
        return TailscaleStatus(installed=True, running=False, error=err)

    try:
        data = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        return TailscaleStatus(installed=True, running=False, error=f"Invalid JSON from tailscale: {exc}")

    return parse_tailscale_status_json(data)


class TailscaleServeManager:
    """Manages a tailnet-only HTTPS reverse proxy via `tailscale serve`."""

    def __init__(self, local_port: int, https_port: int = 443):
        self.local_port = local_port
        self.https_port = https_port
        self.active = False
        self.public_url: str | None = None
        self._ts_bin = find_tailscale_bin()

    def start(self, dns_name: str | None = None) -> str:
        """Start background `tailscale serve` forwarding HTTPS -> http://127.0.0.1:<local_port>."""
        if not self._ts_bin:
            raise RuntimeError("Tailscale CLI not found.")

        cmd = [
            self._ts_bin,
            "serve",
            "--bg",
            f"--https={self.https_port}",
            f"http://127.0.0.1:{self.local_port}",
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", timeout=15, check=False)
        if proc.returncode != 0:
            detail = (proc.stderr or proc.stdout or "tailscale serve failed").strip()
            raise RuntimeError(f"Failed to start tailscale serve: {detail}")

        self.active = True
        if dns_name:
            suffix = "" if self.https_port == 443 else f":{self.https_port}"
            self.public_url = f"https://{dns_name}{suffix}"
        logger.info("Tailscale Serve active: %s -> http://127.0.0.1:%d", self.public_url, self.local_port)
        return self.public_url or ""

    def stop(self) -> None:
        """Disable the `tailscale serve` listener cleanly."""
        if not self.active or not self._ts_bin:
            return
        try:
            subprocess.run(
                [self._ts_bin, "serve", f"--https={self.https_port}", "off"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=10,
                check=False,
            )
            logger.info("Stopped Tailscale Serve on HTTPS port %d", self.https_port)
        except Exception:
            logger.exception("Failed to stop Tailscale Serve cleanly")
        finally:
            self.active = False


def get_qr_png_bytes(url: str) -> bytes:
    """Generate a crisp PNG QR code for the given URL."""
    import io
    import qrcode

    qr = qrcode.QRCode(border=2, box_size=8)
    qr.add_data(url)
    qr.make(fit=True)
    img = qr.make_image(fill_color="#0f172a", back_color="#ffffff")
    buf = io.BytesIO()
    img.save(buf, format="PNG")
    return buf.getvalue()


def render_qr_ascii(url: str) -> str:
    """Render an ASCII/Unicode QR code suitable for terminal display."""
    import io
    import qrcode

    qr = qrcode.QRCode(border=1)
    qr.add_data(url)
    qr.make(fit=True)
    buf = io.StringIO()
    qr.print_ascii(out=buf, invert=True)
    return buf.getvalue()
