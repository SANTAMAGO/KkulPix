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
    ArchiveFilenameEncoding, CjkFontPreference, ContainerKind, TextEncodingPreference,
    TextFontFamily, TextReadingMode, TextTheme, TextViewerConfig,
};
use hv_text::{DetectedEncoding, LazyTextDocument, TextChunk, TextLine, TextSource};
use hv_vfs::ImageContainer;
use std::sync::Arc;

/// Maximum consecutive lazy chunks retained in the active continuous-scroll sliding window (~192 KiB).
const MAX_WINDOW_CHUNKS: usize = 3;

/// Pinpoint reading cursor inside a chapter, preserving mid-paragraph position even for
/// single-paragraph newline-less chapters spanning multiple viewport pages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextPosition {
    pub byte_offset: u64,
    pub row_offset: usize,
    pub char_offset: usize,
}

impl TextPosition {
    pub fn is_nonzero(self) -> bool {
        self.byte_offset > 0 || self.row_offset > 0 || self.char_offset > 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageCursor {
    byte_offset: u64,
    row_offset: usize,
    char_offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextPageState {
    /// Layout not yet computed or invalidated after file shrink/replace/resize; must recompute before deciding EOF.
    NeedsLayout,
    /// Concrete next page cursor within the current chapter.
    Cursor(PageCursor),
    /// Confirmed at the actual end of the current chapter.
    AtEof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PagedLayoutSignature {
    width_tenths: i32,
    height_tenths: i32,
    font_family: TextFontFamily,
    font_size_tenths: i32,
    letter_spacing_tenths: i32,
    line_height_hundredths: i32,
}

impl PagedLayoutSignature {
    fn from_rect_and_cfg(rect: Rect, cfg: &TextViewerConfig) -> Self {
        Self {
            width_tenths: (rect.width() * 10.0).round() as i32,
            height_tenths: (rect.height() * 10.0).round() as i32,
            font_family: cfg.font_family,
            font_size_tenths: (cfg.font_size * 10.0).round() as i32,
            letter_spacing_tenths: (cfg.letter_spacing * 10.0).round() as i32,
            line_height_hundredths: (cfg.line_height_multiplier * 100.0).round() as i32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScrollLayoutSignature {
    width_tenths: i32,
    font_family: TextFontFamily,
    font_size_tenths: i32,
    letter_spacing_tenths: i32,
    line_height_hundredths: i32,
}

impl ScrollLayoutSignature {
    fn from_width_and_cfg(width: f32, cfg: &TextViewerConfig) -> Self {
        Self {
            width_tenths: (width * 10.0).round() as i32,
            font_family: cfg.font_family,
            font_size_tenths: (cfg.font_size * 10.0).round() as i32,
            letter_spacing_tenths: (cfg.letter_spacing * 10.0).round() as i32,
            line_height_hundredths: (cfg.line_height_multiplier * 100.0).round() as i32,
        }
    }
}

#[derive(Clone)]
struct CachedLayoutEnv {
    ctx: egui::Context,
    content_width: f32,
    content_height: f32,
}

#[derive(Debug, Clone)]
pub enum TextViewerAction {
    OpenBrowser,
    SwitchToImageViewer,
    OpenChapterList,
    AddBookmark,
    ConfigChanged,
    CjkFontPreferenceChanged(CjkFontPreference),
    ArchiveFilenameEncodingChanged(ArchiveFilenameEncoding),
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
    /// Current line wrap-row offset inside `current_byte_offset` (mid-paragraph Paged/Scroll restore).
    pub current_row_offset: usize,
    /// Character offset of the top visible row within the line at `current_byte_offset`.
    pub current_char_offset: usize,
    /// Authoritative character anchor within the current line that remains stable across live
    /// window resizes and font-size adjustments without drifting backward.
    anchor_char_offset: usize,
    /// Deferred character anchor resolved into the exact wrapped row on the next layout pass
    /// (makes restored mid-paragraph positions resilient even if window width or font size changed).
    pending_restore_char_offset: Option<usize>,
    /// Deferred Continuous Scroll offset alignment when restoring a mid-paragraph position.
    pending_scroll_restore: bool,
    /// Number of wrapped rows rendered on the most recent Paged frame (used for backward stepping
    /// after restoring a mid-paragraph position with empty `page_history`).
    last_paged_rows: usize,
    /// Next-page pagination state for Paged mode (distinguishes NeedsLayout from confirmed AtEof).
    next_page_state: NextPageState,
    /// Layout signature of the most recently rendered Paged frame (detects live width/font changes).
    last_layout_sig: Option<PagedLayoutSignature>,
    /// Layout signature of the most recently rendered Continuous Scroll frame (detects live width/font changes).
    last_scroll_layout_sig: Option<ScrollLayoutSignature>,
    /// Cached egui context and content column dimensions for on-demand repagination before next draw.
    cached_layout_env: Option<CachedLayoutEnv>,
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
            current_char_offset: 0,
            anchor_char_offset: 0,
            pending_restore_char_offset: None,
            pending_scroll_restore: false,
            last_paged_rows: 1,
            next_page_state: NextPageState::NeedsLayout,
            last_layout_sig: None,
            last_scroll_layout_sig: None,
            cached_layout_env: None,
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

    pub fn current_position(&self) -> TextPosition {
        TextPosition {
            byte_offset: self.current_byte_offset,
            row_offset: self.current_row_offset,
            char_offset: self.current_char_offset,
        }
    }

    pub fn progress_percent(&self) -> f32 {
        self.doc
            .as_ref()
            .map(|d| d.progress_ratio(self.current_byte_offset) * 100.0)
            .unwrap_or(0.0)
    }

    /// Loads a container (local text folder or text archive) at `start_index` and seeks lazily
    /// to `restore_pos` without loading the entire file into memory.
    pub fn set_container(
        &mut self,
        container: Arc<dyn ImageContainer>,
        start_index: usize,
        restore_pos: TextPosition,
        encoding_pref: TextEncodingPreference,
    ) {
        let clamped = start_index.min(container.len().saturating_sub(1));
        self.container = Some(container);
        self.current_index = clamped;
        self.open_current_chapter(restore_pos, encoding_pref);
    }

    /// Opens chapter `index` lazily at `pos`.
    pub fn go_to_chapter(
        &mut self,
        index: usize,
        pos: TextPosition,
        encoding_pref: TextEncodingPreference,
    ) -> bool {
        let Some(ref container) = self.container else {
            return false;
        };
        if index >= container.len() {
            return false;
        }
        self.current_index = index;
        self.open_current_chapter(pos, encoding_pref);
        true
    }

    pub fn next_chapter(&mut self, encoding_pref: TextEncodingPreference) -> bool {
        let Some(ref container) = self.container else {
            return false;
        };
        if self.current_index + 1 < container.len() {
            self.current_index += 1;
            self.open_current_chapter(TextPosition::default(), encoding_pref);
            true
        } else {
            false
        }
    }

    pub fn prev_chapter(&mut self, encoding_pref: TextEncodingPreference) -> bool {
        if self.current_index > 0 {
            self.current_index -= 1;
            self.open_current_chapter(TextPosition::default(), encoding_pref);
            true
        } else {
            false
        }
    }

    fn open_current_chapter(
        &mut self,
        restore_pos: TextPosition,
        encoding_pref: TextEncodingPreference,
    ) {
        self.doc = None;
        self.load_error = None;
        self.window_chunks.clear();
        self.page_history.clear();
        self.next_page_state = NextPageState::NeedsLayout;
        self.current_byte_offset = 0;
        self.current_row_offset = 0;
        self.current_char_offset = 0;
        self.anchor_char_offset = 0;
        self.pending_restore_char_offset = None;
        self.pending_scroll_restore = false;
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
        // full file into RAM!). Archive entries move ownership of `ImageBytes::Owned` directly
        // into `TextSource` with zero full-buffer copy, while still decoding lazily in 64 KiB chunks.
        let source_res = match container.kind() {
            ContainerKind::Folder => TextSource::from_file(&entry.path).map_err(|e| e.to_string()),
            ContainerKind::Archive => container
                .read_bytes(self.current_index)
                .map(|b| TextSource::from_bytes(b.into_vec()))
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
                self.seek_to_position(restore_pos);
            }
            Err(err) => {
                self.load_error = Some(err.to_string());
            }
        }
    }

    /// Lazily seeks to `target_byte` at row 0, snapping cleanly to the nearest line start and
    /// loading ONLY the surrounding chunk window.
    pub fn seek_to_byte(&mut self, target_byte: u64) {
        self.seek_to_position(TextPosition {
            byte_offset: target_byte,
            row_offset: 0,
            char_offset: 0,
        });
    }

    /// Lazily seeks to `target` (preserving mid-paragraph `row_offset` / `char_offset` when
    /// `target.byte_offset` lands on the same line start).
    pub fn seek_to_position(&mut self, target: TextPosition) {
        let Some(ref mut doc) = self.doc else {
            return;
        };
        let total = doc.refresh_total_bytes();
        let snapped = doc
            .snap_to_line_start(target.byte_offset)
            .unwrap_or_else(|_| doc.content_start_byte());
        self.current_byte_offset = snapped;

        let same_line_anchor = snapped == target.byte_offset && snapped < total;
        if same_line_anchor {
            self.current_row_offset = target.row_offset;
            self.current_char_offset = target.char_offset;
            self.anchor_char_offset = target.char_offset;
            self.pending_restore_char_offset = (target.char_offset > 0).then_some(target.char_offset);
            self.pending_scroll_restore = target.row_offset > 0 || target.char_offset > 0;
        } else {
            self.current_row_offset = 0;
            self.current_char_offset = 0;
            self.anchor_char_offset = 0;
            self.pending_restore_char_offset = None;
            self.pending_scroll_restore = false;
        }

        self.next_page_state = if snapped >= total {
            NextPageState::AtEof
        } else {
            NextPageState::NeedsLayout
        };
        self.page_history.clear();
        self.scroll_px = 0.0;
        self.pending_scroll_delta = 0.0;
        self.window_chunks.clear();

        if let Ok(first) = doc.load_chunk_starting_at(snapped) {
            let next_start = first.end_byte;
            if !first.lines.is_empty() || first.end_byte > first.start_byte {
                self.window_chunks.push(first);
            }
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

    /// Synchronizes active window chunks and cursors when a backing local TXT file is atomically
    /// replaced (temp write + rename) or resized/truncated in place on disk.
    /// Returns `true` when an external file replacement occurred.
    fn sync_doc_changes(&mut self) -> bool {
        let Some(ref mut doc) = self.doc else {
            return false;
        };
        let outcome = doc.refresh_backing();
        let total = outcome.total_bytes;
        let start_min = doc.content_start_byte();

        if outcome.replaced {
            self.window_chunks.clear();
            self.page_history.clear();
            self.scroll_px = 0.0;
            self.pending_scroll_delta = 0.0;
            self.current_row_offset = 0;
            self.current_char_offset = 0;
            self.anchor_char_offset = 0;
            self.pending_restore_char_offset = None;
            self.pending_scroll_restore = false;

            if total <= start_min {
                self.current_byte_offset = total;
                self.next_page_state = NextPageState::AtEof;
                return true;
            }

            let clamped = self.current_byte_offset.clamp(start_min, total);
            let target = if clamped >= total {
                start_min
            } else {
                doc.snap_to_line_start(clamped).unwrap_or(start_min)
            };
            self.current_byte_offset = target;
            self.next_page_state = if target >= total {
                NextPageState::AtEof
            } else {
                NextPageState::NeedsLayout
            };

            if let Ok(first) = doc.load_chunk_starting_at(target) {
                let next_start = first.end_byte;
                if !first.lines.is_empty() || first.end_byte > first.start_byte {
                    self.window_chunks.push(first);
                }
                if next_start < doc.total_bytes()
                    && let Ok(second) = doc.load_chunk_starting_at(next_start)
                    && !second.lines.is_empty()
                {
                    self.window_chunks.push(second);
                }
            }
            return true;
        }

        let window_has_stale = self.window_chunks.iter().any(|c| {
            c.end_byte > total || c.start_byte > total || (total == 0 && !c.lines.is_empty())
        });
        let cursor_past_eof = self.current_byte_offset > total
            || (self.current_byte_offset == total
                && (self.current_row_offset > 0 || self.current_char_offset > 0));

        if !window_has_stale && !cursor_past_eof {
            if let NextPageState::Cursor(next) = self.next_page_state
                && next.byte_offset > total
            {
                self.next_page_state = NextPageState::NeedsLayout;
            }
            return false;
        }

        // File shrank in place: prune stale chunks past real EOF and update cursor/next_page_state.
        self.window_chunks.clear();
        if self.current_byte_offset >= total {
            self.current_byte_offset = total.max(start_min).min(total);
            self.current_row_offset = 0;
            self.current_char_offset = 0;
            self.anchor_char_offset = 0;
            self.pending_restore_char_offset = None;
            self.pending_scroll_restore = false;
            self.scroll_px = 0.0;
            self.next_page_state = NextPageState::AtEof;
            return false;
        }

        // File shrank while `current_byte_offset < total`: invalidate next_page_state as
        // `NeedsLayout` (NOT `AtEof`!) so `page_forward` recomputes pagination on remaining content.
        self.next_page_state = NextPageState::NeedsLayout;
        self.scroll_px = 0.0;

        if let Ok(first) = doc.load_chunk_starting_at(self.current_byte_offset) {
            let next_start = first.end_byte;
            if !first.lines.is_empty() || first.end_byte > first.start_byte {
                self.window_chunks.push(first);
            }
            if next_start < doc.total_bytes()
                && let Ok(second) = doc.load_chunk_starting_at(next_start)
                && !second.lines.is_empty()
            {
                self.window_chunks.push(second);
            }
        }
        false
    }

    /// Recomputes `next_page_state` (and resolves current row/char bounds) using the cached egui
    /// font metrics when pagination was invalidated before the next render frame (e.g. file shrunk
    /// on disk immediately prior to pressing Page Down).
    fn recompute_next_page_state(&mut self, cfg: &TextViewerConfig) {
        let total_bytes = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);
        if self.current_byte_offset >= total_bytes || total_bytes == 0 {
            self.next_page_state = NextPageState::AtEof;
            return;
        }
        self.ensure_window_covers(self.current_byte_offset);
        let Some(env) = self.cached_layout_env.clone() else {
            return;
        };

        let line_px = (cfg.font_size * cfg.line_height_multiplier).max(cfg.font_size + 2.0);
        let blank_line_px = line_px * 0.65;
        let font_id = FontId::new(cfg.font_size, egui_font_family_for(cfg.font_family));
        let pal = palette_for(cfg.theme);

        let mut cursor_y = 0.0f32;
        let max_y = env.content_height;
        let mut next_state = NextPageState::AtEof;
        let mut rendered_any = false;
        let mut reached_doc_end = true;
        let mut total_rows_rendered = 0usize;
        let mut resolved_top: Option<(usize, usize, usize)> = None;

        let pending_char = self.pending_restore_char_offset;

        'chunks: for chunk in &self.window_chunks {
            if chunk.end_byte <= self.current_byte_offset {
                continue;
            }
            for line in &chunk.lines {
                if line.end_byte <= self.current_byte_offset {
                    continue;
                }
                let is_anchor_line = line.start_byte == self.current_byte_offset;

                if line.text.trim().is_empty() {
                    if rendered_any {
                        if cursor_y + blank_line_px > max_y {
                            next_state = NextPageState::Cursor(PageCursor {
                                byte_offset: line.end_byte,
                                row_offset: 0,
                                char_offset: 0,
                            });
                            reached_doc_end = false;
                            break 'chunks;
                        }
                        cursor_y += blank_line_px;
                    }
                    continue;
                }

                let galley = layout_line_with_ctx(
                    &env.ctx,
                    &line.text,
                    &font_id,
                    pal.text,
                    cfg.letter_spacing,
                    line_px,
                    env.content_width,
                );
                let total_rows = galley.rows.len();
                if total_rows == 0 {
                    continue;
                }

                let start_row = if is_anchor_line {
                    let row = if let Some(target_char) = pending_char {
                        row_for_char_offset(&galley, target_char)
                    } else if self.current_row_offset < total_rows {
                        self.current_row_offset
                    } else if self.anchor_char_offset > 0 {
                        row_for_char_offset(&galley, self.anchor_char_offset)
                    } else {
                        total_rows.saturating_sub(1)
                    };
                    let row_start = char_offset_for_row(&galley, row);
                    let row_end = row_start + galley.rows[row].glyphs.len();
                    resolved_top = Some((row, row_start, row_end));
                    row
                } else {
                    0
                };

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
                    next_state = NextPageState::Cursor(PageCursor {
                        byte_offset: line.start_byte,
                        row_offset: start_row,
                        char_offset: char_offset_for_row(&galley, start_row),
                    });
                    reached_doc_end = false;
                    break 'chunks;
                }

                let first_row_top = galley.rows[start_row].rect().min.y;
                let last_row_bot = galley.rows[start_row + rows_that_fit - 1].rect().max.y;
                let clip_h = (last_row_bot - first_row_top).max(used_h);
                cursor_y += clip_h;
                rendered_any = true;
                total_rows_rendered += rows_that_fit;

                let next_row = start_row + rows_that_fit;
                if next_row < total_rows {
                    next_state = NextPageState::Cursor(PageCursor {
                        byte_offset: line.start_byte,
                        row_offset: next_row,
                        char_offset: char_offset_for_row(&galley, next_row),
                    });
                    reached_doc_end = false;
                    break 'chunks;
                }
            }
        }

        if let Some((row, row_start, row_end)) = resolved_top {
            self.current_row_offset = row;
            if self.anchor_char_offset < row_start || self.anchor_char_offset >= row_end.max(row_start + 1) {
                self.anchor_char_offset = row_start;
                self.current_char_offset = row_start;
            }
            self.pending_restore_char_offset = None;
        }
        if total_rows_rendered > 0 {
            self.last_paged_rows = total_rows_rendered;
        }

        if reached_doc_end {
            let last_window_end = self
                .window_chunks
                .last()
                .map(|c| c.end_byte.min(total_bytes))
                .unwrap_or(total_bytes);
            if last_window_end < total_bytes && last_window_end > self.current_byte_offset {
                next_state = NextPageState::Cursor(PageCursor {
                    byte_offset: last_window_end,
                    row_offset: 0,
                    char_offset: 0,
                });
            } else {
                next_state = NextPageState::AtEof;
            }
        }

        self.next_page_state = next_state;
    }

    /// Syncs `current_char_offset` & `anchor_char_offset` immediately from `current_row_offset`
    /// using cached font metrics (e.g. after stepping backward within a paragraph when `page_history`
    /// was empty after resize or bookmark restore).
    fn sync_char_offset_from_current_row(&mut self, cfg: &TextViewerConfig) {
        if self.current_row_offset == 0 {
            self.current_char_offset = 0;
            self.anchor_char_offset = 0;
            return;
        }
        let Some(env) = self.cached_layout_env.clone() else {
            return;
        };
        let line_px = (cfg.font_size * cfg.line_height_multiplier).max(cfg.font_size + 2.0);
        let font_id = FontId::new(cfg.font_size, egui_font_family_for(cfg.font_family));
        let pal = palette_for(cfg.theme);

        for chunk in &self.window_chunks {
            for line in &chunk.lines {
                if line.start_byte == self.current_byte_offset {
                    let galley = layout_line_with_ctx(
                        &env.ctx,
                        &line.text,
                        &font_id,
                        pal.text,
                        cfg.letter_spacing,
                        line_px,
                        env.content_width,
                    );
                    if !galley.rows.is_empty() {
                        let clamped = self.current_row_offset.min(galley.rows.len() - 1);
                        let ch = char_offset_for_row(&galley, clamped);
                        self.current_row_offset = clamped;
                        self.current_char_offset = ch;
                        self.anchor_char_offset = ch;
                    }
                    return;
                }
            }
        }
    }

    /// Advances forward by one page (Paged mode) or ~85% viewport height (Continuous Scroll).
    /// Returns `true` if chapter or reading position changed.
    pub fn page_forward(&mut self, cfg: &TextViewerConfig) -> bool {
        self.sync_doc_changes();
        match cfg.reading_mode {
            TextReadingMode::Paged => {
                if self.next_page_state == NextPageState::NeedsLayout {
                    self.recompute_next_page_state(cfg);
                }
                let total = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);
                let current = PageCursor {
                    byte_offset: self.current_byte_offset,
                    row_offset: self.current_row_offset,
                    char_offset: self.current_char_offset,
                };
                match self.next_page_state {
                    NextPageState::Cursor(next) => {
                        let makes_forward_progress = next.byte_offset > current.byte_offset
                            || (next.byte_offset == current.byte_offset
                                && next.row_offset > current.row_offset);
                        let before_eof = next.byte_offset < total
                            || (next.byte_offset == total && next.row_offset > 0);
                        if makes_forward_progress && before_eof {
                            self.page_history.push(current);
                            if self.page_history.len() > 256 {
                                self.page_history.remove(0);
                            }
                            self.current_byte_offset = next.byte_offset;
                            self.current_row_offset = next.row_offset;
                            self.current_char_offset = next.char_offset;
                            self.anchor_char_offset = next.char_offset;
                            self.pending_restore_char_offset = None;
                            self.next_page_state = NextPageState::NeedsLayout;
                            self.ensure_window_covers(self.current_byte_offset);
                            return true;
                        }
                        self.next_page_state = NextPageState::AtEof;
                        self.next_chapter(cfg.encoding)
                    }
                    NextPageState::AtEof => {
                        // Confirmed at actual EOF of chapter -> auto-advance to next chapter!
                        self.next_chapter(cfg.encoding)
                    }
                    NextPageState::NeedsLayout => {
                        // No layout context yet (before first frame): do not skip chapter prematurely
                        false
                    }
                }
            }
            TextReadingMode::ContinuousScroll => {
                self.pending_scroll_delta += (self.last_content_height * 0.85).max(160.0);
                true
            }
        }
    }

    /// Steps backward by one page (Paged mode) or ~85% viewport height (Continuous Scroll).
    pub fn page_backward(&mut self, cfg: &TextViewerConfig) -> bool {
        self.sync_doc_changes();
        match cfg.reading_mode {
            TextReadingMode::Paged => {
                if let Some(prev) = self.page_history.pop() {
                    self.current_byte_offset = prev.byte_offset;
                    self.current_row_offset = prev.row_offset;
                    self.current_char_offset = prev.char_offset;
                    self.anchor_char_offset = prev.char_offset;
                    self.pending_restore_char_offset = None;
                    self.next_page_state = NextPageState::NeedsLayout;
                    self.ensure_window_covers(self.current_byte_offset);
                    return true;
                }
                if self.current_row_offset > 0 {
                    // Mid-paragraph restore or post-resize without page_history: step back within
                    // the same paragraph using the current layout's measured row count.
                    let step = self.last_paged_rows.max(1);
                    self.current_row_offset = self.current_row_offset.saturating_sub(step);
                    self.pending_restore_char_offset = None;
                    self.next_page_state = NextPageState::NeedsLayout;
                    self.ensure_window_covers(self.current_byte_offset);
                    self.sync_char_offset_from_current_row(cfg);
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
                        self.current_char_offset = 0;
                        self.anchor_char_offset = 0;
                        self.pending_restore_char_offset = None;
                        self.next_page_state = NextPageState::NeedsLayout;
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
        archive_filename_encoding: ArchiveFilenameEncoding,
        cjk_pref: CjkFontPreference,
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
            self.show_settings_popover(
                root_ui.ctx(),
                cfg,
                archive_filename_encoding,
                cjk_pref,
                &pal,
                &mut actions,
            );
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
                                        "이미지 ({})",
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
                            TextReadingMode::Paged => "페이지 넘김",
                            TextReadingMode::ContinuousScroll => "연속 스크롤",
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
                            let cur_pos = self.current_position();
                            self.seek_to_position(cur_pos);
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
        if self.sync_doc_changes() {
            actions.push(TextViewerAction::PositionChanged);
            actions.push(TextViewerAction::Toast(
                "파일이 변경되어 다시 불러왔습니다".to_string(),
            ));
        }
        self.ensure_window_covers(self.current_byte_offset);

        let sig = PagedLayoutSignature::from_rect_and_cfg(content_rect, cfg);
        let layout_changed = self.last_layout_sig.is_some_and(|prev| prev != sig);
        self.last_layout_sig = Some(sig);
        self.cached_layout_env = Some(CachedLayoutEnv {
            ctx: ui.ctx().clone(),
            content_width: content_rect.width(),
            content_height: content_rect.height(),
        });
        if layout_changed {
            // Previous page_history row offsets belong to the old viewport/font geometry
            self.page_history.clear();
        }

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
        let mut next_state = NextPageState::AtEof;
        let mut rendered_any = false;
        let mut reached_doc_end = true;
        // (resolved_row, row_start_char, row_end_char, total_line_chars)
        let mut resolved_top_row: Option<(usize, usize, usize, usize)> = None;
        let mut total_rows_rendered = 0usize;

        let total_bytes = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);
        let pending_char_anchor = self.pending_restore_char_offset;

        'chunks: for chunk in &self.window_chunks {
            if chunk.end_byte <= self.current_byte_offset {
                continue;
            }
            for line in &chunk.lines {
                if line.end_byte <= self.current_byte_offset {
                    continue;
                }
                let is_anchor_line = line.start_byte == self.current_byte_offset;

                if line.text.trim().is_empty() {
                    if rendered_any {
                        if cursor_y + blank_line_px > max_y {
                            next_state = NextPageState::Cursor(PageCursor {
                                byte_offset: line.end_byte,
                                row_offset: 0,
                                char_offset: 0,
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
                if total_rows == 0 {
                    continue;
                }

                let start_row = if is_anchor_line {
                    let total_line_chars: usize = galley.rows.iter().map(|r| r.glyphs.len()).sum();
                    let row = if let Some(target_char) = pending_char_anchor {
                        row_for_char_offset(&galley, target_char)
                    } else if layout_changed && self.anchor_char_offset > 0 {
                        // Live width or font-size change: keep the exact sentence/character anchored at top!
                        row_for_char_offset(&galley, self.anchor_char_offset)
                    } else if self.current_row_offset < total_rows {
                        self.current_row_offset
                    } else if self.anchor_char_offset > 0 {
                        row_for_char_offset(&galley, self.anchor_char_offset)
                    } else {
                        total_rows.saturating_sub(1)
                    };
                    let row_start = char_offset_for_row(&galley, row);
                    let row_end = row_start + galley.rows[row].glyphs.len();
                    resolved_top_row = Some((row, row_start, row_end, total_line_chars));
                    row
                } else {
                    0
                };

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
                    next_state = NextPageState::Cursor(PageCursor {
                        byte_offset: line.start_byte,
                        row_offset: start_row,
                        char_offset: char_offset_for_row(&galley, start_row),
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
                let next_row = start_row + rows_that_fit;
                let next_row_char_offset = if next_row < total_rows {
                    Some(char_offset_for_row(&galley, next_row))
                } else {
                    None
                };
                row_painter.galley(
                    Pos2::new(content_rect.min.x, cursor_y - first_row_top),
                    galley,
                    pal.text,
                );

                cursor_y += clip_h;
                rendered_any = true;
                total_rows_rendered += rows_that_fit;

                if let Some(next_char) = next_row_char_offset {
                    // Mid-paragraph clean break right between wrapped lines!
                    next_state = NextPageState::Cursor(PageCursor {
                        byte_offset: line.start_byte,
                        row_offset: next_row,
                        char_offset: next_char,
                    });
                    reached_doc_end = false;
                    break 'chunks;
                }
            }
        }

        if let Some((row, row_start, row_end, total_line_chars)) = resolved_top_row {
            self.current_row_offset = row;
            if let Some(target_char) = pending_char_anchor {
                let clamped = target_char.min(total_line_chars.saturating_sub(1));
                self.anchor_char_offset = clamped;
                self.current_char_offset = clamped;
                self.pending_restore_char_offset = None;
            } else if layout_changed && self.anchor_char_offset > 0 {
                // Keep authoritative anchor char steady across resizes (zero drift!)
                let clamped = self.anchor_char_offset.min(total_line_chars.saturating_sub(1));
                self.anchor_char_offset = clamped;
                self.current_char_offset = clamped;
            } else if self.anchor_char_offset < row_start
                || self.anchor_char_offset >= row_end.max(row_start + 1)
            {
                self.anchor_char_offset = row_start;
                self.current_char_offset = row_start;
            }
        }
        if total_rows_rendered > 0 {
            self.last_paged_rows = total_rows_rendered;
        }

        if reached_doc_end {
            let last_window_end = self
                .window_chunks
                .last()
                .map(|c| c.end_byte.min(total_bytes))
                .unwrap_or(total_bytes);
            if last_window_end < total_bytes && last_window_end > self.current_byte_offset {
                next_state = NextPageState::Cursor(PageCursor {
                    byte_offset: last_window_end,
                    row_offset: 0,
                    char_offset: 0,
                });
            } else {
                next_state = NextPageState::AtEof;
            }
        }
        self.next_page_state = next_state;

        // Subtle footer hint at the end of a chapter
        if self.next_page_state == NextPageState::AtEof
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
        if self.sync_doc_changes() {
            actions.push(TextViewerAction::PositionChanged);
            actions.push(TextViewerAction::Toast(
                "파일이 변경되어 다시 불러왔습니다".to_string(),
            ));
        }
        if self.window_chunks.is_empty() {
            self.ensure_window_covers(self.current_byte_offset);
        }

        // Apply pending keyboard/wheel scroll delta
        let mut user_scrolled = false;
        if self.pending_scroll_delta.abs() > 0.01 {
            self.scroll_px += self.pending_scroll_delta;
            self.pending_scroll_delta = 0.0;
            user_scrolled = true;
        }

        // Support click-drag scrolling inside the text canvas
        let resp = ui.interact(
            full_rect,
            egui::Id::unique("hv_text_scroll_canvas"),
            Sense::click_and_drag(),
        );
        if resp.dragged() && resp.drag_delta().y.abs() > 0.01 {
            self.scroll_px -= resp.drag_delta().y;
            user_scrolled = true;
        }

        let line_px = (cfg.font_size * cfg.line_height_multiplier).max(cfg.font_size + 2.0);
        let blank_line_px = line_px * 0.65;
        let font_id = FontId::new(cfg.font_size, egui_font_family_for(cfg.font_family));
        let col_w = content_rect.width();

        let scroll_sig = ScrollLayoutSignature::from_width_and_cfg(col_w, cfg);
        let layout_changed = self
            .last_scroll_layout_sig
            .is_some_and(|prev| prev != scroll_sig);
        self.last_scroll_layout_sig = Some(scroll_sig);

        let content_start_min = self
            .doc
            .as_ref()
            .map(|d| d.content_start_byte())
            .unwrap_or(0);
        let total_bytes = self.doc.as_ref().map(|d| d.total_bytes()).unwrap_or(0);

        // Pre-pass: if restoring a mid-paragraph position OR if live width/font changed without
        // explicit user scrolling, re-align `scroll_px` to the exact wrapped row containing
        // `anchor_char_offset` BEFORE stitching/painting so zero visual jump or char drift occurs.
        let should_align_to_anchor = self.pending_scroll_restore || (layout_changed && !user_scrolled);
        if should_align_to_anchor {
            let mut probe_y = 0.0f32;
            'align: for chunk in &self.window_chunks {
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
                    if line.start_byte == self.current_byte_offset {
                        if let Some(ref galley) = galley_opt
                            && !galley.rows.is_empty()
                        {
                            let total_line_chars: usize =
                                galley.rows.iter().map(|r| r.glyphs.len()).sum();
                            let pending_target = self.pending_restore_char_offset.take();
                            let target_char = pending_target.unwrap_or(self.anchor_char_offset);
                            let target_row = if target_char > 0 {
                                row_for_char_offset(galley, target_char)
                            } else {
                                self.current_row_offset
                                    .min(galley.rows.len().saturating_sub(1))
                            };
                            self.scroll_px =
                                (probe_y + galley.rows[target_row].rect().min.y).max(0.0);
                            self.current_row_offset = target_row;
                            if target_char > 0 {
                                let clamped = target_char.min(total_line_chars.saturating_sub(1));
                                self.anchor_char_offset = clamped;
                                self.current_char_offset = clamped;
                            } else {
                                let row_start = char_offset_for_row(galley, target_row);
                                self.anchor_char_offset = row_start;
                                self.current_char_offset = row_start;
                            }
                        } else {
                            self.scroll_px = probe_y.max(0.0);
                            self.current_row_offset = 0;
                            self.current_char_offset = 0;
                            self.anchor_char_offset = 0;
                        }
                        self.pending_scroll_restore = false;
                        break 'align;
                    }
                    probe_y += item_h;
                }
            }
            self.pending_scroll_restore = false;
        }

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
        // (pos, row_start_char, row_end_char)
        let mut top_visible: Option<(TextPosition, usize, usize)> = None;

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

                if top_visible.is_none() && line_bot > self.scroll_px {
                    let (row_off, row_start, row_end) = if let Some(ref galley) = galley_opt
                        && !galley.rows.is_empty()
                    {
                        let rel_y = (self.scroll_px - line_top).max(0.0);
                        let r = galley
                            .rows
                            .iter()
                            .position(|row| row.rect().max.y > rel_y)
                            .unwrap_or_else(|| galley.rows.len().saturating_sub(1));
                        let start = char_offset_for_row(galley, r);
                        let end = start + galley.rows[r].glyphs.len();
                        (r, start, end)
                    } else {
                        (0, 0, 0)
                    };
                    top_visible = Some((
                        TextPosition {
                            byte_offset: line.start_byte,
                            row_offset: row_off,
                            char_offset: row_start,
                        },
                        row_start,
                        row_end,
                    ));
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

        // Clamp scroll_px when at the actual end of the document (including 0-byte truncated files!)
        let at_eof = self
            .window_chunks
            .last()
            .is_none_or(|c| c.end_byte >= total_bytes);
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

        // Update pinpoint byte + mid-paragraph row/char offset for progress bar & auto-save.
        // Keep `anchor_char_offset` steady when it already lies within the top visible row and
        // the user did not explicitly scroll (prevents backward drift across repeated resizes!).
        if let Some((pos, row_start, row_end)) = top_visible {
            let anchor_within_top_row = !user_scrolled
                && pos.byte_offset == self.current_byte_offset
                && self.anchor_char_offset >= row_start
                && self.anchor_char_offset < row_end.max(row_start + 1);
            if anchor_within_top_row {
                if pos.row_offset != self.current_row_offset {
                    self.current_row_offset = pos.row_offset;
                    actions.push(TextViewerAction::PositionChanged);
                }
            } else if pos.byte_offset != self.current_byte_offset
                || pos.row_offset != self.current_row_offset
                || pos.char_offset != self.current_char_offset
            {
                self.current_byte_offset = pos.byte_offset;
                self.current_row_offset = pos.row_offset;
                self.current_char_offset = pos.char_offset;
                self.anchor_char_offset = pos.char_offset;
                actions.push(TextViewerAction::PositionChanged);
            }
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
        archive_filename_encoding: ArchiveFilenameEncoding,
        cjk_pref: CjkFontPreference,
        pal: &ThemePalette,
        actions: &mut Vec<TextViewerAction>,
    ) {
        let mut changed = false;
        let mut encoding_changed = false;
        let mut next_archive_filename_encoding: Option<ArchiveFilenameEncoding> = None;
        let mut next_cjk_pref: Option<CjkFontPreference> = None;
        let is_archive = self
            .container
            .as_ref()
            .is_some_and(|c| c.kind() == ContainerKind::Archive);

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
                                    let cur_pos = self.current_position();
                                    self.seek_to_position(cur_pos);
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

                        ui.add_space(6.0);

                        // 3b. Regional CJK Font Priority (Ko / Ja / Zh-Hans / Zh-Hant)
                        ui.label(RichText::new("한중일(CJK) 글꼴 우선순위").size(12.0).strong());
                        ui.horizontal_wrapped(|ui| {
                            for pref in [
                                CjkFontPreference::Korean,
                                CjkFontPreference::Japanese,
                                CjkFontPreference::SimplifiedChinese,
                                CjkFontPreference::TraditionalChinese,
                            ] {
                                if ui
                                    .selectable_label(cjk_pref == pref, pref.label())
                                    .on_hover_text(
                                        "동일 한자 코드포인트(Han Unification)의 지역 자형 우선순위를 선택합니다.",
                                    )
                                    .clicked()
                                    && cjk_pref != pref
                                {
                                    next_cjk_pref = Some(pref);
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

                        // 5. TXT Body Encoding Override
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("본문 인코딩 (TXT)").size(12.0).strong());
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

                        // 6. Legacy ZIP Archive Filename Encoding Override (independent of TXT body encoding)
                        if is_archive {
                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(6.0);
                            ui.label(RichText::new("ZIP 파일명 인코딩").size(12.0).strong());
                            ui.horizontal(|ui| {
                                for enc in [
                                    ArchiveFilenameEncoding::Auto,
                                    ArchiveFilenameEncoding::Cp949,
                                    ArchiveFilenameEncoding::Cp437,
                                ] {
                                    if ui
                                        .selectable_label(
                                            archive_filename_encoding == enc,
                                            enc.label(),
                                        )
                                        .on_hover_text(
                                            "비-UTF-8 레거시 ZIP 내부 파일명 디코딩 (본문 인코딩과 별개)",
                                        )
                                        .clicked()
                                        && archive_filename_encoding != enc
                                    {
                                        next_archive_filename_encoding = Some(enc);
                                    }
                                }
                            });
                        }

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
        if let Some(next_arc_enc) = next_archive_filename_encoding {
            actions.push(TextViewerAction::ArchiveFilenameEncodingChanged(
                next_arc_enc,
            ));
        }
        if let Some(pref) = next_cjk_pref {
            actions.push(TextViewerAction::CjkFontPreferenceChanged(pref));
        }
        if changed {
            actions.push(TextViewerAction::ConfigChanged);
        }
    }
}

/// Returns the character index of the first glyph in `galley.rows[row_idx]`.
fn char_offset_for_row(galley: &egui::Galley, row_idx: usize) -> usize {
    galley
        .rows
        .iter()
        .take(row_idx)
        .map(|row| row.glyphs.len())
        .sum()
}

/// Finds the wrapped row index containing `target_char` inside `galley`.
fn row_for_char_offset(galley: &egui::Galley, target_char: usize) -> usize {
    if galley.rows.is_empty() {
        return 0;
    }
    let mut acc = 0usize;
    for (idx, row) in galley.rows.iter().enumerate() {
        let next_acc = acc + row.glyphs.len();
        if target_char < next_acc || idx + 1 == galley.rows.len() {
            return idx;
        }
        acc = next_acc;
    }
    galley.rows.len().saturating_sub(1)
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
    layout_line_with_ctx(
        ui.ctx(),
        text,
        font_id,
        color,
        extra_letter_spacing,
        line_height,
        wrap_width,
    )
}

fn layout_line_with_ctx(
    ctx: &egui::Context,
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
    ctx.fonts_mut(|f| f.layout_job(job))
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

#[cfg(test)]
mod tests {
    use super::*;
    use hv_core::{BookmarkEntry, BookmarkStore, PageLayoutMode};
    use hv_vfs::FolderContainer;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_headless_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let prop = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts
            .families
            .insert(egui::FontFamily::Name("text_sans".into()), prop.clone());
        fonts
            .families
            .insert(egui::FontFamily::Name("text_serif".into()), prop.clone());
        fonts
            .families
            .insert(egui::FontFamily::Name("text_mono".into()), prop);
        ctx.set_fonts(fonts);
        ctx
    }

    fn run_frame(
        ctx: &egui::Context,
        state: &mut TextViewerState,
        cfg: &mut TextViewerConfig,
        width: f32,
        height: f32,
    ) -> Vec<TextViewerAction> {
        let mut actions = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            actions = state.show(
                ui,
                cfg,
                ArchiveFilenameEncoding::Auto,
                CjkFontPreference::Korean,
            );
        });
        out.textures_delta.clear();
        actions
    }

    #[test]
    fn paged_mode_mid_paragraph_position_saves_and_restores_across_reopen_and_resize() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_mid_para_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let txt_path = dir.join("1화.txt");
        let bm_path = dir.join("bookmarks.toml");

        // Single long paragraph WITHOUT any newlines spanning 4+ pages in a 720x380 viewport!
        let mut long_para = String::new();
        for i in 0..220 {
            long_para.push_str(&format!(
                "Paragraph sentence #{i:03} testing exact mid-paragraph pagination and restore. "
            ));
        }
        std::fs::write(&txt_path, &long_para).unwrap();

        let (folder, idx) = FolderContainer::open_texts_from_path(&txt_path).unwrap();
        let container: Arc<dyn ImageContainer> = Arc::new(folder);

        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig {
            reading_mode: TextReadingMode::Paged,
            font_size: 18.0,
            margin_horizontal: 40.0,
            margin_vertical: 20.0,
            max_column_width: 520.0,
            ..TextViewerConfig::default()
        };

        let mut viewer = TextViewerState::default();
        viewer.set_container(
            Arc::clone(&container),
            idx,
            TextPosition::default(),
            cfg.encoding,
        );

        // Render Page 1 -> advance to Page 2 (still inside byte_offset 0!)
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 380.0);
        assert_eq!(viewer.current_byte_offset, 0);
        assert_eq!(viewer.current_row_offset, 0);
        assert!(viewer.page_forward(&cfg), "must advance to page 2 within same paragraph");

        let saved_pos = viewer.current_position();
        assert_eq!(saved_pos.byte_offset, 0, "single newline-less paragraph keeps byte_offset=0");
        assert!(saved_pos.row_offset > 0, "page 2 must have row_offset > 0");
        assert!(saved_pos.char_offset > 0, "page 2 must record exact char_offset > 0");

        // Render Page 2 and confirm position stays stable
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 380.0);
        assert_eq!(viewer.current_row_offset, saved_pos.row_offset);
        assert_eq!(viewer.current_char_offset, saved_pos.char_offset);

        // Persist through BookmarkStore TOML round-trip (simulating app restart / manual bookmark / V switch)
        let mut store = BookmarkStore::default();
        store.record_last_position(BookmarkEntry {
            container_path: container.root_path().to_path_buf(),
            container_kind: container.kind(),
            display_name: container.display_name(),
            entry_name: "1화.txt".to_string(),
            page_index: 0,
            total_pages: 1,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 1000,
            is_text: true,
            text_byte_offset: saved_pos.byte_offset,
            text_row_offset: saved_pos.row_offset,
            text_char_offset: saved_pos.char_offset,
            entry_id: None,
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        });
        store.save_to(&bm_path).unwrap();
        let reloaded_store = BookmarkStore::load_from(&bm_path);
        let bm = reloaded_store
            .find_last_position_for(container.root_path(), true)
            .unwrap();

        // 1. Restore into a fresh viewer with IDENTICAL viewport -> exact same row & char offset!
        let mut restored = TextViewerState::default();
        restored.set_container(
            Arc::clone(&container),
            0,
            TextPosition {
                byte_offset: bm.text_byte_offset,
                row_offset: bm.text_row_offset,
                char_offset: bm.text_char_offset,
            },
            cfg.encoding,
        );
        run_frame(&ctx, &mut restored, &mut cfg, 720.0, 380.0);
        assert_eq!(restored.current_byte_offset, 0);
        assert_eq!(restored.current_row_offset, saved_pos.row_offset);
        assert_eq!(restored.current_char_offset, saved_pos.char_offset);

        // Pressing page_backward right after restore (empty page_history) steps back cleanly!
        assert!(restored.page_backward(&cfg));
        assert!(restored.current_row_offset < saved_pos.row_offset);

        // 2. Restore into a fresh viewer with a DIFFERENT font size -> layout-resilient char anchor!
        let mut resized_cfg = cfg.clone();
        resized_cfg.font_size = 24.0;
        let mut resized = TextViewerState::default();
        resized.set_container(
            Arc::clone(&container),
            0,
            TextPosition {
                byte_offset: bm.text_byte_offset,
                row_offset: bm.text_row_offset,
                char_offset: bm.text_char_offset,
            },
            resized_cfg.encoding,
        );
        run_frame(&ctx, &mut resized, &mut resized_cfg, 720.0, 380.0);
        assert_eq!(resized.current_byte_offset, 0);
        assert!(
            resized.current_row_offset > 0,
            "resized restore must stay mid-paragraph, not reset to row 0"
        );
        assert!(
            resized.current_char_offset <= saved_pos.char_offset
                && saved_pos.char_offset.saturating_sub(resized.current_char_offset) < 120,
            "resized restore must land on the wrapped row containing saved char_offset={} (got {})",
            saved_pos.char_offset,
            resized.current_char_offset
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_local_txt_stops_at_actual_eof_for_boundary_mid_and_zero_truncation() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir_single = std::env::temp_dir().join(format!("kkulpix_trunc_single_{nanos}"));
        let dir_multi = std::env::temp_dir().join(format!("kkulpix_trunc_multi_{nanos}"));
        std::fs::create_dir_all(&dir_single).unwrap();
        std::fs::create_dir_all(&dir_multi).unwrap();

        // Build ~200 KiB multi-chunk text file (4000 lines)
        let mut full_text = String::new();
        for i in 0..4000 {
            full_text.push_str(&format!(
                "Line {i:04}: A long enough web-novel sentence to fill multiple lazy chunks.\n"
            ));
        }

        let single_path = dir_single.join("1화.txt");
        std::fs::write(&single_path, &full_text).unwrap();

        let (single_folder, idx) = FolderContainer::open_texts_from_path(&single_path).unwrap();
        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig {
            reading_mode: TextReadingMode::Paged,
            font_size: 18.0,
            margin_horizontal: 30.0,
            margin_vertical: 20.0,
            ..TextViewerConfig::default()
        };

        let mut viewer = TextViewerState::default();
        viewer.set_container(
            Arc::new(single_folder),
            idx,
            TextPosition::default(),
            cfg.encoding,
        );
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);

        let chunk0_end = viewer.window_chunks[0].end_byte;
        assert!(chunk0_end > 0 && chunk0_end < full_text.len() as u64);

        // Case 1: Truncate right at chunk boundary while reader is positioned at `chunk0_end`
        viewer.seek_to_byte(chunk0_end);
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);
        std::fs::write(&single_path, &full_text.as_bytes()[..chunk0_end as usize]).unwrap();
        assert!(
            !viewer.page_forward(&cfg),
            "single-chapter Paged mode must stop (return false) at chunk-boundary truncation instead of repeating empty pages"
        );
        assert_eq!(viewer.doc.as_ref().unwrap().total_bytes(), chunk0_end);
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);
        assert!(!viewer.page_forward(&cfg));

        // Case 2: Truncate mid-chunk to a short snippet
        viewer.seek_to_byte(0);
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);
        let short_body = b"Truncated mid-chunk to one short line.\n";
        std::fs::write(&single_path, short_body).unwrap();
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);
        assert_eq!(
            viewer.doc.as_ref().unwrap().total_bytes(),
            short_body.len() as u64
        );
        assert!(
            !viewer.page_forward(&cfg),
            "single-chapter Paged mode must stop cleanly after mid-chunk truncation"
        );

        // Case 3: Truncate to 0 bytes (test BOTH Paged & Continuous Scroll without panic!)
        std::fs::write(&single_path, b"").unwrap();
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);
        assert_eq!(viewer.doc.as_ref().unwrap().total_bytes(), 0);
        assert!(!viewer.page_forward(&cfg));

        cfg.reading_mode = TextReadingMode::ContinuousScroll;
        viewer.scroll_by_pixels(500.0, &cfg);
        run_frame(&ctx, &mut viewer, &mut cfg, 720.0, 420.0);
        assert_eq!(viewer.scroll_px, 0.0, "Continuous Scroll must clamp cleanly at 0-byte EOF");

        // Case 4: Multi-chapter folder — truncating chapter 1 advances cleanly to chapter 2!
        let ch1 = dir_multi.join("1화.txt");
        let ch2 = dir_multi.join("2화.txt");
        std::fs::write(&ch1, &full_text).unwrap();
        std::fs::write(&ch2, "제2화 본문 시작입니다.\n").unwrap();
        let (multi_folder, m_idx) = FolderContainer::open_texts_from_path(&ch1).unwrap();
        cfg.reading_mode = TextReadingMode::Paged;
        let mut multi_viewer = TextViewerState::default();
        multi_viewer.set_container(
            Arc::new(multi_folder),
            m_idx,
            TextPosition::default(),
            cfg.encoding,
        );
        run_frame(&ctx, &mut multi_viewer, &mut cfg, 720.0, 420.0);
        let m_chunk0_end = multi_viewer.window_chunks[0].end_byte;
        multi_viewer.seek_to_byte(m_chunk0_end);
        run_frame(&ctx, &mut multi_viewer, &mut cfg, 720.0, 420.0);

        // Truncate chapter 1 right at `m_chunk0_end` -> next page_forward advances to chapter 2!
        std::fs::write(&ch1, &full_text.as_bytes()[..m_chunk0_end as usize]).unwrap();
        assert!(
            multi_viewer.page_forward(&cfg),
            "multi-chapter viewer must advance to chapter 2 when truncated chapter 1 reaches EOF"
        );
        assert_eq!(multi_viewer.current_index, 1);
        assert_eq!(multi_viewer.current_entry_name(), Some("2화.txt"));

        let _ = std::fs::remove_dir_all(&dir_single);
        let _ = std::fs::remove_dir_all(&dir_multi);
    }

    #[test]
    fn shrinking_open_txt_before_rerender_advances_within_remaining_text_then_reaches_next_chapter()
    {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_shrink_no_skip_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        let ch1 = dir.join("01.txt");
        let ch2 = dir.join("02.txt");

        // Long single paragraph (> 40 KiB) in 01.txt + second chapter 02.txt
        let mut long_para = String::new();
        for i in 0..800 {
            long_para.push_str(&format!(
                "Sentence {i:04} inside chapter one without newlines for truncation test. "
            ));
        }
        assert!(long_para.len() > 40_000);
        std::fs::write(&ch1, &long_para).unwrap();
        std::fs::write(&ch2, "Chapter two begins here.\n").unwrap();

        let (folder, idx) = FolderContainer::open_texts_from_path(&ch1).unwrap();
        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig {
            reading_mode: TextReadingMode::Paged,
            font_size: 18.0,
            margin_horizontal: 30.0,
            margin_vertical: 20.0,
            max_column_width: 600.0,
            ..TextViewerConfig::default()
        };

        let mut viewer = TextViewerState::default();
        viewer.set_container(Arc::new(folder), idx, TextPosition::default(), cfg.encoding);

        // Render page 1 of 01.txt
        run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 400.0);
        assert_eq!(viewer.current_index, 0);
        assert_eq!(viewer.current_entry_name(), Some("01.txt"));

        // Externally shrink 01.txt to 24,000 bytes (still dozens of pages remaining!),
        // and immediately press Page Down BEFORE rendering another frame!
        let mut cut = 24_000usize;
        while !long_para.is_char_boundary(cut) {
            cut -= 1;
        }
        std::fs::write(&ch1, &long_para.as_bytes()[..cut]).unwrap();

        assert!(
            viewer.page_forward(&cfg),
            "page_forward must advance inside remaining 24,000 bytes of 01.txt"
        );
        assert_eq!(
            viewer.current_index, 0,
            "must NOT jump to 02.txt while 01.txt still has unread pages"
        );
        assert!(viewer.current_row_offset > 0);
        assert!(viewer.current_char_offset > 0);

        // Continue paging through the rest of the shrunk 01.txt until reaching actual EOF -> 02.txt
        let mut steps = 0usize;
        while viewer.current_index == 0 && steps < 200 {
            run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 400.0);
            assert!(viewer.page_forward(&cfg));
            steps += 1;
        }
        assert!(steps >= 2, "24,000 bytes must span multiple pages before EOF");
        assert_eq!(viewer.current_index, 1, "must advance cleanly to 02.txt at real EOF");
        assert_eq!(viewer.current_entry_name(), Some("02.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_window_width_and_font_size_changes_keep_top_sentence_anchored_and_navigation_consistent()
    {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_live_resize_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let txt_path = dir.join("1화.txt");

        let mut long_para = String::new();
        for i in 0..260 {
            long_para.push_str(&format!(
                "Segment {i:03}: keeping the exact reading position anchored across live resizes. "
            ));
        }
        std::fs::write(&txt_path, &long_para).unwrap();

        let (folder, idx) = FolderContainer::open_texts_from_path(&txt_path).unwrap();
        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig {
            reading_mode: TextReadingMode::Paged,
            font_size: 18.0,
            margin_horizontal: 30.0,
            margin_vertical: 20.0,
            max_column_width: 820.0,
            ..TextViewerConfig::default()
        };

        let mut viewer = TextViewerState::default();
        viewer.set_container(Arc::new(folder), idx, TextPosition::default(), cfg.encoding);

        // 1. Render page 1 at 780px -> advance to page 2
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        assert!(viewer.page_forward(&cfg));
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        let orig_row_780 = viewer.current_row_offset;
        let orig_char = viewer.current_char_offset;
        assert!(orig_row_780 > 0);
        assert!(orig_char > 100);

        // Helper verifying the top visible row in the current galley actually CONTAINS `target_char`
        let assert_top_row_contains = |v: &TextViewerState, c: &TextViewerConfig, w: f32, target: usize| {
            let line_px = (c.font_size * c.line_height_multiplier).max(c.font_size + 2.0);
            let font_id = FontId::new(c.font_size, egui_font_family_for(c.font_family));
            let col_w = (w - c.margin_horizontal * 2.0).max(200.0).min(c.max_column_width);
            let galley = layout_line_with_ctx(
                &ctx,
                &long_para,
                &font_id,
                Color32::WHITE,
                c.letter_spacing,
                line_px,
                col_w,
            );
            let row_start = char_offset_for_row(&galley, v.current_row_offset);
            let row_end = row_start + galley.rows[v.current_row_offset].glyphs.len();
            assert!(
                target >= row_start && target < row_end,
                "expected top row {} ([{}..{})) at width={} font={} to contain anchor char {}",
                v.current_row_offset,
                row_start,
                row_end,
                w,
                c.font_size,
                target
            );
        };

        // 2. Shrink live window from 780px -> 510px WITHOUT reopening:
        // top row must advance to the row containing `orig_char` (NOT stay on row 9 / jump backward!)
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        assert!(
            viewer.current_row_offset > orig_row_780,
            "narrowing 780->510 must move to a later wrapped row (orig={orig_row_780}, now={})",
            viewer.current_row_offset
        );
        assert_eq!(viewer.current_char_offset, orig_char);
        assert_top_row_contains(&viewer, &cfg, 510.0, orig_char);

        // 3. Widen back 510px -> 780px -> returns to the EXACT original row with zero drift!
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        assert_eq!(viewer.current_row_offset, orig_row_780);
        assert_eq!(viewer.current_char_offset, orig_char);

        // 4. Increase font size 18pt -> 24pt and shrink back 24pt -> 18pt
        cfg.font_size = 24.0;
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        assert_top_row_contains(&viewer, &cfg, 780.0, orig_char);
        assert_eq!(viewer.current_char_offset, orig_char);

        cfg.font_size = 18.0;
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        assert_eq!(viewer.current_row_offset, orig_row_780);
        assert_eq!(viewer.current_char_offset, orig_char);

        // 5. Resize to 510px, then verify page_forward & page_backward work cleanly in the new layout!
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        let row_at_510 = viewer.current_row_offset;
        assert!(viewer.page_forward(&cfg));
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        assert!(viewer.current_row_offset > row_at_510);

        // Step backward returns right to `row_at_510` (orig_char)
        assert!(viewer.page_backward(&cfg));
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        assert_eq!(viewer.current_row_offset, row_at_510);
        assert_eq!(viewer.current_char_offset, orig_char);

        // Step backward again (empty page_history after resize) moves cleanly backward inside 510px layout!
        assert!(viewer.page_backward(&cfg));
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        assert!(viewer.current_row_offset < row_at_510);
        assert!(viewer.current_char_offset < orig_char);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn viewer_reloads_when_open_local_txt_is_atomically_replaced_by_rename() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_viewer_replace_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("novel.txt");
        let tmp = dir.join("novel.txt.tmp");

        std::fs::write(&path, "B".repeat(19_000)).unwrap();
        let (folder, idx) = FolderContainer::open_texts_from_path(&path).unwrap();
        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig::default();

        let mut viewer = TextViewerState::default();
        viewer.set_container(Arc::new(folder), idx, TextPosition::default(), cfg.encoding);
        run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 420.0);
        assert_eq!(viewer.doc.as_ref().unwrap().total_bytes(), 19_000);

        // Atomically replace via temp write + rename with a 19-byte file
        let replacement = b"replaced 19b text!!";
        assert_eq!(replacement.len(), 19);
        std::fs::write(&tmp, replacement).unwrap();
        std::fs::rename(&tmp, &path).unwrap();

        let actions = run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 420.0);
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, TextViewerAction::Toast(_))),
            "viewer should notify user on external file replacement"
        );
        assert_eq!(viewer.doc.as_ref().unwrap().total_bytes(), 19);
        assert_eq!(
            viewer.window_chunks[0].lines[0].text,
            "replaced 19b text!!"
        );
        assert!(!viewer.page_forward(&cfg), "single-chapter replaced 19-byte file is at EOF");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn archived_txt_zero_copy_open_supports_paging_backward_and_encoding_switch() {
        use hv_vfs::ArchiveContainer;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("kkulpix_arc_txt_zero_copy_{nanos}.zip"));

        // Build a CP949-encoded multi-page novel chapter inside a ZIP archive
        let mut body_utf8 = String::new();
        for i in 0..160 {
            body_utf8.push_str(&format!(
                "[{i:03}] 압축파일 내부 뷁 한글 웹소설 본문 테스트 문장입니다. 제1화 페이지 이동 확인.\n"
            ));
        }
        let body_cp949 = hv_text::encode_for_test_cp949(&body_utf8);

        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }

        fn build_stored_zip(name_raw: &[u8], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let c = crc32(body);
            let len = body.len() as u32;
            let flags: u16 = 1 << 11; // UTF-8 filename flag
            // Local file header
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(name_raw.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_raw);
            out.extend_from_slice(body);
            let cd_off = out.len() as u32;
            // Central directory header
            let mut cd = Vec::new();
            cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&c.to_le_bytes());
            cd.extend_from_slice(&len.to_le_bytes());
            cd.extend_from_slice(&len.to_le_bytes());
            cd.extend_from_slice(&(name_raw.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attr
            cd.extend_from_slice(&0u32.to_le_bytes()); // local header offset
            cd.extend_from_slice(name_raw);
            let cd_sz = cd.len() as u32;
            out.extend_from_slice(&cd);
            // End of central directory
            out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&cd_sz.to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }

        std::fs::write(&zip_path, build_stored_zip("1화.txt".as_bytes(), &body_cp949)).unwrap();

        let archive = ArchiveContainer::open_texts(&zip_path).unwrap();
        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig {
            reading_mode: TextReadingMode::Paged,
            font_size: 18.0,
            margin_horizontal: 30.0,
            margin_vertical: 20.0,
            encoding: TextEncodingPreference::Auto,
            ..TextViewerConfig::default()
        };

        let mut viewer = TextViewerState::default();
        viewer.set_container(Arc::new(archive), 0, TextPosition::default(), cfg.encoding);

        // 1. First page opens & decodes CP949 cleanly
        run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 380.0);
        assert_eq!(viewer.active_encoding(), Some(DetectedEncoding::Cp949));
        assert!(viewer.window_chunks[0].lines[0].text.contains("압축파일 내부 뷁 한글 웹소설"));

        // 2. Page forward -> page backward returns cleanly to byte 0 / row 0
        assert!(viewer.page_forward(&cfg));
        run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 380.0);
        assert!(viewer.current_byte_offset > 0 || viewer.current_row_offset > 0);
        assert!(viewer.page_backward(&cfg));
        run_frame(&ctx, &mut viewer, &mut cfg, 760.0, 380.0);
        assert_eq!(viewer.current_byte_offset, 0);
        assert_eq!(viewer.current_row_offset, 0);

