//! Korean web-novel optimized Text Viewer UI & reader controller.
//!
//! Features:
//! - Automatic CP949 / EUC-KR / UTF-8 / UTF-16 encoding detection with manual override
//! - True lazy chunked loading for large TXT files (disk seek + bounded LRU window)
//! - Two reading modes: clean line-aligned Paged mode & smooth Continuous Scroll mode
//! - Real-time font family (Gothic / Myungjo Serif / Mono), font size, letter spacing (자간),
//!   line height (행간), margins (여백), max width, and theme controls
//! - Pinpoint byte-offset tracking for automatic last-read position saving & restoration

use egui::text::LayoutJob;
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Pos2, Rect, RichText, Sense,
    Stroke, TextFormat, Vec2,
};
use hv_core::{
    ContainerKind, TextEncodingPreference, TextFontFamily, TextReadingMode, TextTheme,
    TextViewerConfig,
};
use hv_text::{DetectedEncoding, LazyTextDocument, TextChunk, TextLine, TextSource};
use hv_vfs::ImageContainer;
use std::sync::Arc;

/// Maximum consecutive lazy chunks retained in the active continuous-scroll sliding window (~192 KiB).
const MAX_WINDOW_CHUNKS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageCursor {
    byte_offset: u64,
    row_offset: usize,
}

#[derive(Debug, Clone)]
pub enum TextViewerAction {
    OpenBrowser,
    SwitchToImageViewer,
    OpenChapterList,
    AddBookmark,
    ConfigChanged,
    PositionChanged,
    Toast(String),
}

struct ThemePalette {
    bg: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    border: Color32,
    bar_bg: Color32,
}

fn palette_for(theme: TextTheme) -> ThemePalette {
    match theme {
        TextTheme::Dark => ThemePalette {
            bg: Color32::from_rgb(20, 22, 27),
            text: Color32::from_rgb(228, 232, 240),
            muted: Color32::from_rgb(142, 150, 168),
            accent: Color32::from_rgb(245, 204, 84),
            border: Color32::from_rgb(52, 56, 70),
            bar_bg: Color32::from_rgba_unmultiplied(24, 26, 33, 244),
        },
        TextTheme::Sepia => ThemePalette {
            bg: Color32::from_rgb(245, 237, 218),
            text: Color32::from_rgb(54, 43, 32),
            muted: Color32::from_rgb(120, 102, 82),
            accent: Color32::from_rgb(166, 98, 28),
            border: Color32::from_rgb(208, 194, 166),
            bar_bg: Color32::from_rgba_unmultiplied(238, 228, 204, 246),
        },
        TextTheme::Light => ThemePalette {
            bg: Color32::from_rgb(250, 249, 246),
            text: Color32::from_rgb(31, 35, 42),
            muted: Color32::from_rgb(108, 114, 126),
            accent: Color32::from_rgb(34, 102, 204),
            border: Color32::from_rgb(214, 218, 224),
            bar_bg: Color32::from_rgba_unmultiplied(244, 244, 241, 246),
        },
        TextTheme::OledBlack => ThemePalette {
            bg: Color32::from_rgb(6, 7, 10),
            text: Color32::from_rgb(208, 214, 224),
            muted: Color32::from_rgb(122, 130, 146),
            accent: Color32::from_rgb(245, 204, 84),
            border: Color32::from_rgb(40, 44, 56),
            bar_bg: Color32::from_rgba_unmultiplied(12, 14, 18, 244),
        },
    }
}

pub fn egui_font_family_for(family: TextFontFamily) -> FontFamily {
    match family {
        TextFontFamily::SansSerif => FontFamily::Name("text_sans".into()),
        TextFontFamily::Serif => FontFamily::Name("text_serif".into()),
        TextFontFamily::Monospace => FontFamily::Name("text_mono".into()),
    }
}

pub struct TextViewerState {
    pub container: Option<Arc<dyn ImageContainer>>,
    pub current_index: usize,
    pub doc: Option<LazyTextDocument>,
    pub load_error: Option<String>,

    /// Exact byte offset of the top visible line in the active chapter (for progress & auto-save).
    pub current_byte_offset: u64,
    /// Current line wrap-row offset inside `current_byte_offset` (Paged mode).
    current_row_offset: usize,
    /// Cursor immediately following the last rendered line/row of the current page (Paged mode).
    next_page_cursor: Option<PageCursor>,
    /// History stack of previous page cursors for exact backward page turns.
    page_history: Vec<PageCursor>,

    /// Sliding window of up to `MAX_WINDOW_CHUNKS` consecutive chunks for Continuous Scroll mode.
    window_chunks: Vec<Arc<TextChunk>>,
    /// Vertical pixel scroll offset inside `window_chunks` (Continuous Scroll mode).
    scroll_px: f32,
    /// Last measured viewport content height (used for page/scroll steps via keyboard).
    last_content_height: f32,
    /// Pending scroll pixel delta from keyboard / wheel.
    pending_scroll_delta: f32,

    /// Number of images available in the same mixed archive (0 if none), enabling `V` switch.
    pub counterpart_image_count: usize,
    pub show_settings: bool,
    pub ui_hidden: bool,
}

impl Default for TextViewerState {
    fn default() -> Self {
        Self {
            container: None,
            current_index: 0,
            doc: None,
            load_error: None,
            current_byte_offset: 0,
            current_row_offset: 0,
            next_page_cursor: None,
            page_history: Vec::new(),
            window_chunks: Vec::new(),
            scroll_px: 0.0,
            last_content_height: 640.0,
            pending_scroll_delta: 0.0,
            counterpart_image_count: 0,
            show_settings: false,
            ui_hidden: false,
        }
    }
}

