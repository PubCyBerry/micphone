# MicPhone v0.2 — Zero-Dependency Native Wireless Microphone (Rust + SIMD Assembly)

Tailscale(및 Wi-Fi LAN / USB 테더링)로 연결된 핸드폰과 컴퓨터에 각각 네이티브 앱을 설치하여, **AudioRelay 스타일의 직관적인 연결 UX**와 함께 **메모리·CPU·지연시간·모바일 배터리 소모를 극한까지 최소화**한 무선 마이크 솔루션입니다.

---

## 핵심 설계 (From-Scratch Engineering)

1. **외부 크레이트·라이브러리 의존성 0개 (`Zero Third-Party Dependencies`)**
   - `Cargo.toml`의 외부 의존성 `0개` (`crates.io` 패키지 미사용, `Cargo.lock`에 서드파티 크레이트 없음).
   - **Windows PC (`micphone-pc.exe`)**: 순수 Win32 / COM FFI (`ole32`, `mmdevapi`, `avrt`, `user32`, `gdi32`, `shell32`, `ws2_32`) 직접 호출.
   - **Android Mobile (`micphone-mobile.apk`)**: AndroidX / Kotlin 런타임 / Gradle / Compose 없이 순수 Android SDK + NDK `libaaudio.so` C FFI 직접 바인딩.

2. **수작업 SIMD 어셈블리 오디오 DSP & VAD 커널 (`x86_64` SSE2 + `aarch64` NEON)**
   - [`crates/micphone-core/src/asm_dsp.rs`](./crates/micphone-core/src/asm_dsp.rs): `core::arch::asm!` 인라인 어셈블리로 단일 레지스터 패스(Single-Pass) 처리.
   - **모바일 캡처 커널 (`process_i16_capture_asm`)**: `AAudio` 하드웨어 `i16` 버퍼를 제자리(In-place)에서 8샘플씩 벡터 연산하여 **Q12 고정소수점 게인 + 포화(Saturation) + 피크 검출 + 64-bit 정확한 제곱합(Sum-of-Squares) VAD 에너지**를 분기 없이 한 번의 메모리 스윕으로 계산 (`aarch64`: `smull`/`sqxtn`/`sqabs`/`umull`/`umlal2`/`uadalp`, `x86_64`: `pmullw`/`pmulhw`/`packssdw`/`psubsw`/`pmaxsw`/`pmaddwd`).
   - **PC 재생 커널 (`pcm_i16_to_f32_stereo_asm`)**: 모노 `i16` 프레임을 게인·클램핑·피크 추적·스테레오 인터리빙(`[L, R]`)까지 레지스터 내부에서 끝내고 **WASAPI 공유 메모리 버퍼에 중간 복사 없이 직접 기록**.

3. **모바일 전력(배터리) 소모 최소화**
   - **네이티브 C 콜백 직결 (`Zero JNI / Zero GC`)**: `AAudio` C 오디오 스레드 → `AArch64 NEON` 어셈블리 → 커널 UDP `sendto()` 직결. 스트리밍 중 Java/ART 가비지 컬렉터나 JNI 배열 할당이 전혀 깨어나지 않습니다.
   - **DTX (Discontinuous Transmission, 무음 시 무선 모뎀 슬립)**: 어셈블리 VAD 에너지가 무음을 감지하면(말끝 잘림 방지를 위한 150~300ms 행오버 후) 오디오 패킷 송신을 즉시 중단하고 **1초당 20바이트 하트비트 1개만 전송**하여 스마트폰의 Wi-Fi / 5G 모뎀이 PSM/DRX 마이크로 슬립에 진입합니다.
   - **Eco 배터리 세이버 프로필**: `AAUDIO_PERFORMANCE_MODE_POWER_SAVING` + 24 kHz 광대역 음성 + 20 ms 버스트 + 자체 구현 **4:1 IMA ADPCM 압축(96 kbps, 무선 송신 에어타임 8배 절감)**.
   - **SoC 하드웨어 DSP 오프로드**: `AAUDIO_INPUT_PRESET_VOICE_COMMUNICATION`으로 에코 제거(AEC)와 노이즈 억제를 메인 CPU 대신 스마트폰 저전력 오디오 DSP 코프로세서에 오프로드(원음 마이크 `Unprocessed` 전환도 지원).
   - **화면 완전 OFF 스트리밍 & UI 타이머 0%**: `PARTIAL_WAKE_LOCK` + `foregroundServiceType="microphone"`으로 화면을 완전히 끄고 주머니나 책상에 두어도 끊기지 않으며, `onStop()` 시 UI 폴링 타이머가 완전히 정지해 화면 OFF 상태에서 UI 깨어남이 **0회**입니다.