        // 3. Switching encoding preference (`CP949` -> `UTF-8` -> `CP949`) works cleanly on the owned archive buffer
        viewer.apply_encoding_preference(TextEncodingPreference::Utf8);
        assert_eq!(viewer.active_encoding(), Some(DetectedEncoding::Utf8));
        viewer.apply_encoding_preference(TextEncodingPreference::Cp949);
        assert_eq!(viewer.active_encoding(), Some(DetectedEncoding::Cp949));
        assert!(viewer.window_chunks[0].lines[0].text.contains("압축파일 내부 뷁 한글 웹소설"));

        let _ = std::fs::remove_file(&zip_path);
    }

    #[test]
    fn continuous_scroll_live_resize_and_font_changes_keep_top_sentence_anchored_without_drift() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_scroll_resize_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let txt_path = dir.join("1화.txt");

        let mut long_para = String::new();
        for i in 0..320 {
            long_para.push_str(&format!(
                "Scroll segment {i:03}: verifying zero-drift continuous scroll anchor on live resize. "
            ));
        }
        std::fs::write(&txt_path, &long_para).unwrap();

        let (folder, idx) = FolderContainer::open_texts_from_path(&txt_path).unwrap();
        let container: Arc<dyn ImageContainer> = Arc::new(folder);
        let ctx = make_headless_ctx();
        let mut cfg = TextViewerConfig {
            reading_mode: TextReadingMode::ContinuousScroll,
            font_size: 18.0,
            margin_horizontal: 30.0,
            margin_vertical: 20.0,
            max_column_width: 820.0,
            ..TextViewerConfig::default()
        };

        let mut viewer = TextViewerState::default();
        viewer.set_container(
            Arc::clone(&container),
            idx,
            TextPosition::default(),
            cfg.encoding,
        );

        // 1. Scroll down deep into the long newline-less paragraph at 780px
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        viewer.scroll_by_pixels(620.0, &cfg);
        run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
        let orig_row_780 = viewer.current_row_offset;
        let orig_char = viewer.current_char_offset;
        assert!(orig_row_780 > 5);
        assert!(orig_char > 400);

        let assert_top_row_contains = |v: &TextViewerState, c: &TextViewerConfig, w: f32, target: usize| {
            let line_px = (c.font_size * c.line_height_multiplier).max(c.font_size + 2.0);
            let font_id = FontId::new(c.font_size, egui_font_family_for(c.font_family));
            let col_w = (w - c.margin_horizontal * 2.0).max(200.0).min(c.max_column_width);
            let galley = layout_line_with_ctx(
                &ctx,
                &long_para,
                &font_id,
                Color32::WHITE,
                c.letter_spacing,
                line_px,
                col_w,
            );
            let row_start = char_offset_for_row(&galley, v.current_row_offset);
            let row_end = row_start + galley.rows[v.current_row_offset].glyphs.len();
            assert!(
                target >= row_start && target < row_end,
                "expected scroll top row {} ([{}..{})) at width={} font={} to contain anchor char {}",
                v.current_row_offset,
                row_start,
                row_end,
                w,
                c.font_size,
                target
            );
        };

        // 2. Repeatedly resize 780 -> 510 -> 780 -> 510 -> 780: zero backward drift!
        for _ in 0..3 {
            run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
            assert!(viewer.current_row_offset > orig_row_780);
            assert_eq!(viewer.current_char_offset, orig_char);
            assert_top_row_contains(&viewer, &cfg, 510.0, orig_char);

            run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
            assert_eq!(viewer.current_row_offset, orig_row_780);
            assert_eq!(viewer.current_char_offset, orig_char);
        }

        // 3. Repeatedly change font size 18pt -> 24pt -> 18pt: zero drift!
        for _ in 0..2 {
            cfg.font_size = 24.0;
            run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
            assert_eq!(viewer.current_char_offset, orig_char);
            assert_top_row_contains(&viewer, &cfg, 780.0, orig_char);

            cfg.font_size = 18.0;
            run_frame(&ctx, &mut viewer, &mut cfg, 780.0, 420.0);
            assert_eq!(viewer.current_row_offset, orig_row_780);
            assert_eq!(viewer.current_char_offset, orig_char);
        }

        // 4. Subsequent user scroll down & up updates reading position cleanly
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        viewer.scroll_by_pixels(300.0, &cfg);
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        let after_down = viewer.current_position();
        assert!(after_down.char_offset > orig_char);

        viewer.scroll_by_pixels(-180.0, &cfg);
        run_frame(&ctx, &mut viewer, &mut cfg, 510.0, 420.0);
        let after_up = viewer.current_position();
        assert!(after_up.char_offset < after_down.char_offset);

        // 5. Reopening from saved position restores exact Continuous Scroll location cleanly
        let mut restored = TextViewerState::default();
        restored.set_container(Arc::clone(&container), idx, after_up, cfg.encoding);
        run_frame(&ctx, &mut restored, &mut cfg, 510.0, 420.0);
        assert_eq!(restored.current_row_offset, after_up.row_offset);
        assert_eq!(restored.current_char_offset, after_up.char_offset);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
