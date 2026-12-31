# MicPhone — 100% Pure Rust + SIMD Assembly Wireless Microphone

Wi-Fi LAN, 이더넷, USB 테더링, VPN(Tailscale/WireGuard 등) 및 직접 IP 입력 등 **모든 IPv4 네트워크에서 별도 의존성 없이 동작**하는 초경량 네이티브 무선 마이크 앱입니다. **AudioRelay 스타일의 모던 다크 UI/UX**, 세밀한 개인 설정(Windows 시작 시 자동 실행 포함), 그리고 **최소 메모리·CPU·지연시간·전력 소모**를 from scratch로 구현했습니다.

---

## 지원 및 호환 범위

- **Mobile**: **Android 13 (API 33) 이상 · `arm64-v8a` 전용** (`aarch64-linux-android33`)
- **Desktop**: **Windows 10 이상 · `x86_64`** (`RtlGetVersion` 버전 검사 포함)
- **네트워크**: **순수 IPv4 기반 (특정 VPN/Tailscale 의존성 없음)** — Wi-Fi LAN 자동 탐색, USB 테더링, Tailscale/WireGuard VPN, 직접 `IP:Port` 연결 모두 동일하게 지원
- **구현 언어**: **100% 순수 Rust + 인라인 어셈블리 (`x86_64` AVX2/SSE2 · `aarch64` NEON)** — **Java, Kotlin, C/C++, `classes.dex`, 서드파티 크레이트(`crates.io`) 전부 0개**

---

## 플랫폼별 네이티브 기능 활용 & From-Scratch 최적화

### 1. 외부 의존성 & 런타임 계층 0개
- `Cargo.lock`에 외부 크레이트 `0개` (`micphone-core`, `micphone-pc`, `micphone-mobile` 3개 워크스페이스 패키지뿐).
- Android APK는 `android:hasCode="false"` + `android.app.NativeActivity`로 빌드되어 **`classes.dex` 파일 자체가 존재하지 않습니다** (`lib/arm64-v8a/libmicphone_mobile.so` 단일 바이너리 직접 `mmap` 실행).

### 2. 수작업 SIMD 어셈블리 (`crates/micphone-core/src/asm_dsp.rs`)
- **`x86_64` AVX2 (256-bit YMM) + SSE2 (128-bit XMM) + `cpuid`/`xgetbv`**: 런타임에 `cpuid`/`xgetbv` 어셈블리로 AVX2 지원 여부를 판별해 16샘플 동시 처리(AVX2) 또는 8샘플 처리(SSE2)로 자동 분기합니다.
- **`aarch64` ARMv8-A NEON (`AdvSIMD`)**:
  - 오디오 캡처 커널(`process_i16_capture_asm`): `AAudio` 하드웨어 `i16` 버퍼를 단일 레지스터 패스로 처리해 **Q12 고정소수점 게인 + 포화 + 피크 + 정확한 64-bit 제곱합 VAD 에너지**를 분기 없이 계산 (`smull`, `sqxtn`, `sqabs`, `umull`, `umlal2`, `uadalp`).
  - 프레임버퍼 스캔라인 커널(`fill_rgba_u32_asm`): `ANativeWindow` RGBA8888 UI 픽셀 채우기를 NEON `st1 {v0.4s}` 벡터 스토어로 가속합니다.
- **PC 재생 커널 (`pcm_i16_to_f32_stereo_asm`)**: 모노 `i16` 프레임을 게인·클램핑·피크 추적·스테레오 인터리빙(`[L, R]`)까지 레지스터 안에서 마친 뒤 **WASAPI 공유 메모리에 중간 복사 없이 직접 기록**합니다.

### 3. Windows 10+ 네이티브 기능 & 모던 UI (`crates/micphone-pc`)
- **AudioRelay 톤의 모던 다크 UI (`CreateDIBSection` SDF AA + ClearType `Segoe UI`)**:
  - 딥 차콜(`#12141A`/`#1E222D`) + 일렉트릭 인디고(`#4C6EF5`) + 라이브 민트(`#20C997`) 팔레트, 서브픽셀 안티앨리어싱 둥근 카드·토글 스위치·드래그 슬라이더.
  - 3탭 구성: **`Player`** (출력 장치·실시간 VU·볼륨·자동 탐색/직접 IP 연결), **`Audio`** (지터 버퍼 프리셋/슬라이더·수신부 노이즈 게이트·소프트 리미터·`IAudioClient3` 토글·루프백 검증), **`Settings`** (Windows 시작 시 자동 실행·트레이 최소화 시작·닫기 시 트레이 숨김·마지막 폰 자동 재연결·UDP 포트·보안 PIN·모든 로컬 IPv4 어댑터 1-클릭 복사).
