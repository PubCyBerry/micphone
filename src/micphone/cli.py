"""Command-line interface and optional system tray runner for MicPhone."""

from __future__ import annotations

import argparse
import asyncio
import logging
import signal
import socket
import sys
import threading
import webbrowser
from typing import Sequence

from aiohttp import web

from .audio import (
    AudioOutputEngine,
    find_best_virtual_output,
    find_device_by_query,
    list_output_devices,
    probe_loopback,
)
from .server import MicPhoneServer
from .tailscale import TailscaleServeManager, get_tailscale_status, render_qr_ascii


def _pick_free_local_port(preferred: int = 8766) -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        try:
            s.bind(("127.0.0.1", preferred))
            return preferred
        except OSError:
            s.bind(("127.0.0.1", 0))
            return int(s.getsockname()[1])


def _cmd_devices(_args: argparse.Namespace) -> int:
    devices = list_output_devices()
    if not devices:
        print("No audio output devices found.")
        return 1

    print("\nAvailable Audio Output Devices (virtual mic cables listed first):\n")
    for dev in devices:
        tag = f" [VIRTUAL: {dev.virtual_label}]" if dev.is_virtual else ""
        print(f"  [{dev.index:>2}] {dev.name} ({dev.hostapi}, {dev.default_samplerate} Hz, {dev.max_output_channels}ch){tag}")
        if dev.paired_mic_name:
            print(f"       -> Paired Windows Mic: [{dev.paired_mic_index}] {dev.paired_mic_name}")
    print()
    return 0


def _cmd_doctor(args: argparse.Namespace) -> int:
    print("\n=== MicPhone Diagnostics ===\n")
    ts = get_tailscale_status()
    if not ts.installed:
        print("[FAIL] Tailscale CLI not found.")
    elif not ts.running:
        print(f"[FAIL] Tailscale is not running: {ts.error}")
    else:
        print(f"[OK]   Tailscale running: {ts.hostname} ({ts.ipv4})")
        print(f"[OK]   MagicDNS FQDN: {ts.dns_name or '(disabled)'}")
        print(f"[OK]   HTTPS Certs:   {'enabled' if ts.https_enabled else 'disabled (enable MagicDNS + HTTPS in Tailscale admin)'}")
        mobile_peers = [p for p in ts.peers if p.os in ("android", "ios")]
        if mobile_peers:
            print("[OK]   Mobile peers on tailnet:")
            for p in mobile_peers:
                state = "online" if p.online else "offline"
                print(f"         - {p.hostname} ({p.os}, {p.ipv4}, {state})")
        else:
            print("[INFO] No Android/iOS peers seen in tailscale status.")

    print()
    best = find_best_virtual_output()
    if best is None:
        print("[WARN] No virtual audio cable detected.")
        print("       Install VB-Audio Virtual Cable (https://vb-audio.com/Cable/)")
        print("       so Windows apps can see your phone as a microphone.")
        return 1

    print(f"[OK]   Virtual output: [{best.index}] {best.name} ({best.hostapi})")
    if best.paired_mic_name and best.paired_mic_index is not None:
        print(f"[OK]   Paired mic:     [{best.paired_mic_index}] {best.paired_mic_name}")
        if args.probe:
            print("       Probing loopback audio routing...")
            peak = probe_loopback(best.index, best.paired_mic_index)
            if peak > 0.01:
                print(f"[OK]   Loopback verified! (peak={peak:.4f})")
            else:
                print(f"[WARN] Loopback probe returned silence (peak={peak:.4f}).")
                return 1
    else:
        print("[WARN] Could not locate paired input microphone device.")
    print()
    return 0


