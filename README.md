# Soundlink

**Turn your Android phone or tablet into a clean, ultra-low-latency wireless microphone for Windows.**

[![Latest Release](https://img.shields.io/github/v/release/PubCyBerry/soundlink?style=flat-square&color=2563EB)](https://github.com/PubCyBerry/soundlink/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/PubCyBerry/soundlink/ci.yml?style=flat-square&label=build)](https://github.com/PubCyBerry/soundlink/actions)
[![Platforms](https://img.shields.io/badge/platforms-Windows%2010%2B%20%7C%20Android%2013%2B-181C25?style=flat-square)](#compatibility)

Soundlink streams crisp microphone audio between your Android devices and Windows PCs over **Wi-Fi, Ethernet, USB tethering, or VPN (Tailscale, WireGuard, etc.)**, with no cloud servers, no accounts, and no background bloat.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/soundlink-dark.png">
    <img src="docs/soundlink-light.png" width="760" alt="Soundlink on Windows and Android with one phone connected">
  </picture>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/soundlink-tablet-dark.png">
    <img src="docs/soundlink-tablet-light.png" width="760" alt="Soundlink on an Android tablet in landscape">
  </picture>
</p>

---

## Highlights

- **Smart Noise & Keyboard Suppression**: Built-in real-time spectral ambient noise removal (`Off` / `Normal` / `Strong`) and dedicated mechanical keyboard typing & mouse click suppression, plus an adjustable noise gate and peak protection.
- **Audio Quality, Uncompressed & Low-Latency Control**: Independently pick your sample rate (`16 kHz` / `24 kHz` / `48 kHz`), switch live between **Uncompressed lossless PCM** and bandwidth-saving compressed audio, and tune frame & jitter buffers (`5 ms` / `10 ms` / `20 ms` on Android, `5-150 ms` on Windows). Both apps show the measured delay from the microphone to the audio output of the PC.
- **Flexible Multi-Device Routing**: Connect `1 PC <-> 1 Phone`, mix **`2+ Phones / Tablets -> 1 PC`** simultaneously with per-device mute & live activity indicators, or simulcast **`1 Phone -> 2+ PCs`** at once with a single tap.
- **Works on Any Network**: Auto-discovers devices on local Wi-Fi or USB tethering, or connects directly by IP across VPNs and subnets.
- **Private Connections**: A new PC has to be allowed on the phone, after both screens have shown the same six-digit code. From then on it connects by itself. Everything between the devices is encrypted, and an optional PIN also keeps unknown phones away from the PC.
- **Built for Daily Use**: Launch at Windows startup, minimize to the system tray, auto-reconnect, and built-in loopback test. The window opens where you left it, sound devices appear in the output list as you plug them in, and one press puts all settings back to their defaults.
- **Mute Shortcut**: `Ctrl+Alt+M` mutes and unmutes the PC output from any window, with a short message on screen and a gray tray icon while muted. Pick other keys or turn it off in Settings.
- **Runs in the Background**: The microphone keeps streaming while the phone is locked or another app is open. A notification, also on the lock screen, shows the state and connection time and has buttons to mute, stop, and start.
- **Updates**: Settings shows the installed version and has a button that checks for a new one. Both apps also check once a day, tell you about a new version, and install it with one press. Automatic updates are optional and wait until the app is not in use.
- **Explained Options**: A `(?)` button on each card says in one or two sentences what its options do.
- **Named Devices**: Give each phone and PC its own name. The other side shows that name instead of an address. The trash button deletes a saved device, and **Undo** brings it back.
- **Fits Every Screen**: Phones, tablets, and foldables, upright or sideways, in split screen or a free-form window. Wide screens show two columns with the tabs on the side, and the text follows the font size set in Android.
- **Fluid, Calm Interface (EN / 한국어)**: One white and cobalt design on both platforms with **light and dark modes** that follow the system, hardware-paced animations (up to 120 Hz on Android, 0% idle CPU/battery), and automatic **English & 한국어** localization.

---

## Quick Start

1. **Install on Windows**
   - Download `soundlink-pc.exe` from [GitHub Releases](https://github.com/PubCyBerry/soundlink/releases/latest).
   - Run it directly, or install it to your Start Menu (`soundlink-pc.exe --install`). An installed copy is listed in the installed apps of Windows, where you can also remove it.
   - In Discord, Zoom, OBS, or Windows Sound settings, select your paired virtual microphone (e.g., `Steam Streaming Microphone` or [VB-Audio Virtual Cable](https://vb-audio.com/Cable/)).
2. **Install on Android**
   - Download and install `soundlink-mobile.apk` from [GitHub Releases](https://github.com/PubCyBerry/soundlink/releases/latest).
   - Versions up to 0.6.0 used another app ID. Uninstall the old app after installing this one, because its settings are not carried over.
   - The first update from inside the app needs your permission to install apps. Google Play Protect may also ask to check a version it has not seen before. Android closes the app to update it, so open it again afterwards.
3. **Connect (Single or Multi-Device)**
   - Open Soundlink on both devices. On the same Wi-Fi or USB connection, devices appear automatically: tap **Connect** (or tap multiple PCs on Android to stream to several computers at once).
   - The first time, a six-digit code appears on both screens. If it is the same, tap **Allow** on the phone. A PC that you delete on the phone has to be allowed again.
   - Over VPN (such as Tailscale) or another subnet, enter the IP shown on screen once; Soundlink remembers it for quick reconnection.
   - Keep both devices up to date. Versions since 0.9 do not connect to 0.8 or older, and the device list says which side needs the update.

---

## Compatibility

| Platform | Requirements |
| :--- | :--- |
| **Windows** | Windows 10 / 11 (`x86_64`) |
| **Android** | Android 13 (API 33) or newer (`arm64-v8a`) |

---

<details>
<summary><strong>Technical Architecture & Building from Source</strong></summary>

Soundlink is written in **100% pure Rust + inline SIMD assembly** (`x86_64` AVX2/SSE2 and `aarch64` NEON) with **zero third-party Cargo crates** and **zero Java/Kotlin**.

- **Core (`crates/soundlink-core`)**: `#![no_std]` SIMD DSP/VAD kernels, 512-pt FFT 22-band Bark MCRA spectral voice denoiser + 2.5 ms keyboard transient suppressor, 4:1 IMA ADPCM codec, UDP protocol encrypted with X25519 and ChaCha20-Poly1305 (written here, checked against the test vectors of the RFCs), lock-free SPSC jitter ring that adapts to the network, clock comparison for the delay measurement, shared design tokens, UI components + spring motion engine, and static KO/EN localization.
- **Windows (`crates/soundlink-pc`)**: Persistent DIB backbuffer + corner-only SDF renderer with adaptive 1 ms active timer, Per-Monitor DPI V2, lock-free 4-channel real-time WASAPI `IAudioClient3` mixer + MMCSS `"Pro Audio"`, `GetAdaptersAddresses` IPv4 enumeration, `HKCU\...\Run` startup integration, and pure-Rust COFF `.rsrc` icon embedding.
- **Android (`crates/soundlink-mobile`)**: `ANativeActivity`, microphone foreground service with native methods only, `AChoreographer` hardware Vsync pacing (120 Hz active / 0% idle), Android 13+ `AAudio` native pipeline with automatic route-change recovery, lock-free 4-PC UDP simulcast with MTU-safe chunking, NEON-accelerated clipped RGBA8888 renderer, `libjnigraphics` cached system glyph rasterizer, and Android 13+ Adaptive + Material You monochrome icons.
- **Android classes (`crates/soundlink-dex`)**: Android starts the microphone service and reports the result of an update by class name, so the APK needs two classes. This build tool writes them as a `classes.dex` of about 1 KB. They have no logic, and all their methods are implemented in `soundlink-mobile`.
- **Updates**: The apps read the latest release from the GitHub API with the HTTPS client of the system (WinHTTP or `HttpURLConnection`) and compare the SHA-256 of the download with the one GitHub lists. Android also checks that the signature of the new version matches. The PC app goes back to the previous version when the new one does not start.
- **Layout checks (`crates/soundlink-uicheck`)**: The tests draw every screen of both apps in Korean and English, at several scales on Windows and, on Android, on 20 kinds of phones, tablets, and foldables and in 120 windows of random size, density, and font size. They fail when text is cut off, items overlap or touch, or edges miss each other by a few pixels. Set `SOUNDLINK_SHOTS` to a folder to keep the pictures.

```powershell
# Run workspace tests (SIMD bit-exactness, spectral denoiser, keyboard suppressor, ADPCM, multi-PC simulcast, screen layout)
cargo test --workspace

# Build Windows native binary (dist/soundlink-pc.exe)
powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1

# Build signed Android 13+ APK (dist/soundlink-mobile.apk)
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1
```

Releases are automated via **Conventional Commits** and **Release Please** with GitHub build provenance attestations.

</details>
