# MicPhone — 100% Pure Rust + SIMD Assembly Wireless Microphone

Tailscale(및 Wi-Fi LAN / USB 테더링)로 연결된 핸드폰과 컴퓨터에 각각 초경량 네이티브 앱을 설치해 **AudioRelay 스타일의 1-클릭 연결 UX**와 **최소 메모리·CPU·지연시간·전력 소모**를 구현한 무선 마이크 앱입니다.

---

## 지원 및 호환 범위

- **Mobile**: **Android 13 (API 33) 이상 · `arm64-v8a` 전용** (`aarch64-linux-android33`)
- **Desktop**: **Windows 10 이상 · `x86_64`** (`RtlGetVersion` 버전 검사 포함)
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

### 3. Windows 10+ 네이티브 기능 (`crates/micphone-pc`)
- **WASAPI `IAudioClient3::InitializeSharedAudioStream`** (Windows 10+ 전용): 드라이버가 지원하는 최소 공유 엔진 주기(sub-10ms)를 우선 협상해 초저지연 출력, 미지원 장치 시 `IAudioClient` 자동 폴백 + 무음 시 `AUDCLNT_BUFFERFLAGS_SILENT` 전달.
- **MMCSS `"Pro Audio"` 실시간 스레드**: `avrt.dll` 동적 로드로 게임/고부하 상황에서도 오디오 스레드 우선순위를 보장하고 커널 이벤트 대기(`0.0%` 유휴 CPU).
- **Windows 10/11 네이티브 UI 통합**: `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` 고해상도 DPI 대응, `DwmSetWindowAttribute`(`DWMWA_USE_IMMERSIVE_DARK_MODE` + Win11 둥근 모서리), 더블버퍼 GDI 다크모드 UI(`Player` / `Settings` 탭), `Shell_NotifyIconW` 시스템 트레이(숨김 시 `KillTimer`로 GUI CPU `0.00%`), 단일 인스턴스 창 포커스.
- **Winsock2 실시간 QoS & 방화벽 홀펀칭**: `SIO_UDP_CONNRESET` 비활성화, `SO_RCVBUF = 256 KB`, `IP_TOS = 0xB8` (DSCP EF 음성 우선순위), 고정 송신 포트(`48767`) 상태 기반 UDP 홀펀칭.

### 4. Android 13+ (`arm64-v8a`) 네이티브 기능 & 초저전력 설계 (`crates/micphone-mobile`)
- **`ANativeActivity` + `ANativeWindow` + `AInputQueue` + `ALooper`**: Java/Kotlin UI·OpenGL 컨텍스트·60Hz 렌더 루프 없이 순수 `ALooper_pollOnce(-1)` 커널 `epoll` 대기로 **화면 OFF/유휴 시 UI CPU `0.00%`**.
- **Android 13+ `AAudio` API 33+ 네이티브 파이프라인**: `setPackageName`, `setUsage(VOICE_COMMUNICATION)`, `setContentType(SPEECH)`, `setSpatializationBehavior(NEVER)`, `setPrivacySensitive(true)`, `setPerformanceMode(POWER_SAVING | LOW_LATENCY)`, `setInputPreset(VOICE_COMMUNICATION | UNPROCESSED)`.
- **DTX 무음 무선 모뎀 슬립 + 4:1 IMA ADPCM Eco 모드**: 무음 시 UDP 스트림을 중단하고 초당 20바이트 하트비트만 보내 Wi-Fi/5G 모뎀 슬립을 유도하며, Eco 모드(24 kHz · ADPCM 4:1 · 96 kbps)로 무선 에어타임을 8배 절감합니다.
- **Linux 네이티브 네트워킹 & 전원 제어**: POSIX `getifaddrs()`로 Tailscale(`100.64.0.0/10`)·LAN IP 직접 탐색, `IP_TOS = 0xB8` (DSCP EF / Wi-Fi WMM `AC_VO` 음성 큐), `PowerManager.PARTIAL_WAKE_LOCK` 및 배터리 제한 해제(`ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`) 직접 연동.

---

## 설치 및 연결 방법

1. **Windows 10+ PC**:
   - [GitHub Releases](https://github.com/PubCyBerry/micphone/releases)에서 `micphone-pc.exe`를 내려받아 실행하거나, 로컬 빌드 후 설치합니다:
     ```powershell
     powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1
     .\dist\micphone-pc.exe --install
     ```
   - Discord / Zoom / OBS 등에서는 앱에 표시되는 가상 마이크(`마이크(Steam Streaming Microphone)` 또는 [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) 설치 시 `CABLE Output`)를 입력 장치로 선택합니다.
2. **Android 13+ (`arm64-v8a`) 핸드폰**:
   - [GitHub Releases](https://github.com/PubCyBerry/micphone/releases)에서 `micphone-mobile.apk`를 받아 설치하거나 Taildrop으로 전송합니다:
     ```powershell
     tailscale file cp .\dist\micphone-mobile.apk <phone-name>:
     ```
   - PC와 핸드폰 모두 Tailscale 연결 후 양쪽 앱을 열면 자동 탐색된 기기에서 **`Connect`**(또는 **`START MIC`**) 한 번으로 연결됩니다.

---

## 빌드 · 테스트 · 릴리스

```powershell
# 워크스페이스 테스트 (AVX2/SSE2 어셈블리 비트 일치, ADPCM, Lock-Free 링버퍼, DTX)
cargo test --workspace

# Windows 10+ 네이티브 실행 파일 빌드 (dist/micphone-pc.exe)
powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1

# Android 13+ (arm64-v8a, Zero-DEX) 서명 APK 빌드 (dist/micphone-mobile.apk)
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1
```

- **Conventional Commits + Release Please**: `.githooks/commit-msg` 로컬 커밋 검증 훅(`git config core.hooksPath .githooks`)과 `.github/workflows/release-please.yml`을 통해 `main` 푸시 시 버전·체인지로그 PR이 자동 생성되며, 머지 시 `micphone-pc.exe`와 `micphone-mobile.apk`가 Provenance Attestation과 함께 GitHub Release에 자동 첨부됩니다.
