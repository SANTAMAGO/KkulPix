<div align="center">

# HoneyView for macOS

**Apple Silicon macOS용 초고속 Rust 네이티브 이미지·만화(압축파일) 뷰어**

[English](README.md) | [한국어](README.ko.md) | [日本語](README.ja.md)

</div>

---

윈도우의 대표 고속 이미지 뷰어 **꿀뷰(Honeyview)**의 조작감과 핵심 기능을 macOS Apple Silicon 환경에 맞춰 **Rust + Metal GPU (`wgpu`) + `winit` + `egui` + `objc2`**로 네이티브 구현한 이미지·압축파일 뷰어입니다.

## 주요 기능

- **Apple Silicon 초고속 디코딩 & 프리페칭**
  - `zune-jpeg`(ARM64 NEON SIMD) 고속 패스 + 멀티스레드 `N±4` 우선순위 비동기 프리페칭 + RAM LRU 캐시 + Metal VRAM 텍스처 LRU 캐시(최대 8장)로 즉각적인 페이지 전환을 제공합니다.
  - Metal/WGSL 커스텀 셰이더로 **`Nearest` / `Bilinear` / `Bicubic` / `Lanczos3`** 리샘플링, EXIF 자동 회전, 수동 회전/반전, 색 반전, 감마 보정을 120Hz로 실시간 처리합니다.
  - 이벤트 기반 온디맨드 렌더링(`ControlFlow::Wait`)으로 대기 시 CPU/배터리 소모를 최소화합니다.
- **압축파일 무해제 바로 보기**
  - **ZIP / CBZ**, **RAR / CBR** (RAR4 & RAR5), **7Z / CB7**, **TAR / CBT** 압축파일을 디스크에 풀지 않고 메모리 스트림으로 내부 이미지를 자연 정렬(`1.jpg → 2.jpg → 10.jpg`) 순서대로 바로 표시합니다 (`__MACOSX`, `._*` 자동 제외).
  - 압축파일을 보는 중 **`Enter`** 키를 누르면 **내부 이미지 목록**이 열리며, 검색/키보드 이동으로 원하는 페이지부터 바로 볼 수 있습니다.
  - **`[` / `]`** 키로 같은 폴더 내 이전/다음 폴더 및 압축파일로 즉시 이동합니다.
- **스마트 두 장 보기 (만화/화보 최적화)**
  - **좌→우 (`7`)**, **우→좌 / 일본 만화 (`6`)**, **한 장/두 장 전환 (`2`)** 지원.
  - 두 페이지 높이 자동 정규화, **가로 넓은 양면 스프레드 자동 단독 표시**, **표지 단독 표시(`Cover`)**, **±1페이지 밀림 보정(`Shift + ← / →`)** 지원.
  - 선택한 두 장 보기 모드 및 `Cover` 설정이 자동 저장되어 다음 실행이나 다른 파일 열기 시에도 유지됩니다.
- **고대비 다크 내장 파일 매니저 (`F`)**
  - 비동기 썸네일 **그리드(Grid)** / **리스트(List)** 보기(ZIP/CBZ 첫 페이지 커버 미리보기 포함), 클릭형 경로 브레드크럼, 좌측 빠른 이동(`Downloads`, `Pictures`, `Desktop`, `Home`), 실시간 필터 검색, 정렬(이름/최신/크기)을 지원합니다.
  - 파일 매니저 내에서 바로 **macOS 휴지통 이동(`Delete` / `Cmd+⌫`)**, **이름 변경(`F2`)**, **Finder에서 보기(`Shift+Cmd+R`)**, 우클릭 컨텍스트 메뉴를 사용할 수 있습니다.
- **책갈피, 자동 이어보기 & 창 크기 기억**
  - 앱 종료 또는 폴더/압축파일 전환 시 **마지막 보던 위치가 자동으로 책갈피에 저장**되며, 압축파일을 다시 열면 마지막 읽은 페이지부터 이어봅니다.
  - **`B`** 키로 수동 책갈피 고정, **`F3`** 키로 **책갈피 & 최근 본 위치 패널**을 열어 바로 이어볼 수 있습니다.
  - 창 크기를 조절하면 Retina 논리 픽셀 기준으로 자동 저장되어 다음 실행 시 같은 크기로 열립니다.
- **EXIF & GPS 정보 오버레이 (`Tab`)**
  - 카메라 기종, 렌즈, 셔터스피드, 조리개, ISO, 초점거리, 촬영일시, 디코딩 시간을 표시하며 GPS 좌표 클릭 시 **Apple Maps**로 바로 열 수 있습니다.

## 지원 포맷

| 구분 | 지원 확장자 |
|---|---|
| **일반 이미지** | JPEG (`.jpg`, `.jpeg`, `.jpe`, `.jfif`), PNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM/PBM/PGM/PPM, QOI, DDS |
| **압축파일 (무해제)** | ZIP, CBZ, RAR, CBR, 7Z, CB7, TAR, CBT |

## 설치 방법

### 방법 1: macOS `.dmg` 설치 이미지 사용 (추천)

1. DMG 설치본 생성 (또는 Releases에서 다운로드):
   ```bash
   ./bundle/build-dmg.sh
   open dist/HoneyView-0.1.0-arm64.dmg
   ```
2. 열린 창에서 **`HoneyView.app`**을 **`Applications`** 폴더로 드래그하여 설치합니다.
3. 응용 프로그램 폴더 또는 Spotlight에서 **HoneyView**를 실행합니다.

