# MicPhone

**Turn your Android phone into a clean, ultra-low-latency wireless microphone for Windows.**

[![Latest Release](https://img.shields.io/github/v/release/PubCyBerry/micphone?style=flat-square&color=4C6EF5)](https://github.com/PubCyBerry/micphone/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/PubCyBerry/micphone/ci.yml?style=flat-square&label=build)](https://github.com/PubCyBerry/micphone/actions)
[![Platforms](https://img.shields.io/badge/platforms-Windows%2010%2B%20%7C%20Android%2013%2B-181C25?style=flat-square)](#compatibility)

MicPhone streams crisp microphone audio from your phone directly to your Windows PC over **Wi-Fi, Ethernet, USB tethering, or VPN (Tailscale, WireGuard, etc.)** — with no cloud servers, no accounts, and no background bloat.

---

## Highlights

- **Works on any network** — Auto-discovers devices on your local Wi-Fi or USB tethering, or connects directly by IP address across VPNs and subnets.
- **Ultra-low latency & battery friendly** — Choose between **Battery Saver**, **Balanced**, and **Low Latency** profiles, with automatic silence sleep and screen-off background support.
- **Built for daily use** — Launch on Windows startup, minimize to the system tray, auto-reconnect to your last phone, optional security PIN, receiver noise gate, peak protection, and built-in loopback test.
- **Clean, calm interface** — Shared dark design system across Windows and Android with fluid transitions and built-in **English & 한국어** localization (automatic OS detection + instant in-app switching).
- **Tiny native footprint** — Under 1 MB on Windows and ~530 KB on Android, designed from scratch for minimal CPU, memory, and battery usage.

---

## Quick Start

1. **Install on Windows**
   - Download `micphone-pc.exe` from [GitHub Releases](https://github.com/PubCyBerry/micphone/releases/latest).
   - Run it directly, or install it to your Start Menu (`micphone-pc.exe --install`).
   - In Discord, Zoom, OBS, or Windows Sound settings, select your paired virtual microphone (e.g., `Steam Streaming Microphone` or [VB-Audio Virtual Cable](https://vb-audio.com/Cable/)).
2. **Install on Android**
   - Download and install `micphone-mobile.apk` from [GitHub Releases](https://github.com/PubCyBerry/micphone/releases/latest).
3. **Connect**
   - Open MicPhone on both devices. On the same Wi-Fi or USB connection, your device appears automatically — tap **Connect** (or **Start**).
   - Over VPN (such as Tailscale) or another subnet, enter the IP shown on the screen once; MicPhone remembers it for automatic reconnection.

---

## Compatibility

| Platform | Requirements |
| :--- | :--- |
| **Windows** | Windows 10 / 11 (`x86_64`) |
| **Android** | Android 13 (API 33) or newer (`arm64-v8a`) |

---

<details>
<summary><strong>Technical Architecture & Building from Source</strong></summary>

MicPhone is written in **100% pure Rust + inline SIMD assembly** (`x86_64` AVX2/SSE2 and `aarch64` NEON) with **zero third-party Cargo crates**, **zero Java/Kotlin**, and **zero `classes.dex`**.

- **Core (`crates/micphone-core`)**: `#![no_std]` SIMD DSP/VAD kernels, 4:1 IMA ADPCM codec, 20-byte zero-copy UDP wire protocol with keyed PIN authentication, lock-free SPSC jitter buffer, shared design tokens + spring motion engine, and static KO/EN localization.
- **Windows (`crates/micphone-pc`)**: Native Win32 `CreateDIBSection` SDF renderer, Per-Monitor DPI V2, WASAPI `IAudioClient3` low-latency engine + MMCSS `"Pro Audio"`, `GetAdaptersAddresses` IPv4 enumeration, `HKCU\...\Run` startup integration, and compile-time pure-Rust COFF `.rsrc` icon embedding.
- **Android (`crates/micphone-mobile`)**: Codeless `ANativeActivity` (`android:hasCode="false"`), Android 13+ `AAudio` native pipeline, NEON-accelerated RGBA8888 renderer, `libjnigraphics` cached system glyph rasterizer, `ALooper_pollOnce(-1)` idle sleep, and Android 13+ Adaptive + Material You monochrome icons.

```powershell
# Run workspace tests (SIMD assembly bit-exactness, ADPCM, jitter buffer, DTX, spring physics)
cargo test --workspace

# Build Windows native binary (dist/micphone-pc.exe)
powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1

# Build signed zero-DEX Android 13+ APK (dist/micphone-mobile.apk)
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1
```

Releases are automated via **Conventional Commits** and **Release Please** with GitHub build provenance attestations.

</details>