def _start_tray_icon(
    *,
    dashboard_url: str,
    phone_url: str,
    audio_engine: AudioOutputEngine,
    stop_callback: callable,
) -> None:
    try:
        import pystray
        from PIL import Image, ImageDraw
    except Exception:
        return

    img = Image.new("RGBA", (64, 64), (15, 23, 42, 255))
    draw = ImageDraw.Draw(img)
    draw.ellipse((8, 8, 56, 56), fill=(16, 185, 129, 255))
    draw.rounded_rectangle((26, 16, 38, 36), radius=6, fill=(255, 255, 255, 255))
    draw.arc((20, 22, 44, 44), start=0, end=180, fill=(255, 255, 255, 255), width=3)
    draw.line((32, 44, 32, 50), fill=(255, 255, 255, 255), width=3)

    def toggle_mute(icon: pystray.Icon, _item: pystray.MenuItem) -> None:
        muted = not audio_engine.buffer.stats()["muted"]
        audio_engine.buffer.configure(muted=muted)
        icon.update_menu()

    menu = pystray.Menu(
        pystray.MenuItem("Open PC Dashboard", lambda: webbrowser.open(dashboard_url), default=True),
        pystray.MenuItem("Open Phone Page (Test)", lambda: webbrowser.open(phone_url)),
        pystray.MenuItem(
            "Mute Mic",
            toggle_mute,
            checked=lambda _item: bool(audio_engine.buffer.stats()["muted"]),
        ),
        pystray.MenuItem("Quit MicPhone", lambda icon, _item: (icon.stop(), stop_callback())),
    )
    icon = pystray.Icon("MicPhone", img, "MicPhone (Tailscale Wireless Mic)", menu)
    threading.Thread(target=icon.run, daemon=True).start()


