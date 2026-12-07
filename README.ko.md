# KkulPix (꿀픽스)

> **Apple Silicon macOS를 위해 Rust + Metal(`wgpu`)로 제작한 초고속·무광고 네이티브 이미지, RAW, 애니메이션 및 압축파일 뷰어**

[English](README.md) | [한국어](README.ko.md) | [日本語](README.ja.md)

---

## 주요 기능

- **Apple Silicon 네이티브 초고속 구동 & 광고 없음**
  - Rust + `winit` + `wgpu`(Metal GPU) + `egui` + `objc2` 기반의 100% 네이티브 앱으로, 즉각적인 실행 속도와 유휴 CPU 0.5% 미만, HiDPI(Retina) 선명한 렌더링을 제공하며 광고가 전혀 없습니다.
- **폭넓은 포맷 지원 (일반, 차세대, HDR, 벡터, 일러스트, RAW, 애니메이션)**
  - **일반 포맷**: JPEG (`zune-jpeg` ARM64 NEON SIMD), PNG, APNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM, QOI, DDS
  - **차세대 & Apple 네이티브**: HEIC / HEIF / HIF, AVIF, Animated AVIF(`avis`), JPEG XL(`jxl`, macOS 14+ ImageIO 및 순수 Rust `jxl-oxide` 폴백)
  - **HDR & 벡터**: OpenEXR(`exr`) 및 Radiance HDR(`hdr`, 실시간 ACES 톤매핑 적용), SVG / SVGZ(`resvg`)
  - **일러스트 & 그래픽**: Photoshop(`psd`), Clip Studio Paint(`clip` 인메모리 SQLite 프리뷰 추출)
  - **카메라 RAW**: DNG, CR2, CR3, CRW, NEF, NRW, ARW, SRF, SR2, ORF, RW2, RAF, PEF, IIQ, 3FR, RWL (macOS `ImageIO` 활용)
  - **애니메이션 재생**: Animated AVIF, GIF, WebP, APNG, HEICS 재생/일시정지(`P`) 및 프레임 단위 이동(`,` / `.`)
- **압축파일 압축 해제 없는 직접 보기**
  - **ZIP / CBZ**, **RAR / CBR**, **7Z / CB7**, **TAR / CBT** 파일 내부의 이미지를 디스크에 풀지 않고 메모리에서 바로 탐색합니다.
  - 압축파일 열람 중 **`Enter`** 키를 누르면 내부 **이미지 목록**이 열리며 검색·선택해 원하는 페이지부터 바로 볼 수 있습니다.
- **스마트 2장씩 보기 & 웹툰 연속 스크롤 모드**
  - **2장씩 보기**: 왼쪽→오른쪽(`7`) 및 오른쪽→왼쪽/만화책(`6`) 방향 선택, 와이드 양면 이미지 자동 단독 표시, 첫 페이지(표지) 단독 표시, `Shift + ← / →` 1페이지 어긋남 보정, 마지막 보기 모드 자동 저장.
  - **웹툰 보기 모드(`3`)**: 여러 페이지를 세로로 끊김 없이 이어서 부드럽게 스크롤합니다.
- **모니터별 컬러 프로파일(ICC / ICM) 지원 (`C`)**
  - 현재 창이 표시된 macOS 모니터의 ICC 컬러 프로파일(`NSScreen::colorSpace()`)을 실시간으로 감지하며, 창을 다른 모니터(예: MacBook Display P3 ↔ 외부 sRGB/광색역 모니터)로 옮길 때 자동으로 색상을 재보정합니다.
  - 이미지에 내장된 ICC 프로파일을 `moxcms` 및 macOS CoreGraphics ColorSync로 변환하며, `C` 키로 즉시 ON/OFF 비교가 가능하고 `Tab` 정보창에서 이미지/모니터 ICC 프로파일을 확인할 수 있습니다.
- **AI 생성 이미지 프롬프트 보기 (`Tab`)**
  - **Stable Diffusion (A1111 / Forge)**, **ComfyUI**, **NovelAI**로 생성된 이미지의 프롬프트, 네거티브 프롬프트, 생성 파라미터를 자동 파싱해 표시하며 원클릭 복사(`Copy`)를 지원합니다.
- **EXIF 정보 & Apple 지도 GPS 연동**
  - **`Tab`** 키로 카메라, 렌즈, 셔터스피드, 조리개, ISO, ICC 프로파일 및 GPS 좌표(클릭 시 Apple 지도 열기)를 확인합니다.
- **실시간 Metal GPU 리샘플링 & 변환**
  - WGSL 셰이더 기반 **Nearest**, **Bilinear**, **Bicubic**, **Lanczos3**(`S`) 고화질 보간, 90° 회전, 좌우/상하 반전, 색상 반전, EXIF 자동 회전 지원.
- **내장 파일 매니저(`F`), 책갈피 및 상태 자동 저장**
  - 썸네일 그리드/리스트, 자연어 정렬, 이름 변경(`F2`), macOS 휴지통 이동(`Delete` / `Cmd+Backspace`), Finder 보기(`Shift+Cmd+R`).
  - 종료 및 컨테이너 전환 시 마지막 위치 자동 책갈피 저장, 수동 책갈피(`B` / `F3`), 창 크기 및 2장씩/웹툰 보기 모드 자동 복원.