impl TextViewerState {
    pub fn has_document(&self) -> bool {
        self.container.is_some()
    }

    pub fn current_entry_name(&self) -> Option<&str> {
        self.container
            .as_ref()?
            .entries()
            .get(self.current_index)
            .map(|e| e.name.as_str())
    }

    pub fn active_encoding(&self) -> Option<DetectedEncoding> {
        self.doc.as_ref().map(|d| d.active_encoding())
    }

    pub fn progress_percent(&self) -> f32 {
        self.doc
            .as_ref()
            .map(|d| d.progress_ratio(self.current_byte_offset) * 100.0)
            .unwrap_or(0.0)
    }

    /// Loads a container (local text folder or text archive) at `start_index` and seeks lazily
    /// to `restore_byte_offset` without loading the entire file into memory.
    pub fn set_container(
        &mut self,
        container: Arc<dyn ImageContainer>,
        start_index: usize,
        restore_byte_offset: u64,
        encoding_pref: TextEncodingPreference,
    ) {
        let clamped = start_index.min(container.len().saturating_sub(1));
        self.container = Some(container);
        self.current_index = clamped;
        self.open_current_chapter(restore_byte_offset, encoding_pref);
    }

    /// Opens chapter `index` lazily at `byte_offset`.
    pub fn go_to_chapter(
        &mut self,
        index: usize,
        byte_offset: u64,
        encoding_pref: TextEncodingPreference,
    ) -> bool {
        let Some(ref container) = self.container else {
            return false;
        };
        if index >= container.len() {
            return false;
        }
        self.current_index = index;
        self.open_current_chapter(byte_offset, encoding_pref);
        true
    }

    pub fn next_chapter(&mut self, encoding_pref: TextEncodingPreference) -> bool {
        let Some(ref container) = self.container else {
            return false;
        };
        if self.current_index + 1 < container.len() {
            self.current_index += 1;
            self.open_current_chapter(0, encoding_pref);
            true
        } else {
            false
        }
    }

    pub fn prev_chapter(&mut self, encoding_pref: TextEncodingPreference) -> bool {
        if self.current_index > 0 {
            self.current_index -= 1;
            self.open_current_chapter(0, encoding_pref);
            true
        } else {
            false
        }
    }

    fn open_current_chapter(&mut self, byte_offset: u64, encoding_pref: TextEncodingPreference) {
        self.doc = None;
        self.load_error = None;
        self.window_chunks.clear();
        self.page_history.clear();
        self.next_page_cursor = None;
        self.current_row_offset = 0;
        self.scroll_px = 0.0;
        self.pending_scroll_delta = 0.0;

        let Some(ref container) = self.container else {
            return;
        };
        let Some(entry) = container.entries().get(self.current_index) else {
            self.load_error = Some("Chapter index out of bounds".to_string());
            return;
        };

        // Local disk TXT files open via `TextSource::from_file` (true O(1) lazy seek, never reads
        // full file into RAM!). Archive entries read bounded bytes and still decode lazily in 64 KiB chunks.
        let source_res = match container.kind() {
            ContainerKind::Folder => TextSource::from_file(&entry.path).map_err(|e| e.to_string()),
            ContainerKind::Archive => container
                .read_bytes(self.current_index)
                .map(|b| TextSource::from_bytes(b.as_ref().to_vec()))
                .map_err(|e| e.to_string()),
        };

        let source = match source_res {
            Ok(s) => s,
            Err(err) => {
                self.load_error = Some(err);
                return;
            }
        };

        match LazyTextDocument::open(source, encoding_pref) {
            Ok(doc) => {
                self.doc = Some(doc);
                self.seek_to_byte(byte_offset);
            }
            Err(err) => {
                self.load_error = Some(err.to_string());
            }
        }
    }

    /// Lazily seeks to `target_byte`, snapping cleanly to the nearest line start and loading ONLY
    /// the surrounding chunk window.
    pub fn seek_to_byte(&mut self, target_byte: u64) {
        let Some(ref mut doc) = self.doc else {
            return;
        };
        let snapped = doc
            .snap_to_line_start(target_byte)
            .unwrap_or_else(|_| doc.content_start_byte());
        self.current_byte_offset = snapped;
        self.current_row_offset = 0;
        self.next_page_cursor = None;
        self.page_history.clear();
        self.scroll_px = 0.0;
        self.pending_scroll_delta = 0.0;
        self.window_chunks.clear();

        if let Ok(first) = doc.load_chunk_starting_at(snapped) {
            let next_start = first.end_byte;
            self.window_chunks.push(first);
            if next_start < doc.total_bytes()
                && let Ok(second) = doc.load_chunk_starting_at(next_start)
                && !second.lines.is_empty()
            {
                self.window_chunks.push(second);
            }
        }
    }

    /// Re-decodes the currently visible window after changing encoding preference.
    pub fn apply_encoding_preference(&mut self, pref: TextEncodingPreference) {
        let cur = self.current_byte_offset;
        if let Some(ref mut doc) = self.doc {
            let _ = doc.set_encoding_preference(pref);
        }
        self.seek_to_byte(cur);
    }