4. **메모리·CPU·지연시간 최소화 (PC & 프로토콜)**
   - **Lock-Free SPSC 지터 버퍼** ([`ringbuf.rs`](./crates/micphone-core/src/ringbuf.rs)): 64바이트 캐시라인 정렬(`#[repr(align(64))]`) 원자적 인덱스만 사용하여 뮤텍스·힙 할당·시스템 콜 0회, 정적 64 KB 링 버퍼.
   - **Event-Driven WASAPI + MMCSS `"Pro Audio"`** ([`wasapi.rs`](./crates/micphone-pc/src/wasapi.rs)): 오디오 스레드가 커널 이벤트에서 대기(`0.0%` 유휴 CPU)하며, 무음 시 `AUDCLNT_BUFFERFLAGS_SILENT` 플래그를 전달해 Windows 오디오 엔진 믹싱 비용까지 절약합니다.
   - **Tailscale WireGuard 위 순수 20-byte UDP 프로토콜** ([`protocol.rs`](./crates/micphone-core/src/protocol.rs)): 이미 ChaCha20-Poly1305로 암호화된 Tailscale 터널 위에 불필요한 TLS/HTTP/WebSocket/JSON 이중 계층을 제거해 TCP Head-of-Line 블로킹을 없앴습니다.
   - **트레이 최소화 시 GUI CPU 0.00%**: 창을 트레이로 숨기면 `KillTimer`로 GDI 리페인트 타이머를 완전히 해제합니다.

5. **AudioRelay 스타일 양방향 연결 & UI/UX**
   - **Tailscale 유니캐스트 비콘 + LAN/USB 브로드캐스트 동시 지원**: 일반 LAN 브로드캐스트(`255.255.255.255`)가 통과하지 않는 Tailscale 환경에서도 PC가 테일넷 내 모바일 피어(`tailscale status`)로 경량 UDP 비콘(`48766`)을 보내 **IP를 입력하지 않아도 양쪽 앱에 기기가 자동 표시**됩니다.
   - **양방향 1-클릭 연결**: PC 앱의 `Player -> Servers` 목록에서 핸드폰 옆 **`Connect`**를 눌러 연결을 시작하거나, 핸드폰 앱의 `Server` 탭에서 검색된 PC를 탭해 바로 스트리밍할 수 있습니다.
   - **출력 모드 즉시 전환 (`Virtual Mic` / `Speakers`)**: 가상 마이크 출력(Discord/Zoom/OBS용)과 실제 스피커 모니터링(내 목소리 테스트용)을 1클릭으로 오갈 수 있으며, Windows 녹음 제어판(`mmsys.cpl`) 바로가기와 실시간 WASAPI 루프백 검증 버튼을 내장했습니다.
   - **시간 제한 없음**: AudioRelay 무료 버전의 30분 마이크 제한이나 버퍼/음질 설정 잠금이 없습니다.

---

## 프로젝트 구조

```text
micphone/
├── crates/
│   ├── micphone-core/      # #![no_std] 코어: x86_64 SSE2 & AArch64 NEON 어셈블리 DSP, IMA ADPCM, Lock-Free 링버퍼, UDP 프로토콜
│   ├── micphone-pc/        # Windows 네이티브 수신기 (.exe): Event-Driven WASAPI + 더블버퍼 다크모드 Win32 GUI & 트레이 + CLI
│   └── micphone-mobile/    # Android 네이티브 송신 엔진 (libmicphone_mobile.so): AAudio C 콜백 + NEON 어셈블리 + DTX 슬립
├── android/                # 순수 Android SDK 네이티브 앱 (Foreground Mic Service, 잠금화면 알림 제어, 무제한 배터리 설정 도우미)
├── scripts/
│   ├── build-pc.ps1        # Windows 단일 실행 파일 (dist/micphone-pc.exe) 빌드
│   └── build-android.ps1   # Android 서명된 설치 패키지 (dist/micphone-mobile.apk) 빌드 (Gradle 미사용)
└── .github/workflows/
    └── build.yml           # Windows .exe & Android .apk 자동 빌드 및 GitHub Release 배포
```

---

## 설치 및 사용 방법

### 1. 컴퓨터 (Windows PC) 설치 및 실행

1. **가상 마이크 드라이버 확인**:
   - Discord, Zoom, OBS 등 다른 프로그램에서 마이크로 인식하려면 루프백 가상 오디오 장치가 필요합니다.
   - 무료 [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) (`CABLE Input` → `CABLE Output`) 또는 Steam 설치 시 포함되는 **`Steam Streaming Microphone`**을 자동 감지합니다.