---

## 설치 방법

### 시스템 요구사항
- **macOS 13.0 (Ventura) 이상** (JXL 및 AVIF 하드웨어 가속은 macOS 14+ 권장)
- **Apple Silicon** (`arm64`: M1 / M2 / M3 / M4)

### 방법 1: `.dmg` 설치 파일 사용
1. GitHub Releases에서 [Apple Silicon용 KkulPix v0.1.4 DMG](https://github.com/SANTAMAGO/KkulPix/releases/download/v0.1.4/KkulPix-0.1.4-arm64.dmg)를 내려받습니다.
2. **`KkulPix.app`** 아이콘을 **`Applications` (응용 프로그램)** 폴더로 드래그합니다.
3. `./bundle/build-dmg.sh`의 기본 빌드는 로컬 사용을 위한 Ad-hoc 서명을 사용합니다. 일반 사용자에게 배포할 때는 Apple **Developer ID Application** 인증서 서명과 Apple 공증(`xcrun notarytool`)을 적용하는 것을 권장합니다.

### 방법 2: 소스 코드에서 직접 빌드
```bash
git clone https://github.com/SANTAMAGO/KkulPix.git
cd KkulPix

# 바로 실행
cargo run --release -- /이미지/또는/압축파일/경로

# 오프라인 패키징에 필요한 의존성 다운로드
cargo fetch --locked

# KkulPix.app과 DMG 생성
./bundle/build-dmg.sh
```
빌드가 완료되면 로컬에 `dist/KkulPix.app`과 `dist/KkulPix-0.1.4-arm64.dmg`가 생성됩니다. `dist/`는 빌드 시 만들어지는 폴더이며 Git 추적에서 제외됩니다.

---

## 단축키 안내

### 탐색 & 레이아웃
| 단축키 | 기능 |
| :--- | :--- |
| `Space` / `→` / `↓` / `PgDn` / `휠 아래` | 다음 이미지 / 다음 펼침면 (웹툰 모드: 아래로 스크롤) |
| `Backspace` / `←` / `↑` / `PgUp` / `휠 위` | 이전 이미지 / 이전 펼침면 (웹툰 모드: 위로 스크롤) |
| `Cmd + PgDn` / `Cmd + PgUp` | 10페이지 앞으로 / 뒤로 이동 |
| `Home` / `End` | 첫 이미지 / 마지막 이미지 |
| `[` / `]` | 이전 / 다음 형제 폴더 또는 압축파일 |
| `2` | 1장 보기 ↔ 2장씩 보기 전환 |
| `7` / `6` | 2장씩 보기 왼쪽→오른쪽 / 오른쪽→왼쪽(만화책) |
| `3` | 웹툰 세로 연속 스크롤 모드 |
| `Shift + →` / `Shift + ←` | 2장씩 보기 페이지 짝 ±1장 이동 보정 |

### 확대/축소, 변환, 색상 & 애니메이션
| 단축키 | 기능 |
| :--- | :--- |
| `1` / `9` | 창 크기에 맞춤 |
| `8` | 가로 폭에 맞춤 |
| `0` / 더블클릭 | 100% 원본 크기 ↔ 창 맞춤 전환 |
| `+` / `-` / `Cmd + 휠` / 트랙패드 핀치 | 확대 / 축소 |
| `Cmd + K` | 이미지 이동 시 확대/축소 배율 고정 |
| `Cmd + R` / `Cmd + L` | 시계 / 반시계 방향 90° 회전 |
| `Cmd + M` / `Cmd + F` | 좌우 반전 / 상하 반전 |
| `S` | GPU 보간 필터 변경 (`Nearest` → `Bilinear` → `Bicubic` → `Lanczos3`) |
| `C` | 모니터별 컬러 프로파일(ICC) 켜기/끄기 |
| `I` / `E` | 색상 반전 / EXIF 자동 회전 켜기/끄기 |
| `P` / `,` / `.` | 애니메이션 재생·일시정지 / 이전 프레임 / 다음 프레임 |

### 오버레이, 책갈피 & 파일 매니저
| 단축키 | 기능 |
| :--- | :--- |
| `Enter` | 압축파일 내부 이미지 목록 열기 (폴더에서는 UI 숨김 전환) |
| `Tab` | EXIF · ICC 프로파일 · AI 프롬프트 오버레이 토글 |
| `F` | 내장 파일 매니저 열기/닫기 |
| `B` / `F3` | 현재 위치 책갈피 고정 / 책갈피 및 최근 위치 목록 열기 |
| `Cmd + O` | 파일/압축파일 열기 대화상자 |
| `Shift + Cmd + R` | Finder에서 보기 |
| `Delete` / `Cmd + Backspace` | 현재 파일 macOS 휴지통으로 이동 |
| `F2` (파일 매니저) | 선택한 파일 이름 변경 |
| `Cmd + Enter` / `F11` / 휠 클릭 | 전체 화면 전환 |
| `Esc` / `Cmd + Q` | 패널 닫기 또는 종료 (마지막 위치·창 크기·보기 모드 자동 저장) |

---

## 라이선스

MIT License.