    /// Advances forward by one page (Paged mode) or ~85% viewport height (Continuous Scroll).
    /// Returns `true` if chapter or reading position changed.
    pub fn page_forward(&mut self, cfg: &TextViewerConfig) -> bool {
        match cfg.reading_mode {
            TextReadingMode::Paged => {
                let total = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);
                if let Some(next) = self.next_page_cursor
                    && (next.byte_offset < total
                        || (next.byte_offset == total && next.row_offset > 0))
                {
                    self.page_history.push(PageCursor {
                        byte_offset: self.current_byte_offset,
                        row_offset: self.current_row_offset,
                    });
                    if self.page_history.len() > 256 {
                        self.page_history.remove(0);
                    }
                    self.current_byte_offset = next.byte_offset;
                    self.current_row_offset = next.row_offset;
                    self.ensure_window_covers(self.current_byte_offset);
                    return true;
                }
                // Reached end of chapter -> auto-advance to next chapter!
                self.next_chapter(cfg.encoding)
            }
            TextReadingMode::ContinuousScroll => {
                self.pending_scroll_delta += (self.last_content_height * 0.85).max(160.0);
                true
            }
        }
    }

    /// Steps backward by one page (Paged mode) or ~85% viewport height (Continuous Scroll).
    pub fn page_backward(&mut self, cfg: &TextViewerConfig) -> bool {
        match cfg.reading_mode {
            TextReadingMode::Paged => {
                if let Some(prev) = self.page_history.pop() {
                    self.current_byte_offset = prev.byte_offset;
                    self.current_row_offset = prev.row_offset;
                    self.ensure_window_covers(self.current_byte_offset);
                    return true;
                }
                let start_min = self
                    .doc
                    .as_ref()
                    .map(|d| d.content_start_byte())
                    .unwrap_or(0);
                if self.current_byte_offset > start_min {
                    // Mid-file restore without page_history: step back ~3 KiB to a clean line start
                    let back_target = self.current_byte_offset.saturating_sub(3072).max(start_min);
                    if let Some(ref doc) = self.doc {
                        let snapped = doc.snap_to_line_start(back_target).unwrap_or(start_min);
                        self.current_byte_offset = if snapped == self.current_byte_offset {
                            start_min
                        } else {
                            snapped
                        };
                        self.current_row_offset = 0;
                        self.ensure_window_covers(self.current_byte_offset);
                        return true;
                    }
                }
                // At start of chapter -> open previous chapter
                self.prev_chapter(cfg.encoding)
            }
            TextReadingMode::ContinuousScroll => {
                self.pending_scroll_delta -= (self.last_content_height * 0.85).max(160.0);
                true
            }
        }
    }

    pub fn scroll_by_pixels(&mut self, delta_y: f32, cfg: &TextViewerConfig) -> bool {
        match cfg.reading_mode {
            TextReadingMode::ContinuousScroll => {
                self.pending_scroll_delta += delta_y;
                true
            }
            TextReadingMode::Paged => {
                if delta_y > 0.0 {
                    self.page_forward(cfg)
                } else if delta_y < 0.0 {
                    self.page_backward(cfg)
                } else {
                    false
                }
            }
        }
    }

    fn ensure_window_covers(&mut self, byte_offset: u64) {
        let already_covered = self
            .window_chunks
            .first()
            .zip(self.window_chunks.last())
            .is_some_and(|(first, last)| {
                byte_offset >= first.start_byte && byte_offset < last.end_byte
            });
        if already_covered {
            // Ensure at least one lookahead chunk when near the end of the current window
            let last_end = self.window_chunks.last().map(|c| c.end_byte).unwrap_or(0);
            let total = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);
            if last_end < total
                && last_end.saturating_sub(byte_offset) < 16 * 1024
                && let Some(ref mut doc) = self.doc
                && let Ok(next_chunk) = doc.load_chunk_starting_at(last_end)
                && !next_chunk.lines.is_empty()
            {
                self.window_chunks.push(next_chunk);
                while self.window_chunks.len() > MAX_WINDOW_CHUNKS {
                    self.window_chunks.remove(0);
                }
            }
            return;
        }

        self.window_chunks.clear();
        if let Some(ref mut doc) = self.doc
            && let Ok(first) = doc.load_chunk_starting_at(byte_offset)
        {
            let next_start = first.end_byte;
            self.window_chunks.push(first);
            if next_start < doc.total_bytes()
                && let Ok(second) = doc.load_chunk_starting_at(next_start)
                && !second.lines.is_empty()
            {
                self.window_chunks.push(second);
            }
        }
    }

    /// Renders the complete Text Viewer (top HUD, reading canvas, bottom progress bar,
    /// and optional typography settings popover).
    pub fn show(
        &mut self,
        root_ui: &mut egui::Ui,
        cfg: &mut TextViewerConfig,
    ) -> Vec<TextViewerAction> {
        let mut actions = Vec::new();
        let pal = palette_for(cfg.theme);

        // Top Reader Bar (hidden in distraction-free mode)
        if !self.ui_hidden {
            self.show_top_bar(root_ui, cfg, &pal, &mut actions);
            self.show_bottom_bar(root_ui, cfg, &pal, &mut actions);
        }

        // Main Reading Canvas
        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.bg).inner_margin(Margin::ZERO))
            .show(root_ui, |ui| {
                let full_rect = ui.max_rect();
                if let Some(ref err) = self.load_error {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(format!("텍스트를 열 수 없습니다: {err}"))
                                .size(15.0)
                                .color(Color32::from_rgb(240, 120, 120)),
                        );
                    });
                    return;
                }

                if self.doc.is_none() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("열려 있는 텍스트 파일이 없습니다.")
                                .size(15.0)
                                .color(pal.muted),
                        );
                    });
                    return;
                }

                // Compute centered reading column using horizontal/vertical margins & max column width
                let avail_w = (full_rect.width() - cfg.margin_horizontal * 2.0).max(200.0);
                let col_w = avail_w.min(cfg.max_column_width).max(200.0);
                let left_x = full_rect.center().x - col_w * 0.5;
                let top_y = full_rect.min.y + cfg.margin_vertical;
                let col_h = (full_rect.height() - cfg.margin_vertical * 2.0).max(120.0);
                let content_rect = Rect::from_min_size(Pos2::new(left_x, top_y), Vec2::new(col_w, col_h));
                self.last_content_height = col_h;

                match cfg.reading_mode {
                    TextReadingMode::Paged => {
                        self.render_paged_canvas(ui, full_rect, content_rect, cfg, &pal, &mut actions);
                    }
                    TextReadingMode::ContinuousScroll => {
                        self.render_scroll_canvas(ui, full_rect, content_rect, cfg, &pal, &mut actions);
                    }
                }
            });

        // Floating Typography & Reading Settings Popover (`T`)
        if self.show_settings {
            self.show_settings_popover(root_ui.ctx(), cfg, &pal, &mut actions);
        }

        actions
    }

    fn show_top_bar(
        &mut self,
        root_ui: &mut egui::Ui,
        cfg: &mut TextViewerConfig,
        pal: &ThemePalette,
        actions: &mut Vec<TextViewerAction>,
    ) {
        let total_chapters = self.container.as_ref().map(|c| c.len()).unwrap_or(0);
        let chapter_name = self
            .current_entry_name()
            .unwrap_or("Text")
            .to_string();
        let container_name = self
            .container
            .as_ref()
            .map(|c| c.display_name())
            .unwrap_or_default();
        let is_archive = self
            .container
            .as_ref()
            .is_some_and(|c| c.kind() == ContainerKind::Archive);
        let enc_label = self
            .active_encoding()
            .map(|e| {
                if cfg.encoding == TextEncodingPreference::Auto {
                    format!("Auto · {}", e.label())
                } else {
                    e.label().to_string()
                }
            })
            .unwrap_or_else(|| cfg.encoding.label().to_string());

        egui::Panel::top("hv_text_top_bar")
            .default_size(40.0)
            .min_size(40.0)
            .max_size(40.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(pal.bar_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if ui
                        .button(RichText::new("← Browser").size(12.0))
                        .on_hover_text("파일 브라우저로 돌아가기 (F)")
                        .clicked()
                    {
                        actions.push(TextViewerAction::OpenBrowser);
                    }

                    ui.separator();

                    let prefix = if is_archive {
                        format!("[ARC] {container_name}  ›  ")
                    } else {
                        String::new()
                    };
                    let title = if total_chapters > 1 {
                        format!(
                            "{prefix}[{}/{}] {chapter_name}",
                            self.current_index + 1,
                            total_chapters
                        )
                    } else {
                        format!("{prefix}{chapter_name}")
                    };
                    ui.label(
                        RichText::new(title)
                            .size(13.0)
                            .strong()
                            .color(pal.text),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let settings_label = if self.show_settings {
                            "⚙ 설정 닫기"
                        } else {
                            "⚙ 글꼴·설정"
                        };
                        if ui
                            .selectable_label(
                                self.show_settings,
                                RichText::new(settings_label).size(12.0),
                            )
                            .on_hover_text("글꼴, 자간, 행간, 여백, 인코딩 설정 (T)")
                            .clicked()
                        {
                            self.show_settings = !self.show_settings;
                        }

                        if ui
                            .button(RichText::new("★ 북마크").size(12.0))
                            .on_hover_text("현재 위치 북마크 추가 (B) / 목록 (F3)")
                            .clicked()
                        {
                            actions.push(TextViewerAction::AddBookmark);
                        }

                        if total_chapters > 1
                            && ui
                                .button(RichText::new("☰ 회차 목록").size(12.0))
                                .on_hover_text("회차 목록 열기 (L)")
                                .clicked()
                        {
                            actions.push(TextViewerAction::OpenChapterList);
                        }

                        if self.counterpart_image_count > 0
                            && ui
                                .button(
                                    RichText::new(format!(
                                        "🖼 이미지 ({})",
                                        self.counterpart_image_count
                                    ))
                                    .size(12.0),
                                )
                                .on_hover_text("압축파일 내 이미지/표지 보기로 전환 (V)")
                                .clicked()
                        {
                            actions.push(TextViewerAction::SwitchToImageViewer);
                        }

                        // 1-click toggle between Paged and Continuous Scroll mode
                        let mode_btn = match cfg.reading_mode {
                            TextReadingMode::Paged => "📄 페이지 넘김",
                            TextReadingMode::ContinuousScroll => "📜 연속 스크롤",
                        };
                        if ui
                            .button(RichText::new(mode_btn).size(12.0))
                            .on_hover_text("읽기 방식 전환: 페이지 넘김 ↔ 연속 스크롤 (M)")
                            .clicked()
                        {
                            cfg.reading_mode = match cfg.reading_mode {
                                TextReadingMode::Paged => TextReadingMode::ContinuousScroll,
                                TextReadingMode::ContinuousScroll => TextReadingMode::Paged,
                            };
                            self.seek_to_byte(self.current_byte_offset);
                            actions.push(TextViewerAction::ConfigChanged);
                            actions.push(TextViewerAction::Toast(format!(
                                "읽기 방식: {}",
                                cfg.reading_mode.label_ko()
                            )));
                        }

                        // Encoding pill (clickable -> opens settings)
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(enc_label)
                                        .size(11.5)
                                        .color(pal.accent),
                                )
                                .fill(Color32::TRANSPARENT),
                            )
                            .on_hover_text("인코딩 변경 (클릭하여 설정 열기)")
                            .clicked()
                        {
                            self.show_settings = true;
                        }
                    });
                });
            });
    }

    fn show_bottom_bar(
        &mut self,
        root_ui: &mut egui::Ui,
        cfg: &TextViewerConfig,
        pal: &ThemePalette,
        actions: &mut Vec<TextViewerAction>,
    ) {
        let total_chapters = self.container.as_ref().map(|c| c.len()).unwrap_or(0);
        let total_bytes = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);
        let start_min = self
            .doc
            .as_ref()
            .map(|d| d.content_start_byte())
            .unwrap_or(0);
        let progress = self.progress_percent();
        let cached_chunks = self.doc.as_ref().map(|d| d.cached_chunk_count()).unwrap_or(0);

        egui::Panel::bottom("hv_text_bottom_bar")
            .default_size(40.0)
            .min_size(40.0)
            .max_size(40.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(pal.bar_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .inner_margin(Margin::symmetric(14, 6)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if total_chapters > 1 {
                        let has_prev = self.current_index > 0;
                        let has_next = self.current_index + 1 < total_chapters;
                        if ui
                            .add_enabled(has_prev, egui::Button::new(RichText::new("◀ 이전화").size(12.0)))
                            .on_hover_text("이전 회차 ([)")
                            .clicked()
                            && self.prev_chapter(cfg.encoding)
                        {
                            actions.push(TextViewerAction::PositionChanged);
                        }
                        if ui
                            .add_enabled(has_next, egui::Button::new(RichText::new("다음화 ▶").size(12.0)))
                            .on_hover_text("다음 회차 (])")
                            .clicked()
                            && self.next_chapter(cfg.encoding)
                        {
                            actions.push(TextViewerAction::PositionChanged);
                        }
                        ui.separator();
                    }

                    // Lazy byte-position scrubber (jumps instantly anywhere in a 100 MiB TXT!)
                    let mut ratio = self
                        .doc
                        .as_ref()
                        .map(|d| d.progress_ratio(self.current_byte_offset))
                        .unwrap_or(0.0);
                    let slider_w = (ui.available_width() - 260.0).clamp(120.0, 560.0);
                    let slider = ui.add_sized(
                        [slider_w, 18.0],
                        egui::Slider::new(&mut ratio, 0.0..=1.0)
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    if slider.changed() && total_bytes > start_min {
                        let span = total_bytes.saturating_sub(start_min);
                        let target = start_min + ((span as f64) * (ratio as f64)).round() as u64;
                        self.seek_to_byte(target);
                        actions.push(TextViewerAction::PositionChanged);
                    }

                    ui.label(
                        RichText::new(format!("{progress:5.1}%"))
                            .size(12.0)
                            .strong()
                            .color(pal.accent),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let size_str = format_bytes(total_bytes);
                        ui.label(
                            RichText::new(format!(
                                "{size_str} · 청크 {cached_chunks} · T: 설정 · M: 모드 · H: UI숨김"
                            ))
                            .size(11.0)
                            .color(pal.muted),
                        );
                    });
                });
            });
    }

    fn render_paged_canvas(
        &mut self,
        ui: &mut egui::Ui,
        full_rect: Rect,
        content_rect: Rect,
        cfg: &TextViewerConfig,
        pal: &ThemePalette,
        actions: &mut Vec<TextViewerAction>,
    ) {
        self.ensure_window_covers(self.current_byte_offset);

        let line_px = (cfg.font_size * cfg.line_height_multiplier).max(cfg.font_size + 2.0);
        let blank_line_px = line_px * 0.65;
        let font_id = FontId::new(cfg.font_size, egui_font_family_for(cfg.font_family));

        // Handle clicks on left/center/right zones of the reading canvas
        let resp = ui.interact(
            full_rect,
            egui::Id::unique("hv_text_paged_canvas"),
            Sense::click(),
        );
        if resp.clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let rel_x = (pos.x - full_rect.min.x) / full_rect.width().max(1.0);
            if rel_x < 0.28 {
                if self.page_backward(cfg) {
                    actions.push(TextViewerAction::PositionChanged);
                }
            } else if rel_x > 0.72 {
                if self.page_forward(cfg) {
                    actions.push(TextViewerAction::PositionChanged);
                }
            } else {
                self.ui_hidden = !self.ui_hidden;
            }
        }

        // Collect all lines across the active lazy window starting at `current_byte_offset`
        let mut cursor_y = content_rect.min.y;
        let max_y = content_rect.max.y;
        let painter = ui.painter_at(content_rect);
        let mut next_cursor: Option<PageCursor> = None;
        let mut rendered_any = false;
        let mut reached_doc_end = true;

        let total_bytes = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);

        'chunks: for chunk in &self.window_chunks {
            if chunk.end_byte <= self.current_byte_offset {
                continue;
            }
            for line in &chunk.lines {
                if line.end_byte <= self.current_byte_offset {
                    continue;
                }
                let start_row = if line.start_byte == self.current_byte_offset {
                    self.current_row_offset
                } else {
                    0
                };

                if line.text.trim().is_empty() {
                    if rendered_any {
                        if cursor_y + blank_line_px > max_y {
                            next_cursor = Some(PageCursor {
                                byte_offset: line.end_byte,
                                row_offset: 0,
                            });
                            reached_doc_end = false;
                            break 'chunks;
                        }
                        cursor_y += blank_line_px;
                    }
                    continue;
                }

                let galley = layout_line(
                    ui,
                    &line.text,
                    &font_id,
                    pal.text,
                    cfg.letter_spacing,
                    line_px,
                    content_rect.width(),
                );

                let total_rows = galley.rows.len();
                if start_row >= total_rows {
                    continue;
                }

                // Check how many visual wrapped rows of this paragraph fit on the current page
                let mut rows_that_fit = 0usize;
                let mut used_h = 0.0f32;
                for r_idx in start_row..total_rows {
                    let row_h = galley.rows[r_idx].rect().height().max(line_px);
                    if cursor_y + used_h + row_h > max_y && (rendered_any || rows_that_fit > 0) {
                        break;
                    }
                    used_h += row_h;
                    rows_that_fit += 1;
                }

                if rows_that_fit == 0 {
                    // Paragraph starts on the next page
                    next_cursor = Some(PageCursor {
                        byte_offset: line.start_byte,
                        row_offset: start_row,
                    });
                    reached_doc_end = false;
                    break 'chunks;
                }

                // Render ONLY the fitting rows (`start_row..start_row + rows_that_fit`) using a clip rect
                let first_row_top = galley.rows[start_row].rect().min.y;
                let last_row_bot = galley.rows[start_row + rows_that_fit - 1].rect().max.y;
                let clip_h = (last_row_bot - first_row_top).max(used_h);
                let row_clip = Rect::from_min_size(
                    Pos2::new(content_rect.min.x, cursor_y),
                    Vec2::new(content_rect.width(), clip_h + 2.0),
                )
                .intersect(content_rect);
                let row_painter = painter.with_clip_rect(row_clip);
                row_painter.galley(
                    Pos2::new(content_rect.min.x, cursor_y - first_row_top),
                    galley,
                    pal.text,
                );

                cursor_y += clip_h;
                rendered_any = true;

                if start_row + rows_that_fit < total_rows {
                    // Mid-paragraph clean break right between wrapped lines!
                    next_cursor = Some(PageCursor {
                        byte_offset: line.start_byte,
                        row_offset: start_row + rows_that_fit,
                    });
                    reached_doc_end = false;
                    break 'chunks;
                }
            }
        }

        if reached_doc_end {
            let last_window_end = self.window_chunks.last().map(|c| c.end_byte).unwrap_or(total_bytes);
            if last_window_end < total_bytes {
                next_cursor = Some(PageCursor {
                    byte_offset: last_window_end,
                    row_offset: 0,
                });
            } else {
                next_cursor = Some(PageCursor {
                    byte_offset: total_bytes,
                    row_offset: 0,
                });
            }
        }
        self.next_page_cursor = next_cursor;

        // Subtle footer hint at the end of a chapter
        if self
            .next_page_cursor
            .is_some_and(|c| c.byte_offset >= total_bytes && c.row_offset == 0)
            && self
                .container
                .as_ref()
                .is_some_and(|c| self.current_index + 1 < c.len())
        {
            let hint_pos = Pos2::new(content_rect.center().x, content_rect.max.y - 4.0);
            painter.text(
                hint_pos,
                Align2::CENTER_BOTTOM,
                "— 회차 끝 · Space / → 키로 다음 화 이동 —",
                FontId::proportional(11.5),
                pal.muted,
            );
        }
    }

    fn render_scroll_canvas(
        &mut self,
        ui: &mut egui::Ui,
        full_rect: Rect,
        content_rect: Rect,
        cfg: &TextViewerConfig,
        pal: &ThemePalette,
        actions: &mut Vec<TextViewerAction>,
    ) {
        if self.window_chunks.is_empty() {
            self.ensure_window_covers(self.current_byte_offset);
        }

        // Apply pending keyboard/wheel scroll delta
        if self.pending_scroll_delta.abs() > 0.01 {
            self.scroll_px += self.pending_scroll_delta;
            self.pending_scroll_delta = 0.0;
        }

        // Support click-drag scrolling inside the text canvas
        let resp = ui.interact(
            full_rect,
            egui::Id::unique("hv_text_scroll_canvas"),
            Sense::click_and_drag(),
        );
        if resp.dragged() {
            self.scroll_px -= resp.drag_delta().y;
        }

        let line_px = (cfg.font_size * cfg.line_height_multiplier).max(cfg.font_size + 2.0);
        let blank_line_px = line_px * 0.65;
        let font_id = FontId::new(cfg.font_size, egui_font_family_for(cfg.font_family));
        let col_w = content_rect.width();

        let content_start_min = self
            .doc
            .as_ref()
            .map(|d| d.content_start_byte())
            .unwrap_or(0);
        let total_bytes = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);

        // Stitch previous lazy chunk if scrolling near the top of the current sliding window
        if self.scroll_px < content_rect.height() * 0.6
            && let Some(first_start) = self.window_chunks.first().map(|c| c.start_byte)
            && first_start > content_start_min
            && let Some(ref mut doc) = self.doc
            && let Ok(Some(prev_chunk)) = doc.load_chunk_ending_at(first_start)
            && !prev_chunk.lines.is_empty()
        {
            let added_h = measure_chunk_height(
                ui,
                &prev_chunk.lines,
                &font_id,
                pal.text,
                cfg.letter_spacing,
                line_px,
                blank_line_px,
                col_w,
            );
            self.window_chunks.insert(0, prev_chunk);
            self.scroll_px += added_h;
            while self.window_chunks.len() > MAX_WINDOW_CHUNKS {
                self.window_chunks.pop();
            }
        }

        // Measure total window height and find exact visible lines while painting ONLY visible rows
        let painter = ui.painter_at(content_rect);
        let view_h = content_rect.height();

        let mut first_chunk_h = 0.0f32;
        let mut top_visible_byte: Option<u64> = None;

        // First pass: measure per-chunk heights and render lines that intersect `[scroll_px, scroll_px + view_h]`
        let scroll_clamped_min = 0.0f32;
        if self.scroll_px < scroll_clamped_min {
            self.scroll_px = scroll_clamped_min;
        }

        let mut y_in_window = 0.0f32;
        for (c_idx, chunk) in self.window_chunks.iter().enumerate() {
            let chunk_start_y = y_in_window;
            for line in &chunk.lines {
                let (item_h, galley_opt) = if line.text.trim().is_empty() {
                    (blank_line_px, None)
                } else {
                    let g = layout_line(
                        ui,
                        &line.text,
                        &font_id,
                        pal.text,
                        cfg.letter_spacing,
                        line_px,
                        col_w,
                    );
                    let h = g.size().y.max(line_px);
                    (h, Some(g))
                };

                let line_top = y_in_window;
                let line_bot = y_in_window + item_h;
                if top_visible_byte.is_none() && line_bot > self.scroll_px {
                    top_visible_byte = Some(line.start_byte);
                }

                if line_bot >= self.scroll_px && line_top <= self.scroll_px + view_h
                    && let Some(galley) = galley_opt
                {
                    let screen_y = content_rect.min.y + (line_top - self.scroll_px);
                    painter.galley(Pos2::new(content_rect.min.x, screen_y), galley, pal.text);
                }

                y_in_window = line_bot;
            }
            if c_idx == 0 {
                first_chunk_h = y_in_window - chunk_start_y;
            }
        }
        let total_window_h = y_in_window;

        // Clamp scroll_px when at the actual end of the document
        let at_eof = self
            .window_chunks
            .last()
            .is_some_and(|c| c.end_byte >= total_bytes);
        let max_scroll = (total_window_h - view_h + 64.0).max(0.0);
        if at_eof && self.scroll_px > max_scroll {
            self.scroll_px = max_scroll;
        }

        // Stitch next lazy chunk if scrolling near the bottom of the current sliding window
        if !at_eof
            && self.scroll_px + view_h * 1.6 > total_window_h
            && let Some(last_end) = self.window_chunks.last().map(|c| c.end_byte)
            && last_end < total_bytes
            && let Some(ref mut doc) = self.doc
            && let Ok(next_chunk) = doc.load_chunk_starting_at(last_end)
            && !next_chunk.lines.is_empty()
        {
            self.window_chunks.push(next_chunk);
            if self.window_chunks.len() > MAX_WINDOW_CHUNKS {
                self.window_chunks.remove(0);
                self.scroll_px = (self.scroll_px - first_chunk_h).max(0.0);
            }
            ui.ctx().request_repaint();
        }

        // Update pinpoint byte offset for progress bar & automatic last-position saving
        if let Some(byte) = top_visible_byte
            && byte != self.current_byte_offset
        {
            self.current_byte_offset = byte;
            actions.push(TextViewerAction::PositionChanged);
        }

        // End-of-chapter "Next Chapter" button when scrolled to EOF
        if at_eof
            && self.scroll_px + view_h >= total_window_h - 4.0
            && self
                .container
                .as_ref()
                .is_some_and(|c| self.current_index + 1 < c.len())
        {
            let next_name = self
                .container
                .as_ref()
                .and_then(|c| c.entries().get(self.current_index + 1))
                .map(|e| e.name.clone())
                .unwrap_or_default();
            let btn_rect = Rect::from_center_size(
                Pos2::new(content_rect.center().x, content_rect.max.y - 20.0),
                Vec2::new(260.0, 32.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(btn_rect));
            child.centered_and_justified(|ui| {
                if ui
                    .button(RichText::new(format!("다음 화 보기 ▶ ({next_name})")).size(12.5))
                    .clicked()
                    && self.next_chapter(cfg.encoding)
                {
                    actions.push(TextViewerAction::PositionChanged);
                }
            });
        }
    }

    fn show_settings_popover(
        &mut self,
        ctx: &egui::Context,
        cfg: &mut TextViewerConfig,
        pal: &ThemePalette,
        actions: &mut Vec<TextViewerAction>,
    ) {
        let mut changed = false;
        let mut encoding_changed = false;

        egui::Area::new(egui::Id::unique("hv_text_settings_popover"))
            .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 48.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 26, 33, 250))
                    .stroke(Stroke::new(1.2, Color32::from_rgb(76, 82, 102)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(336.0);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("텍스트 뷰어 설정")
                                    .size(14.5)
                                    .strong()
                                    .color(pal.accent),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("✕").clicked() {
                                    self.show_settings = false;
                                }
                            });
                        });

                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // 1. Reading Mode
                        ui.label(RichText::new("읽기 방식").size(12.0).strong());
                        ui.horizontal(|ui| {
                            for mode in [TextReadingMode::Paged, TextReadingMode::ContinuousScroll] {
                                if ui
                                    .selectable_label(cfg.reading_mode == mode, mode.label_ko())
                                    .clicked()
                                    && cfg.reading_mode != mode
                                {
                                    cfg.reading_mode = mode;
                                    self.seek_to_byte(self.current_byte_offset);
                                    changed = true;
                                }
                            }
                        });

                        ui.add_space(6.0);

                        // 2. Theme
                        ui.label(RichText::new("테마").size(12.0).strong());
                        ui.horizontal(|ui| {
                            for theme in [
                                TextTheme::Dark,
                                TextTheme::Sepia,
                                TextTheme::Light,
                                TextTheme::OledBlack,
                            ] {
                                if ui
                                    .selectable_label(cfg.theme == theme, theme.label())
                                    .clicked()
                                    && cfg.theme != theme
                                {
                                    cfg.theme = theme;
                                    changed = true;
                                }
                            }
                        });

                        ui.add_space(6.0);

                        // 3. Font Family
                        ui.label(RichText::new("글꼴").size(12.0).strong());
                        ui.horizontal_wrapped(|ui| {
                            for fam in [
                                TextFontFamily::SansSerif,
                                TextFontFamily::Serif,
                                TextFontFamily::Monospace,
                            ] {
                                if ui
                                    .selectable_label(cfg.font_family == fam, fam.label())
                                    .clicked()
                                    && cfg.font_family != fam
                                {
                                    cfg.font_family = fam;
                                    changed = true;
                                }
                            }
                        });

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // 4. Typography Sliders (Font size, Letter spacing, Line height, Margins)
                        egui::Grid::new("hv_text_typo_grid")
                            .num_columns(2)
                            .spacing([10.0, 7.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("글자 크기").size(12.0));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut cfg.font_size, 12.0..=36.0)
                                            .step_by(1.0)
                                            .suffix(" pt"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label(RichText::new("자간").size(12.0));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut cfg.letter_spacing, -1.0..=8.0)
                                            .step_by(0.2)
                                            .suffix(" px"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label(RichText::new("행간").size(12.0));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut cfg.line_height_multiplier, 1.1..=2.8)
                                            .step_by(0.05)
                                            .suffix("×"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label(RichText::new("좌우 여백").size(12.0));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut cfg.margin_horizontal, 16.0..=320.0)
                                            .step_by(4.0)
                                            .suffix(" px"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label(RichText::new("상하 여백").size(12.0));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut cfg.margin_vertical, 12.0..=160.0)
                                            .step_by(4.0)
                                            .suffix(" px"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.end_row();

                                ui.label(RichText::new("본문 폭").size(12.0));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut cfg.max_column_width, 420.0..=1600.0)
                                            .step_by(20.0)
                                            .suffix(" px"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                ui.end_row();
                            });

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // 5. Encoding Override
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("인코딩").size(12.0).strong());
                            if let Some(det) = self.doc.as_ref().map(|d| d.detected_encoding()) {
                                ui.label(
                                    RichText::new(format!("(자동 감지: {})", det.label()))
                                        .size(11.0)
                                        .color(Color32::from_rgb(156, 164, 182)),
                                );
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            for enc in [
                                TextEncodingPreference::Auto,
                                TextEncodingPreference::Utf8,
                                TextEncodingPreference::Cp949,
                                TextEncodingPreference::EucKr,
                                TextEncodingPreference::Utf16Le,
                                TextEncodingPreference::Utf16Be,
                            ] {
                                if ui
                                    .selectable_label(cfg.encoding == enc, enc.label())
                                    .clicked()
                                    && cfg.encoding != enc
                                {
                                    cfg.encoding = enc;
                                    encoding_changed = true;
                                    changed = true;
                                }
                            }
                        });

                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("기본값 복원").clicked() {
                                *cfg = TextViewerConfig::default();
                                encoding_changed = true;
                                changed = true;
                            }
                        });
                    });
            });

        if encoding_changed {
            self.apply_encoding_preference(cfg.encoding);
        }
        if changed {
            actions.push(TextViewerAction::ConfigChanged);
        }
    }
}

fn layout_line(
    ui: &egui::Ui,
    text: &str,
    font_id: &FontId,
    color: Color32,
    extra_letter_spacing: f32,
    line_height: f32,
    wrap_width: f32,
) -> Arc<egui::Galley> {
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap_width;
    let format = TextFormat {
        font_id: font_id.clone(),
        extra_letter_spacing,
        line_height: Some(line_height),
        color,
        ..Default::default()
    };
    job.append(text, 0.0, format);
    ui.fonts_mut(|f| f.layout_job(job))
}

#[allow(clippy::too_many_arguments)]
fn measure_chunk_height(
    ui: &egui::Ui,
    lines: &[TextLine],
    font_id: &FontId,
    color: Color32,
    extra_letter_spacing: f32,
    line_px: f32,
    blank_line_px: f32,
    wrap_width: f32,
) -> f32 {
    let mut total = 0.0f32;
    for line in lines {
        if line.text.trim().is_empty() {
            total += blank_line_px;
        } else {
            let g = layout_line(
                ui,
                &line.text,
                font_id,
                color,
                extra_letter_spacing,
                line_px,
                wrap_width,
            );
            total += g.size().y.max(line_px);
        }
    }
    total
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
