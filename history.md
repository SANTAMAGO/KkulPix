# KkulPix 개발 변경 이력 (`history.md`)

> 기록 범위: **2026-12-08 ~ 2026-12-15** (`feat/text-viewer` 브랜치 · `v0.2.0` 한국 웹소설 텍스트 뷰어 및 `v0.2.1` PDF/CJK 안정화 작업)

---

## 2026-12-15

### 1. `v0.2.1` 기본 테스트 공용 클립보드 접근 제거 및 격리 세션 전용 복사 검증 분리 (`feat/text-viewer` 최신)
- **[P2] 기본 테스트(`cargo test --workspace`)에서 `NSPasteboard.generalPasteboard` 및 PDFKit `copy:` 호출 완전 제거** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-platform-macos/tests/pdf_view_main_thread.rs](crates/hv-platform-macos/tests/pdf_view_main_thread.rs))
  - `NativePdfController::copy_selection()`이 내부적으로 `copy_selection_with(on_copy)`를 호출하도록 분리하고, 기본 메인 스레드 테스트는 테스트 대역(콜백 스파이)으로 권한·선택 판정 및 복사 요청 횟수(미선택/스캔본/복사 제한 `0회`, CJK 텍스트 선택 `1회`)를 검증합니다.
  - `hv-platform-macos` 라이브러리와 기본 테스트에서 `NSPasteboard` 헬퍼를 제거하고 `pdf_view_main_thread` 커스텀 하네스의 `--ignored` 처리(무시된 테스트 0건 필터링)를 표준 `libtest` 동작에 맞게 수정했습니다.
  - 정적 심볼 감사(`0건`), ObjC 런타임 인터포저(`read=0 write=0 clear=0 pdfview_copy=0`), macOS `NSPasteboard.general.changeCount` 측정(`delta=0`)으로 기본 테스트의 공용 클립보드 접근 0회를 확인했습니다.
- **실제 `NSPasteboard` 복사 검증을 별도 진입점(`examples/pdf_pasteboard_verify.rs`)으로 분리** ([crates/hv-platform-macos/examples/pdf_pasteboard_verify.rs](crates/hv-platform-macos/examples/pdf_pasteboard_verify.rs))
  - `cargo test --workspace` 실행(인자 유무 불문)에서는 절대 시작되지 않는 별도 예제 바이너리로 분리하고, `--live-pasteboard` 옵션 + 전용 macOS VM(`kern.hv_vmm_present == 1`) 또는 별도 테스트 계정 GUI 로그인 세션(`KKULPIX_ISOLATED_PASTEBOARD_SESSION=1` + `KKULPIX_ISOLATED_TEST_USER`) 사전 검증이 통과하지 않거나 클립보드에 접근할 수 없으면 공용 클립보드를 건드리지 않고 사유를 출력한 뒤 즉시 중단하도록 구현했습니다.