2. **설치 (시작 메뉴 바로가기 등록)**:
   ```powershell
   # 직접 빌드 시:
   powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1

   # 사용자 폴더(%LOCALAPPDATA%\MicPhone)에 설치 및 시작 메뉴 등록:
   .\dist\micphone-pc.exe --install
   ```
3. **실행**:
   - 시작 메뉴의 **MicPhone** 또는 `.\dist\micphone-pc.exe`를 실행하면 AudioRelay 스타일 다크모드 창과 시스템 트레이 아이콘이 열립니다.
   - 최초 실행 시 Windows 방화벽 창이 뜨면 **개인/공용 네트워크 허용**(Tailscale 인터페이스 UDP 수신용)을 체크해 주세요.
   - Discord / Zoom / Windows 소리 설정에서는 앱 하단에 안내되는 **`마이크(Steam Streaming Microphone)`** 또는 **`CABLE Output (VB-Audio Virtual Cable)`**을 입력 마이크로 선택합니다.

### 2. 모바일 (Android) 설치 및 연결

1. `dist\micphone-mobile.apk`(또는 GitHub Actions / Releases 아티팩트)를 핸드폰으로 전송(Taildrop `tailscale file cp dist\micphone-mobile.apk <phone-name>:` 활용 가능!)하여 설치합니다.
   ```powershell
   # Tailscale Taildrop으로 핸드폰에 APK 바로 보내기 예시:
   tailscale file cp .\dist\micphone-mobile.apk s25:
   ```
2. PC와 핸드폰 모두 **Tailscale이 켜진 상태**(또는 같은 Wi-Fi / USB 테더링)에서 양쪽 **MicPhone** 앱을 엽니다.
3. **연결 방법 (둘 중 편한 방식 사용)**:
   - **PC에서 연결**: PC 앱 `Player` 탭 하단 `Servers` 목록에 뜬 핸드폰 옆 **`Connect`** 클릭!
   - **핸드폰에서 연결**: 핸드폰 앱 `Server` 탭에 자동 검색된 PC 배너 탭(또는 PC의 Tailscale IP `100.x.y.z` 입력 후 **`Start Microphone`** 탭)!
4. 장시간 화면을 끄고 사용할 때는 핸드폰 앱 **`Settings` → `Allow Unrestricted Screen-Off Battery`** 버튼을 한 번 눌러 배터리 제한 없음을 허용하면 화면을 끈 채 몇 시간이고 끊김 없이 동작합니다.

---

## CLI 및 진단 명령어 (`micphone-pc.exe`)

```powershell
# Tailscale 상태, 가상 오디오 케이블 및 실제 WASAPI 루프백 신호 측정
.\dist\micphone-pc.exe --doctor

# 활성 WASAPI 출력 장치 및 매칭된 Windows 마이크 목록 확인
.\dist\micphone-pc.exe --devices

# GUI 없이 초경량 콘솔 데몬 모드로 실행
.\dist\micphone-pc.exe --cli --buffer-ms 20

# 트레이에 최소화된 상태로 시작 (PIN 번호 설정 예시)
.\dist\micphone-pc.exe --tray --pin 2468
```

## 빌드 및 테스트

```powershell
# 전체 워크스페이스 단위 테스트 & 어셈블리-스칼라 비트 일치 검증
cargo test --workspace

# Windows 네이티브 실행 파일 빌드 (dist/micphone-pc.exe)
powershell -ExecutionPolicy Bypass -File .\scripts\build-pc.ps1

# Android 네이티브 APK 빌드 (dist/micphone-mobile.apk, JDK 17 + Android SDK/NDK 필요)
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1
```

## Conventional Commits & Release Please

이 저장소는 **Conventional Commits**(`feat:`, `fix:`, `perf:`, `refactor:`, `docs:`, `ci:`, `chore:` 등)와 **Release Please**([release-please-config.json](./release-please-config.json), [.github/workflows/release-please.yml](./.github/workflows/release-please.yml))로 버전을 자동 관리합니다.

- 로컬 커밋 훅 활성화: `git config core.hooksPath .githooks`
- `main` 브랜치에 Conventional Commit이 푸시되면 Release Please가 자동으로 릴리스 PR(`Cargo.toml` 및 `AndroidManifest.xml` 버전 동기화 + `CHANGELOG.md`)을 생성·갱신하며, 릴리스 PR을 머지하면 Windows `.exe`와 서명된 Android `.apk`가 빌드 증명(Provenance Attestation)과 함께 GitHub Release에 자동 첨부됩니다.