async def _run_server(args: argparse.Namespace) -> int:
    ts = get_tailscale_status()
    engine = AudioOutputEngine(
        device_query=args.device,
        target_buffer_ms=args.buffer_ms,
    )
    selected_dev = engine.start()

    if not selected_dev.is_virtual:
        print(
            "\n[!] Notice: No virtual microphone cable was matched; outputting to:\n"
            f"    [{selected_dev.index}] {selected_dev.name}\n"
            "    Install VB-Audio Virtual Cable for apps like Discord/Zoom, or pick a device in the dashboard.\n"
        )

    use_ts_serve = (not args.no_tailscale_serve) and ts.running and bool(ts.dns_name)
    https_port = args.port if args.port is not None else 443
    fallback_port = args.port if args.port is not None else args.local_port
    local_port = _pick_free_local_port(args.local_port) if use_ts_serve else fallback_port
    bind_host = "127.0.0.1" if use_ts_serve else args.bind

    local_url = f"http://127.0.0.1:{local_port}"
    dashboard_url = f"{local_url}/pc"
    public_url: str | None = None
    serve_mgr: TailscaleServeManager | None = None

    if use_ts_serve:
        serve_mgr = TailscaleServeManager(local_port=local_port, https_port=https_port)
        try:
            public_url = serve_mgr.start(dns_name=ts.dns_name)
        except Exception as exc:
            print(f"[WARN] tailscale serve failed ({exc}); falling back to direct bind on 0.0.0.0:{fallback_port}.")
            serve_mgr = None
            bind_host = "0.0.0.0"
            local_port = fallback_port
            local_url = f"http://127.0.0.1:{local_port}"
            dashboard_url = f"{local_url}/pc"
            if ts.ipv4:
                public_url = f"http://{ts.ipv4}:{fallback_port}"
    elif ts.ipv4:
        public_url = f"http://{ts.ipv4}:{local_port}"

    server = MicPhoneServer(
        engine,
        pin=args.pin,
        public_url=public_url,
        local_url=local_url,
        tailscale_status=ts,
    )

    runner = web.AppRunner(server.app, access_log=None)
    await runner.setup()
    site = web.TCPSite(runner, bind_host, local_port)
    await site.start()

    connect_url = server.build_status_payload()["connect_url"] or dashboard_url

    print("\n" + "=" * 62)
    print("  MicPhone is running!")
    print("=" * 62)
    print(f"  Phone URL (Tailscale): {connect_url}")
    print(f"  PC Dashboard:          {dashboard_url}")
    print(f"  Output Device:         [{selected_dev.index}] {selected_dev.name}")
    if selected_dev.paired_mic_name:
        print(f"  Windows Mic Name:      {selected_dev.paired_mic_name}")
    if args.pin:
        print(f"  PIN Protection:        {args.pin}")
    print("=" * 62)
    print("\nScan this QR code with your phone (connected to Tailscale):\n")
    print(render_qr_ascii(connect_url))
    print("Press Ctrl+C to stop.\n")

    if args.open:
        webbrowser.open(dashboard_url)

    stop_event = asyncio.Event()
    loop = asyncio.get_running_loop()

    def request_stop() -> None:
        loop.call_soon_threadsafe(stop_event.set)

    if args.tray:
        _start_tray_icon(
            dashboard_url=dashboard_url,
            phone_url=connect_url,
            audio_engine=engine,
            stop_callback=request_stop,
        )

    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            loop.add_signal_handler(sig, stop_event.set)
        except NotImplementedError:
            # Windows event loop fallback relies on KeyboardInterrupt
            pass

    try:
        await stop_event.wait()
    except (KeyboardInterrupt, asyncio.CancelledError):
        pass
    finally:
        print("\nShutting down MicPhone...")
        if serve_mgr is not None:
            serve_mgr.stop()
        await runner.cleanup()
        engine.stop()

    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="micphone",
        description="Use your phone as a wireless microphone for your PC over Tailscale.",
    )
    parser.add_argument("-v", "--verbose", action="store_true", help="Enable verbose logging")
    sub = parser.add_subparsers(dest="command")

    start_p = sub.add_parser("start", help="Start the MicPhone receiver and Tailscale HTTPS bridge")
    start_p.add_argument("--port", type=int, default=None, help="Tailscale HTTPS port (default: 443 with Tailscale Serve, or --local-port without it)")
    start_p.add_argument("--local-port", type=int, default=8766, help="Local HTTP backend port (default: 8766)")
    start_p.add_argument("--bind", default="0.0.0.0", help="Fallback bind host if --no-tailscale-serve is set")
    start_p.add_argument("--device", default=None, help="Output device index or substring (auto-detects virtual mic)")
    start_p.add_argument("--buffer-ms", type=float, default=40.0, help="Target jitter buffer in ms (default: 40)")
    start_p.add_argument("--pin", default=None, help="Optional PIN required to connect from phone")
    start_p.add_argument("--no-tailscale-serve", action="store_true", help="Disable `tailscale serve` HTTPS proxy")
    start_p.add_argument("--open", action=argparse.BooleanOptionalAction, default=True, help="Open PC dashboard in browser")
    start_p.add_argument("--tray", action=argparse.BooleanOptionalAction, default=True, help="Show system tray icon")

    sub.add_parser("devices", help="List available audio output devices and virtual mic pairs")

    doc_p = sub.add_parser("doctor", help="Check Tailscale and virtual microphone setup")
    doc_p.add_argument("--probe", action="store_true", default=True, help="Run loopback audio probe")
    doc_p.add_argument("--no-probe", dest="probe", action="store_false", help="Skip loopback audio probe")

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    if not raw_argv or raw_argv[0].startswith("-"):
        # Default subcommand to `start` when invoked without one
        if "--help" not in raw_argv and "-h" not in raw_argv:
            raw_argv = ["start", *raw_argv]

    args = parser.parse_args(raw_argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.INFO,
        format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
    )

    if args.command == "devices":
        return _cmd_devices(args)
    if args.command == "doctor":
        return _cmd_doctor(args)
    if args.command == "start":
        try:
            return asyncio.run(_run_server(args))
        except KeyboardInterrupt:
            return 0

    parser.print_help()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
