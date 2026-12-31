# MicPhone

Tailscale로 연결된 핸드폰(Android / iOS)을 PC의 무선 마이크로 사용할 수 있게 해주는 저지연 웹/데스크톱 앱입니다.

> Mobile browsers require HTTPS (`Secure Context`) to capture microphone audio (`getUserMedia`). MicPhone uses **`tailscale serve`** so your phone opens a real Tailscale-trusted `https://<pc-name>.<tailnet>.ts.net` URL inside your private tailnet—no app store sideloading, no self-signed certificate warnings, and no Windows Firewall popups.

## Architecture

```
[Phone Browser (PWA)]
  Mic -> AudioWorklet (48 kHz Int16 PCM, 10 ms frames)
      -> WSS over Tailscale (`tailscale serve`)
      -> [PC: MicPhone Python Server]
      -> Adaptive Jitter Ring Buffer + Gain / Noise Gate
      -> Virtual Audio Cable Output (e.g. VB-CABLE / Steam Streaming Microphone)
      -> [Windows Mic Input] -> Discord / Zoom / OBS / Teams / Meet
```

## Features

- **Zero-install Phone Client**: Works in Chrome / Samsung Internet / Safari over Tailscale HTTPS (PWA installable).
- **Low-Latency AudioWorklet Streaming**: 10 ms PCM frames with phase-continuous resampling and an adaptive jitter buffer (15–150 ms).
- **Automatic Tailscale HTTPS**: Automatically detects your Tailscale MagicDNS FQDN and starts a private `tailnet-only` `tailscale serve` tunnel, printing a scannable QR code in both the terminal and PC dashboard.
- **Virtual Microphone Auto-Detection**: Automatically finds installed loopback cables (`VB-Audio Virtual Cable`, `Steam Streaming Microphone`, `VoiceMeeter`, `BlackHole`) and includes a **Loopback Test** (`micphone doctor`) to verify routing.
- **Phone Controls**: Tap-to-Talk or Hold-to-Talk (PTT), Mute, Input Device Picker (phone mic / Bluetooth earbuds), Input Gain, Echo Cancellation / Noise Suppression / AGC toggles, Screen Wake Lock, live VU meter, and RTT latency badge.
- **PC Control Center & System Tray**: Web dashboard at `http://127.0.0.1:8766/pc` + optional Windows tray icon for switching output devices, adjusting buffer/gain/noise-gate live, muting, and viewing connected Tailscale peers.

## Prerequisites

1. **Tailscale** installed and signed in on both your PC and your phone.
   - Make sure **MagicDNS** and **HTTPS Certificates** are enabled in your [Tailscale DNS admin settings](https://login.tailscale.com/admin/dns).
2. **A Virtual Microphone Cable** on your PC so Windows apps (Discord, Zoom, OBS, etc.) can select the phone audio as a microphone:
   - **VB-Audio Virtual Cable** (recommended, free): [vb-audio.com/Cable](https://vb-audio.com/Cable/) (`CABLE Input` -> `CABLE Output`)
   - Or **Steam Streaming Microphone** (already installed if you use Steam Remote Play; MicPhone automatically detects and uses `Steam Streaming Microphone`!)
3. **Python 3.12+** and [`uv`](https://docs.astral.sh/uv/).

## Quick Start

```powershell
git clone https://github.com/PubCyBerry/micphone.git
cd micphone
uv sync
```

Check your Tailscale & virtual microphone setup:

```powershell
uv run micphone doctor
```

Start MicPhone:

```powershell
uv run micphone start
```

Then:
1. Scan the **QR code** shown in your terminal or on the PC Dashboard (`http://127.0.0.1:8766/pc`) using your phone (with Tailscale turned on).
2. Tap **Tap to Start** on your phone and allow microphone permission.
3. On your PC (Discord, Zoom, OBS, or Windows Sound Settings), select the **Paired Windows Microphone** displayed by MicPhone (e.g., `마이크(Steam Streaming Microphone)` or `CABLE Output (VB-Audio Virtual Cable)`).

## CLI Reference

```powershell
# Start with defaults (Tailscale HTTPS port 443, auto-detect virtual mic, open dashboard + tray)
uv run micphone start

# Require a PIN when connecting from your phone
uv run micphone start --pin 2468

# Choose a specific audio output device and 30ms target jitter buffer
uv run micphone start --device "CABLE Input" --buffer-ms 30

# List all audio output devices and detected virtual mic pairs
uv run micphone devices

# Run diagnostics and verify virtual audio loopback routing
uv run micphone doctor
```

## Running Tests

```powershell
uv run pytest
```