- **검증**: `cargo test --workspace --locked --offline` **98/98 통과**, `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 통과, `git diff --check` 통과, `pdf_view_main_thread` 10회 별도 프로세스 실행(`changeCount delta=0`, 신규 `.ips` 0건).

### 2. `v0.2.1` PDFKit 뷰 테스트 메인 스레드 이관 · 미선택 복사 성공 알림 차단 · PDF 알림 고정 상태바 이동 (`a2d5023`)
- **[P2] PDFKit `NSView`/`PDFView` 네이티브 테스트를 macOS 프로세스 메인 스레드로 이관** ([crates/hv-platform-macos/Cargo.toml](crates/hv-platform-macos/Cargo.toml), [crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-platform-macos/tests/pdf_view_main_thread.rs](crates/hv-platform-macos/tests/pdf_view_main_thread.rs))
  - 기존 Rust 테스트 워커 스레드에서 실행되던 `PDFView` 네이티브 테스트 3종을 `harness = false` 전용 통합 테스트 바이너리(`pdf_view_main_thread`)로 분리해 생성·레이아웃·조작·해제 전 과정을 프로세스 메인 스레드에서 실행하도록 변경했습니다.
  - 진입부·`new_detached_for_test`·`Drop`에서 `MainThreadMarker::new()` 및 `+[NSThread isMainThread]` 검사를 강제하며, A0 맞춤·회전된 CropBox·책갈피 복원·역스크롤 재시도·숨김 상태 보류 검증을 모두 유지했습니다.
  - 별도 프로세스 10회 연속 실행 10/10 통과 및 신규 `.ips` 크래시 리포트 `0건`을 확인했습니다.
- **[P3] 선택된 텍스트가 없을 때 복사 성공 알림 차단 및 권한/선택/복사 결과 3분류** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-platform-macos/src/lib.rs](crates/hv-platform-macos/src/lib.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs), [crates/hv-app/src/pdf_viewer.rs](crates/hv-app/src/pdf_viewer.rs))
  - `PdfCopyResult::{Copied, NoSelection, CopyingRestricted}`를 도입해 `allowsCopying` 권한을 최우선 확인하고, `currentSelection.string`에 비어 있지 않은 텍스트가 있을 때만 PDFKit `copy:`를 호출합니다.
  - 하단 `복사 (Cmd+C)` 버튼과 앱이 처리하는 `Cmd+C` 모두 동일한 `PdfViewerAction::CopySelection` 판정 경로를 사용하며, 복사 완료 / 선택된 텍스트 없음 / 문서에서 복사 제한을 구분해 안내합니다.
  - 메인 스레드 네이티브 테스트에서 미선택·스캔본·복사 제한·한중일(`한국어 日本語 中文`) 텍스트 선택 및 실제 macOS `NSPasteboard` 일치 검증까지 완료했습니다.
- **[P3] PDF 알림을 `PDFView`와 겹치지 않는 고정 높이 상태 영역(`hv_pdf_status_bar`)으로 이동** ([crates/hv-app/src/pdf_viewer.rs](crates/hv-app/src/pdf_viewer.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - 네이티브 `PDFView` 뒤에 가리던 부유 `pdf_toast_overlay`를 제거하고, 하단 네비게이션 바 아래에 항상 `26pt` 고정 높이로 자리하는 `hv_pdf_status_bar`를 배치했습니다.
  - 긴 파일명은 말줄임(`.truncate()`) 처리하고 마우스 호버로 전체 문구를 확인할 수 있으며, 알림 표시·소멸 시 `PDFView` 표시 영역과 확대 배율·읽기 위치가 전혀 튀지 않도록 보장했습니다.
- **검증**: `cargo test --workspace --locked --offline` **98/98 통과**, `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 통과, `git diff --check` 통과, `pdf_view_main_thread` 10회 별도 프로세스 실행(신규 `.ips` 0건), 실제 `KkulPix.app` 440pt/680pt/1280pt 창 검증 및 `dist/KkulPix-0.2.1-arm64.dmg` 재빌드 완료.

---

## 2026-12-14

### 1. `v0.2.1` PDF 소형 배율·역방향 스크롤 재시도·좁은 창 툴바/사이드바·PDFKit 테스트 직렬화 안정화 (`05a7858`)
- **초대형 페이지(`A0` 포스터 등) 25% 미만 자동 맞춤 및 1% 기술 하한 적용** (`5a358ff`, `f070f59` — [crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs), [crates/hv-app/src/pdf_viewer.rs](crates/hv-app/src/pdf_viewer.rs))
  - 수동 확대/축소 범위(`25%..600%`)와 분리된 자동 맞춤 하한(`PDF_MIN_FIT_SCALE = 0.01`, `1%`)을 도입하고 `PDFView.minScaleFactor`를 동적으로 내려 `A0` 등 대형 페이지도 `FitPage`/`FitWidth`에서 잘리지 않게 표시하며, 극단 `/MediaBox`가 `0%` HUD 표기나 0에 수렴하는 배율을 만들지 않도록 차단했습니다.
  - 25% 미만 자동 맞춤 상태에서 축소(`Cmd+-` / `−`)를 눌렀을 때 오히려 25%로 확대되던 현상을 `zoom_by -> Option<f32>`로 방지했습니다.