- **순수 IP 어댑터 탐색 (`iphlpapi.dll::GetAdaptersAddresses`)**: 외부 CLI 없이 활성화된 Wi-Fi, 이더넷, USB 테더링, VPN(Tailscale 등) IPv4 인터페이스와 서브넷 브로드캐스트 주소를 자동 열거합니다.
- **Windows 네이티브 통합**: `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` + `GetDpiForWindow` + `AdjustWindowRectExForDpi` 고해상도 DPI 대응, `DwmSetWindowAttribute` 다크 타이틀바·Win11 둥근 모서리, `advapi32.dll` 시작 프로그램 등록(`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\MicPhone`), 설정 영구 저장(`%APPDATA%\MicPhone\settings.ini`), `Shell_NotifyIconW` 시스템 트레이(숨김 시 `KillTimer`로 GUI CPU `0.00%`).
- **WASAPI `IAudioClient3` + MMCSS `"Pro Audio"`**: 드라이버 최소 공유 엔진 주기(sub-10ms) 협상, 수신부 노이즈 게이트·소프트 리미터, 무음 시 `AUDCLNT_BUFFERFLAGS_SILENT` 전달.

### 4. Android 13+ (`arm64-v8a`) 네이티브 기능 & 초저전력 설계 (`crates/micphone-mobile`)
- **From-Scratch TrueType(`.ttf`) 폰트 래스터라이저 + SDF AA UI (`ttf.rs` / `font_renderer.rs`)**: 외부 폰트 라이브러리 없이 안드로이드 시스템 `/system/fonts/RobotoStatic-Regular.ttf`의 2차 베지에 윤곽선을 직접 안티앨리어싱 스캔라인 래스터화 + 글리프 캐싱하여 PC와 통일된 모던 UI(`Connect` / `Audio` / `Settings` 3탭)를 제공합니다.
- **`ANativeActivity` + `ALooper_pollOnce(-1)`**: Java/Kotlin UI·OpenGL 컨텍스트·60Hz 렌더 루프 없이 커널 `epoll` 대기로 **화면 OFF/유휴 시 UI CPU `0.00%`**, 총 메모리(PSS) ~12 MB.
- **Android 13+ `AAudio` API 33+ 파이프라인 & 전력 최적화**: `VOICE_COMMUNICATION` / `SPEECH` / `PRIVACY_SENSITIVE`, **DTX 무음 무선 모뎀 슬립**, **4:1 IMA ADPCM Eco 모드**(96 kbps), 앱 실행 시 자동 마이크 시작·PC 1-클릭 연결 허용·화면 OFF CPU WakeLock·보안 PIN 영구 저장.
- **POSIX `getifaddrs()` 순수 IP 탐색**: Wi-Fi / USB 테더링 / VPN IPv4 주소를 직접 표시하고 LAN 브로드캐스트 자동 탐색 및 터치 키패드 직접 `IP:Port` 입력을 모두 지원합니다.

---

## 설치 및 연결 방법

1. **Windows 10+ PC**:
   - [GitHub Releases](https://github.com/PubCyBerry/micphone/releases)에서 `micphone-pc.exe`를 내려받아 실행하거나, 로컬 빌드 후 설치합니다:
     ```powershell
     powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1
     .\dist\micphone-pc.exe --install
     ```
   - `Settings` 탭에서 **Launch MicPhone on Windows Startup** / **Start Minimized in System Tray** 등을 자유롭게 설정할 수 있습니다.
   - Discord / Zoom / OBS 등에서는 앱에 표시되는 가상 마이크(`마이크(Steam Streaming Microphone)` 또는 [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) 설치 시 `CABLE Output`)를 입력 장치로 선택합니다.
2. **Android 13+ (`arm64-v8a`) 핸드폰**:
   - [GitHub Releases](https://github.com/PubCyBerry/micphone/releases)에서 `micphone-mobile.apk`를 받아 설치합니다.
   - 같은 Wi-Fi/LAN에서는 자동으로 상대를 탐색해 **`Connect`**(또는 **`START`**) 한 번으로 연결되며, VPN(Tailscale 포함)·USB 테더링·다른 서브넷에서는 화면에 표시된 `IP:Port`를 입력해 즉시 연결할 수 있습니다.

---

## 빌드 · 테스트 · 릴리스

```powershell
# 워크스페이스 테스트 (AVX2/SSE2 어셈블리 비트 일치, ADPCM, Lock-Free 링버퍼, DTX, TTF 래스터라이저)
cargo test --workspace

# Windows 10+ 네이티브 실행 파일 빌드 (dist/micphone-pc.exe)
powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1

# Android 13+ (arm64-v8a, Zero-DEX) 서명 APK 빌드 (dist/micphone-mobile.apk)
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1
```

- **Conventional Commits + Release Please**: `.githooks/commit-msg` 로컬 커밋 검증 훅(`git config core.hooksPath .githooks`)과 `.github/workflows/release-please.yml`을 통해 `main` 푸시 시 버전·체인지로그 PR이 자동 생성되며, 머지 시 `micphone-pc.exe`와 `micphone-mobile.apk`가 Provenance Attestation과 함께 GitHub Release에 자동 첨부됩니다.