> **참고 (Ad-hoc 서명 빌드):** 최초 실행 시 macOS 보안 경고가 뜨는 경우, `HoneyView.app`을 우클릭 → **열기**를 선택하거나 터미널에서 `xattr -cr /Applications/HoneyView.app`을 실행해 주세요.

### 방법 2: 소스에서 직접 빌드 및 실행

**요구 사양:** macOS 13.0 이상 (Apple Silicon 권장), Rust `1.95+` (`rustup`), Xcode Command Line Tools (`xcode-select --install`).

```bash
# 특정 폴더(예: 다운로드 폴더), 이미지 또는 압축파일로 바로 실행
cargo run --release -- ~/Downloads

# 전체 유닛 테스트 실행
cargo test --workspace

# 서명된 .app 번들만 빌드
./bundle/build-app.sh
open dist/HoneyView.app
```

## 단축키 안내

### 이미지 뷰어

| 동작 | 단축키 |
|---|---|
| 다음 / 이전 페이지 | `Space`, `PgDn`, `→`, `↓` / `Backspace`, `PgUp`, `←`, `↑`, 마우스 휠 |
| 1페이지 밀림 보정 (두 장 보기) | `Shift + →` / `Shift + ←` |
| 10장 이동 / 처음·끝 | `Cmd + PgDn` / `Cmd + PgUp` / `Home`, `End` |
| 이전 / 다음 폴더·압축파일 | `[` / `]` |
| 두 장 보기 전환 / 좌→우 / 우→좌 | `2` / `7` / `6` |
| 원본(100%) / 창 맞춤 / 폭 맞춤 | `0` / `1` 또는 `9` / `8` |
| 확대 / 축소 / 배율 고정 | `+` / `-` / `Cmd + K` / 트랙패드 핀치 줌 / `Cmd + 휠` |
| 회전(시계/반시계) / 반전(좌우/상하) | `Cmd + R` / `Cmd + L` / `Cmd + M` / `Cmd + F` |
| 리샘플링 셰이더 전환 | `S` (`Nearest` / `Bilinear` / `Bicubic` / `Lanczos3`) |
| 색 반전 / EXIF 자동 회전 토글 | `I` / `E` |
| 압축파일 내부 목록 / UI 숨김 | `Enter` (압축파일: 이미지 목록, 폴더: UI 숨김), `H` (UI 숨김) |
| 파일 매니저 전환 | `F` |
| 책갈피 고정 / 책갈피 패널 | `B` / `F3` |
| EXIF & GPS 오버레이 | `Tab` |
| 전체화면 | `Cmd + Enter`, `Ctrl + Cmd + F`, `F11`, 휠 클릭 |
| 파일 열기 / Finder 보기 / 휴지통 | `Cmd + O` / `Shift + Cmd + R` / `Delete`, `Cmd + Backspace` |
| 종료 | `ESC`, `Cmd + W`, `Cmd + Q` |

### 파일 매니저 (`F`)

| 동작 | 단축키 |
|---|---|
| 항목 선택 이동 | `↑`, `↓`, `←`, `→` |
| 폴더 / 압축파일 / 이미지 열기 | `Enter`, `Space`, 더블클릭 |
| 상위 폴더로 이동 | `Backspace` |
| 선택한 파일 휴지통 이동 | `Delete`, `Cmd + Backspace`, 우클릭 메뉴 |
| 선택한 파일 이름 변경 | `F2`, 우클릭 메뉴 |
| Finder에서 보기 | `Shift + Cmd + R`, 우클릭 메뉴 |
| 책갈피 & 최근 본 위치 | `F3` |
| 뷰어로 돌아가기 | `F`, `ESC` |

## 프로젝트 구조 (Cargo Workspace)

```text
Honeyview-mac/
├── Cargo.toml                  # Workspace 설정
├── crates/
│   ├── hv-core/                # 공통 타입, D4 회전/반전 행렬, ViewState, AppConfig, BookmarkStore
│   ├── hv-vfs/                 # ImageContainer, 로컬 폴더(mmap), 압축파일(ZIP/RAR/7Z/TAR), 파일 목록 & 자연 정렬
│   ├── hv-decoder/             # zune-jpeg SIMD 고속 디코더, image 폴백, EXIF/GPS 파서, 썸네일 생성기
│   ├── hv-cache/               # 멀티스레드 우선순위 프리페치 스케줄러 & 메모리 제한 LRU 캐시
│   ├── hv-renderer/            # wgpu Metal 렌더러, WGSL 리샘플링 셰이더(Bicubic/Lanczos3), 듀얼 페이지 파이프라인
│   ├── hv-platform-macos/      # objc2 macOS 연동 (NSOpenPanel, NSWorkspace Finder/Maps, NSFileManager 휴지통)
│   └── hv-app/                 # 메인 바이너리, winit 이벤트 루프, 파일 매니저, 오버레이 & 다크 스튜디오 UI
└── bundle/
    ├── Info.plist              # macOS 번들 메타데이터 & 확장자 연결
    ├── AppIcon.icns            # 멀티 해상도 앱 아이콘
    ├── build-app.sh            # dist/HoneyView.app 빌드 및 Ad-hoc 서명
    └── build-dmg.sh            # dist/HoneyView-*.dmg 설치 이미지 생성
```

## 라이선스

MIT License