- **역방향 스크롤 경계 재시도 및 모달 표시 중 지연 맞춤 처리** (`5a358ff`, `f070f59` — [crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - 200ms 진동 방지 가드 중 역방향 스크롤 후 멈춘 경우 `scroll_fit_retry_at`과 `about_to_wait` 타이머로 만료 직후 1회 재적용하도록 보완했습니다.
  - `PDFView`가 모달 오버레이(`F3` 북마크 등)에 가려진 동안 발생한 페이지 변경 알림은 뷰가 다시 표시될 때까지 맞춤 적용을 보류하고, `set_display_mode` 전환 시 남은 재시도 상태를 초기화합니다.
- **좁은 창 상·하단 툴바 줄바꿈, 컨트롤 순서 통일, 제목 자연 폭 및 사이드바 캔버스 보호** (`2bcb661`, `f070f59` — [crates/hv-app/src/pdf_viewer.rs](crates/hv-app/src/pdf_viewer.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - 좁은 창(`< 1120px` 상단, `< 900px` 하단)에서 툴바를 줄바꿈해 PDF 캔버스 높이를 확보하고, 넓은 창·좁은 창 모두에서 동일한 좌→우 컨트롤 순서(`− / % / +`, `북마크 목록 / 복사`)와 자연 폭 제목 말줄임(`max_width = 180px`)을 유지하도록 정리했습니다.
  - 목차(`200px`)와 검색(`240px`) 사이드바가 동시에 열려도 최소 PDF 캔버스 폭(`min(220px, 40%)`)을 보장하며, 공간이 부족한 좁은 창에서는 단일 사이드바 전환 및 검색 닫기(`close_search_bar`)로 캔버스 잠식을 방지합니다.
- **병렬 테스트 환경 PDFKit/AppKit `SIGSEGV` 레이스 수정** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs))
  - `hv-platform-macos`의 PDFKit/`PDFView` 단위 테스트들이 Rust 기본 병렬 스레드에서 동시 실행될 때 간헐적으로 발생하던 `SIGSEGV`를 `PDFKIT_TEST_LOCK` 직렬화로 해결했습니다(병렬 10회 연속 실행 10/10 통과).
- **검증**: `cargo test --workspace --locked --offline` **95/95 통과**, `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 통과, `dist/KkulPix.app` 및 `dist/KkulPix-0.2.1-arm64.dmg` 재빌드·검증 완료.

---

## 2026-12-09

### 1. `v0.2.1` PDF 연속 스크롤 페이지 맞춤(`FitPage`) 배율 통일 및 자동 갱신 안정화 (`de72ff2`)
- **[P3] 연속 스크롤 + 페이지 맞춤이 페이지 높이를 무시하던 문제 수정** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-platform-macos/src/lib.rs](crates/hv-platform-macos/src/lib.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - Apple PDFKit의 `autoScales = YES`가 `SinglePageContinuous` 모드에서 너비 맞춤으로 동작해 세로형 PDF(`440 × 540 pt`)가 약 `286%`로 확대되며 하단이 잘리던 문제를 해결했습니다.
  - `oriented_page_size` 및 `compute_pdf_fit_scale`을 도입해 `PDFView.pageBreakMargins`와 여유 패딩을 반영한 `min(표시 영역 너비 / 페이지 너비, 표시 영역 높이 / 페이지 높이)`를 명시적으로 계산·적용하여 **페이지 보기**와 **연속 스크롤** 모두에서 `FitPage`가 동일한 의미(페이지 상단~하단 전체가 한 화면에 들어옴, `1280×760` 뷰 기준 `136.0%`)로 동작하도록 통일했습니다.
  - `-[PDFPage boundsForBox:kPDFDisplayBoxCropBox]`가 미회전 페이지 좌표를 반환함을 검증해 `rotation % 180 != 0`일 때 가로·세로를 단 한 번만 교환(회전 중복 적용 방지)하도록 보장했습니다.
- **표시 영역/페이지 변경 시 배율 재계산 및 스크롤-배율 진동 차단** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - 최초 PDF 열기(첫 프레임 도착 전 책갈피 목적지 대기 복원 포함), 책갈피 복원, 창 리사이즈, 목차/검색 사이드바 열기·닫기, 페이지 보기↔연속 스크롤 전환, 혼합 방향/회전 문서의 페이지 이동(`go_to_page`/`next_page`/`prev_page`/`first_page`/`last_page`/`go_to_destination`/`go_to_search_match`/`PDFViewPageChangedNotification`) 전 경로에서 배율을 재계산하고 상단 HUD에 PDFKit 실제 `scaleFactor`를 즉시 반영합니다.
  - `PDFViewPageChangedNotification`과 `PDFViewScaleChangedNotification` 핸들러를 분리하고, 프로그래밍적 배율/프레임 갱신 중 알림 억제(`suppress_depth`), 페이지 크기 기반 시그니처(`FitAppliedSignature`), 200ms 경계 진동 가드(`last_scroll_fit_transition`)를 적용해 스크롤↔배율 무한 피드백 루프를 차단했습니다.
  - 연속 스크롤 마지막 페이지에서 `currentDestination`이 이전 페이지를 가리키며 모드 전환/책갈피 저장 시 한 쪽 뒤로 밀리던 엣지 케이스도 `currentPage` 일치 검증으로 함께 보완했습니다.
  - `FitWidth`(너비 기준 배율 유지)와 `CustomZoom`(사용자 배율 유지)의 기존 동작을 그대로 보존했습니다.
- **검증**: `cargo test --workspace --locked --offline` **92/92 통과**(순수 배율 수학 테스트 + 실제 macOS `PDFView` 컨트롤러 테스트 3종 추가), `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` 통과, `git diff --check` 통과, 서명된 `KkulPix.app` 및 `dist/KkulPix-0.2.1-arm64.dmg`(`codesign`/`hdiutil verify` 통과) 실앱 6케이스 검증(패닉 0건, `.ips` 크래시 증가 0건).

### 2. `v0.2.1` CJK TTC 글꼴 인덱스 패닉 · `PingFangUI.ttc` 빈 글자 차단 · PDF 텍스트 표본 판별 개선 (`dca140f`)
- **[P1] 파일 기준 TTC 인덱스 조회 및 렌더러 사전 검증으로 글꼴 패닉 차단** ([crates/hv-platform-macos/src/fonts.rs](crates/hv-platform-macos/src/fonts.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - 제한된 환경에서 Core Text가 가변 폰트 컬렉션(`PingFangUI.ttc`, 실제 32페이스)의 가변 인스턴스까지 펼친 설명자 순번(`180`, `186`)을 TTC 인덱스로 오인해 `egui`/`harfrust`가 패닉하던 문제를 수정했습니다.
  - `skrifa::raw::FileRef`로 실제 `.ttc`/`.ttf`/`.otf` 파일을 직접 열어 `nameID=6` 및 `fvar` named instance PostScript 이름으로 정확한 파일 페이스 인덱스(`PingFang.ttc`: SC `3`/TC `2`, `PingFangUI.ttc`: SC `20`/TC `21`)를 조회하며, 이름을 안정적으로 찾을 수 없으면 임의 인덱스로 대체하지 않고 해당 후보를 건너뜁니다.
  - 시작 기본 글꼴·Core Text 후보·지역 전환(`KO → JA → ZH-S → ZH-T`) 전 경로에 `font_face_count` + `harfrust::Font::new` + `skrifa::FontRef::from_index` 사전 검증(`validate_font_face_for_renderer`)을 적용하고, 실패 후보는 경고 로그 후 다음 대체 글꼴로 복구하며 새 세트가 검증되기 전에는 기존 글꼴 세트와 `config.toml`을 유지합니다.
- **[P2] 아웃라인 미지원(`hvgl` 전용 `PingFangUI.ttc` 등) 빈 글자 글꼴 후보 자동 제외** ([crates/hv-platform-macos/src/fonts.rs](crates/hv-platform-macos/src/fonts.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - `PingFangUI.ttc`는 `glyf`/`CFF`/`CFF2` 없이 Apple 전용 `hvgl` 테이블만 가져 `cmap`이 `has_glyph=true`를 반환하면서도 `skrifa`/`egui`가 픽셀 면적 `0`인 빈칸을 그리던 문제를 수정했습니다.
  - 등록 전 검증(`validate_font_face_for_renderer`)에서 `outline_glyphs().format().is_some()` 및 대표 가시 문자(라틴·한글·일본어 가나/한자·간체·번체·공통 한자·CJK 문장부호 `—·。·、·：`, 공백/줄바꿈 제외) 실제 `OutlinePen` 드로우 면적을 검사해 빈 글리프를 만드는 후보를 자동 제외하고 같은 지역 내장 대체 글꼴(`STHeiti Light.ttc`, `Hiragino Sans GB.ttc`, `Songti.ttc`)로 전환합니다.
  - 회귀 테스트에 `uv_rect.size > 0 && !uv_rect.is_nothing()` 가시 픽셀 검증과 `PingFangUI.ttc` 수정 전(빈 글자 발생) vs 수정 후(자동 제외 및 100% 가시 렌더링) 대조 검증을 추가했습니다.
- **[P3] PDF 텍스트 레이어 3상태 표본 판별 및 검색 상태 동기화** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-app/src/pdf_viewer.rs](crates/hv-app/src/pdf_viewer.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - `PdfTextLayerStatus::{ConfirmedPresent, ConfirmedAbsentAllPages, UnverifiedSampleEmpty}`를 도입해 전 페이지를 확인한 스캔 PDF와 일부 표본(24쪽)만 비어 있는 대용량/혼합 PDF(예: 49쪽 중 2쪽에만 텍스트)를 구분했습니다.
  - 표본 검사 결과와 무관하게 검색을 항상 허용하고, 검색 결과 발견 시 `ConfirmedPresent`로 즉시 승격하며 첫 일치 페이지로 이동·HUD 페이지 표시를 동기화합니다.
- **버전 상향**: `0.2.0` → `0.2.1` ([Cargo.toml](Cargo.toml), [bundle/Info.plist](bundle/Info.plist), [bundle/build-dmg.sh](bundle/build-dmg.sh)).

### 2. 레거시 ZIP 책갈피 복구 · 네이티브 macOS PDF 읽기 모드(`PDFKit`) · 한중일(CJK) Core Text 글꼴 캐스케이드 (`1a2f763`)
- **[P2] 레거시 ZIP 책갈피(`entry_id` 없음) 원래 회차 복구 및 안전 처리** ([crates/hv-vfs/src/container.rs](crates/hv-vfs/src/container.rs), [crates/hv-vfs/src/archive.rs](crates/hv-vfs/src/archive.rs), [crates/hv-core/src/bookmarks.rs](crates/hv-core/src/bookmarks.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - `entry_id`가 없는 이전 버전 `bookmarks.toml`의 ZIP 책갈피(예: CP949 `가.txt`)를 `Auto`/`CP949`/`CP437` 인코딩 변경 후 열어도, 현재 표시명과 모든 레거시 인코딩 후보를 ZIP `stable_entry_id` 기준으로 중복 제거해 단일 후보면 정확히 해당 회차·위치로 복원하고 `BookmarkStore::upgrade_legacy_entry_id`로 `entry_id`를 승격합니다.
  - 후보가 0개이거나 2개 이상(모호함)일 때는 임의의 회차로 이동하거나 기존 책갈피를 덮어쓰지 않고, 안내 토스트와 함께 회차/이미지 선택 목록(`PendingArchivePicker`)을 열어 사용자가 직접 고르게 하며 이전 오프셋을 다른 회차에 적용하지 않습니다.
- **macOS 네이티브 PDF 읽기 모드 (`Apple PDFKit`)** ([crates/hv-platform-macos/src/pdf.rs](crates/hv-platform-macos/src/pdf.rs), [crates/hv-app/src/pdf_viewer.rs](crates/hv-app/src/pdf_viewer.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs), [crates/hv-app/src/browser.rs](crates/hv-app/src/browser.rs), [crates/hv-app/src/overlays.rs](crates/hv-app/src/overlays.rs), [bundle/Info.plist](bundle/Info.plist))
  - 파일 브라우저(`F`), `Cmd+O`, Finder "다음으로 열기"(`com.adobe.pdf` + `NSApplicationDelegate` `application:openURLs:` 동적 등록), 드래그 앤 드롭, CLI 인자로 로컬 `.pdf`를 URL 기반 지연 열기합니다.
  - KkulPix `winit` `NSWindow` 내부에 네이티브 `PDFView`를 임베드해 임베디드 폰트·일본어 세로쓰기(`縦書き`)·회전/혼합 방향·Retina 확대를 그대로 렌더링하며, 모달 오버레이(`F3` 북마크, 암호 입력, 오류 화면) 표시 시 네이티브 뷰를 자동 숨김 처리합니다.
  - 페이지 넘김 ↔ 연속 스크롤(`M`), 페이지 번호 점프, 페이지 맞춤/너비 맞춤/사용자 확대(TXT 글자 크기와 독립 저장), 계층형 목차(`PDFOutline` — `destination` 및 `PDFActionGoTo` 모두 지원), 텍스트 선택·복사(`Cmd+C`, `allowsCopying` 권한 준수), 비동기 검색(`beginFindString:withOptions:`, 이전/다음 이동, 하이라이트, 취소, 스캔본 텍스트 레이어 없음 안내)을 구현했습니다.
  - 암호 보호 PDF(`isLocked` / `unlockWithPassword:`)의 마스킹 암호 입력·오류 재시도·취소(암호는 절대 로그·저장하지 않음), 손상 PDF 안전 오류 화면, 외부 링크 사용자 클릭 시 열기(`PDFViewWillClickOnLink:withURL:`), PDF 전용 `(path, page_index, PDFDestination x/y)` 자동 저장 및 수동 책갈피(`bookmarks.toml` 하위 호환)를 추가했습니다.
- **Core Text 동적 한중일(CJK) 글꼴 캐스케이드 (`ko` / `ja` / `zh-Hans` / `zh-Hant`)** ([crates/hv-platform-macos/src/fonts.rs](crates/hv-platform-macos/src/fonts.rs), [crates/hv-core/src/config.rs](crates/hv-core/src/config.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs), [crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - Apple 시스템 폰트를 앱 번들에 복사하지 않고 macOS Core Text(`CTFontCopyDefaultCascadeListForLanguages` + `CTFontManagerCreateFontDescriptorsFromURL`)로 정확한 `.ttc` 페이스를 동적 조회해 UI(제목·목차·검색·파일명·책갈피)와 텍스트 뷰어(고딕/명조/고정폭)에서 한·일·중 간체·번체 및 CJK 문장부호(`CJKSymbolsFallback.ttc`)를 누락 없이 표시합니다.
  - 지역 한자 자형 우선순위(`CjkFontPreference`: `KO` / `JA` / `ZH-S` / `ZH-T`) 전환 UI를 추가하고, 기본(한국어/일본어) 모드에서 65 MiB `Songti.ttc` 지연 로드 및 임시 파일 버퍼 제거로 폰트 메모리 부담을 최소화했습니다.
  - HUD 버튼의 비-BMP 이모지를 정리해 `epaint` 토푸 글리프 경고 0건을 달성했습니다.

### 2. ZIP 교체 안전성 · 레거시 책갈피 보존 · 연속 스크롤 리사이즈 고정 (`49348d4`)
- **동일 내부 파일명 교체 ZIP 오프셋 차단** ([crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - `resolve_reopened_entry_target`에서 기존 ZIP 안정 식별자(`stable_entry_id`)가 있으면 새 ZIP 목록에서 ID 일치 여부만 엄격하게 확인하도록 수정했습니다.
  - 같은 경로의 ZIP을 동일한 내부 파일명(`novel.txt`)이지만 본문이 다른 ZIP으로 교체한 뒤 ZIP 파일명 인코딩을 변경해도, 이전 문단의 행·문자 오프셋이 새 본문에 적용되거나 최근 위치(`last_positions`)에 잘못 기록되지 않고 첫 화면부터 열립니다.
  - `reload_text_archive_for_filename_encoding`을 `apply_archive_filename_encoding`과 직접 연결해 동일 경로 단위 테스트로 검증했습니다.
- **엔트리 ID가 없는 이전 버전 수동 책갈피 보존** ([crates/hv-core/src/bookmarks.rs](crates/hv-core/src/bookmarks.rs))
  - `BookmarkStore::add_manual_bookmark`에서 새 ZIP 책갈피(`entry_id: Some(...)`)와 기존 레거시 책갈피(`entry_id: None`)를 비교할 때 목록 순번(`page_index`)만으로 기존 항목을 덮어쓰지 않고 보존하도록 수정했습니다.
  - 동일 `entry_id` 재저장 시 갱신, 이미지/텍스트 책갈피 분리, 레거시 `bookmarks.toml` 호환은 그대로 유지합니다.
- **연속 스크롤 모드 실시간 창 너비·글자 크기 변경 시 읽던 문장 유지** ([crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - `ScrollLayoutSignature`를 도입해 연속 스크롤 모드에서 창 너비(`780px ↔ 510px`)나 글자 크기(`18pt ↔ 24pt`)가 바뀌면 렌더링 전 기준 문자(`anchor_char_offset`)가 포함된 줄로 `scroll_px`를 재정렬합니다.
  - 반복 리사이즈 시에도 기준 문자가 앞줄로 밀리지 않으며(zero drift), 이후 사용자가 직접 스크롤하면 새 위치로 즉시 갱신되고 자동 저장·책갈피 복원도 정상 동작합니다.

### 2. ZIP 엔트리 안정 식별자 · 축소 직후 재페이지네이션 · 실시간 리사이즈 · 원자적 교체 감지 · 압축 TXT 제로 카피 (`3429009`)
- **ZIP 파일명 인코딩 변경 시 같은 회차·이미지 유지** ([crates/hv-vfs/src/container.rs](crates/hv-vfs/src/container.rs), [crates/hv-vfs/src/archive.rs](crates/hv-vfs/src/archive.rs), [crates/hv-core/src/bookmarks.rs](crates/hv-core/src/bookmarks.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - ZIP 엔트리별 안정 식별자(`zip:<원본인덱스>:<원본파일명CRC>:<본문CRC>:<크기>`)와 `BookmarkEntry.entry_id`를 도입해 `Auto → CP949 → CP437 → Auto` 순환으로 정렬 순서가 뒤집혀도(`가.txt`/`똠.txt`, `가.png`/`똠.png`) 같은 본문·이미지와 읽기 위치를 유지합니다.
- **열린 TXT 축소 직후 남은 본문 건너뛰기 방지** ([crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - `NextPageState::{NeedsLayout, Cursor, AtEof}` 3상태와 `recompute_next_page_state`를 도입해, 파일이 축소된 직후 화면이 다시 그려지기 전에 페이지 이동을 눌러도 남은 본문을 건너뛰어 다음 화로 넘어가지 않고 현재 회차 내에서 정상 이동합니다.
- **페이지 모드 실시간 창 너비·글자 크기 변경 시 문장 위치 유지** ([crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - `PagedLayoutSignature`와 `anchor_char_offset`을 도입해 열려 있는 상태에서 창 너비나 글자 크기를 바꿔도 읽던 기준 문자가 포함된 줄이 상단에 유지되며, 이전 레이아웃 기준 `page_history` 정리 및 앞/뒤 이동·책갈피 복원이 새 레이아웃에 맞게 이어집니다.
- **외부 편집기 임시 파일 쓰기 + 이름 변경(atomic replace) 감지** ([crates/hv-text/src/lazy_doc.rs](crates/hv-text/src/lazy_doc.rs), [crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - `TextSource::File`에서 Unix `(dev, ino)` 변경을 감지해 새 파일 핸들로 자동 재열기하고 캐시 청크 초기화·인코딩/BOM 재감지·토스트 알림을 수행합니다. 교체 순간 일시적으로 파일을 열 수 없어도 앱이 중단되지 않고 다음 갱신 시 재시도합니다.
- **압축 TXT 열기 전체 버퍼 복사 제거** ([crates/hv-vfs/src/container.rs](crates/hv-vfs/src/container.rs), [crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - `ImageBytes::into_vec(self)`로 `Vec<u8>` 소유권을 복사 없이 `TextSource`에 직접 이전했습니다.
  - 48 MiB Deflated ZIP TXT 독립 열기 실측(`/usr/bin/time -l`) 기준 최대 RSS가 `102.77 MiB` → `54.67 MiB`로 약 `48.1 MiB`(46.8%) 감소했습니다.

---

## 2026-12-08

### 1. 텍스트 뷰어 재검수 수정 및 README 가이드 확장 (`96a9378`)
- **줄바꿈 없는 긴 문단 중간 읽기 위치 저장/복원** ([crates/hv-core/src/bookmarks.rs](crates/hv-core/src/bookmarks.rs), [crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs), [crates/hv-app/src/app.rs](crates/hv-app/src/app.rs))
  - `BookmarkEntry`에 `text_row_offset`, `text_char_offset`을 추가해 긴 단일 문단의 2페이지 이상 중간 위치까지 자동 저장·수동 책갈피·혼합 압축파일 `V` 왕복·앱 재실행 시 정확히 복원합니다.
- **레거시 ZIP 파일명 인코딩 수동 선택 (`Auto` / `CP949` / `CP437`)** ([crates/hv-core/src/config.rs](crates/hv-core/src/config.rs), [crates/hv-vfs/src/archive.rs](crates/hv-vfs/src/archive.rs), [crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs), [crates/hv-app/src/ui.rs](crates/hv-app/src/ui.rs))
  - TXT 본문 인코딩과 독립된 `ArchiveFilenameEncoding` 설정 및 UI(텍스트 뷰어 `T` 설정 패널 + 이미지 뷰어 상단 `ZIP:` 토글 버튼)를 추가해 모호한 짧은 레거시 파일명(`똠.txt`, `créé.txt`)을 수동 복구할 수 있게 했습니다.
- **열린 로컬 TXT 축소 시 실제 EOF 실시간 추적** ([crates/hv-text/src/lazy_doc.rs](crates/hv-text/src/lazy_doc.rs), [crates/hv-app/src/text_viewer.rs](crates/hv-app/src/text_viewer.rs))
  - `TextSource::File`의 `total_bytes`를 `AtomicU64`로 전환해 청크 경계/청크 중간/0바이트 축소 시 stale 캐시를 정리하고 빈 페이지 반복 없이 실제 EOF에서 멈추거나 다음 회차로 넘어가도록 수정했습니다.
- **README 다국어 텍스트 뷰어 가이드 보강** ([README.md](README.md), [README.ko.md](README.ko.md), [README.ja.md](README.ja.md))
  - 텍스트 뷰어 사용 가이드 섹션과 본문/ZIP 파일명 인코딩 독립 제어, 혼합 압축파일 전환(`V`), 타이포그래피, 지연 로딩, 정밀 북마크 안내를 추가했습니다.

### 2. 텍스트 뷰어 1차 검수 수정 및 `main` 병합 (`23f090c`)
- **혼합 압축파일 지원 및 `V` 전환**: 표지 이미지 + 소설 본문이 함께 있는 ZIP/폴더에서 기본 뷰어 선택(1표지+1소설은 텍스트 우선) 및 `V` 키·상단 버튼 양방향 전환 추가.
- **한국 Windows 레거시 CP949 ZIP 파일명 해석**: `0x7075` Unicode Path Extra → UTF-8 → 검증된 CP949 → CP437 우선순위 디코딩 적용.
- **UTF-16 LE/BE 이모지 서로게이트 페어 경계 및 짧은/빈 읽기 크래시 수정**: 64 KiB / 256 KiB 청크 경계에서 4바이트 UTF-16 서로게이트 쌍이 깨지지 않도록 보정.
- **이미지/텍스트 책갈피 및 최근 위치 분리**: `(container_path, is_text)` 키 분리로 동일 폴더·혼합 압축파일의 이미지 위치와 텍스트 위치를 독립 저장.
- **macOS NFD 한글 파일명 카드 표시 개선**: NFD → NFC 조합 및 `unicode-segmentation` 그래핌 단위 말줄임 + 전체 파일명 툴팁 추가.
- `origin/main` (`v0.1.4`, `3f07440`) 최신 변경 병합.

### 3. `v0.2.0` 한국 웹소설 최적화 텍스트 뷰어 최초 구현 (`32dedd0`)
- 새 워크스페이스 크레이트 [`crates/hv-text`](crates/hv-text) 신설:
  - macOS 네이티브 `libiconv` 기반 **UTF-8(BOM 포함/미포함) · CP949 · EUC-KR · UTF-16 LE/BE** 자동 감지 및 수동 전환.
  - 앞부분 64 KiB 샘플링 + 줄 단위 64 KiB 청크 지연 로딩 및 최대 ~1.5 MiB LRU 캐시 엔진(`LazyTextDocument`).
- [`crates/hv-vfs`](crates/hv-vfs) 확장: 로컬 폴더 및 ZIP/RAR/7Z/TAR 압축파일 내 `.txt`/`.text`/`.md`/`.log`/`.nfo` 직접 열람 및 회차명 자연 정렬(`1화.txt` → `2화.txt` → `10화.txt`).
- [`crates/hv-app/src/text_viewer.rs`](crates/hv-app/src/text_viewer.rs) 구현:
  - **페이지 넘김 모드** / **연속 스크롤 모드**(`M` 전환)
  - macOS 한글 글꼴(**Apple SD Gothic Neo**, **AppleMyungjo**, **SF Mono**), 글자 크기·자간·행간·상하/좌우 여백·최대 폭·4종 테마(Dark/Sepia/Light/OLED) 실시간 조절(`T`) 및 영구 저장
  - 하단 진행률 스크러버, 회차 목록(`L`), 마지막 읽은 위치 자동 저장 및 수동 책갈피(`B` / `F3`)
- 버전 `0.2.0` 갱신 (`Cargo.toml`, `bundle/Info.plist`, `bundle/build-dmg.sh`).
