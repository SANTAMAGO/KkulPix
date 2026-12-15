//! Native macOS PDF Reading Mode HUD, TOC outline sidebar, async `Cmd+F` search panel,
//! and encrypted-PDF password prompt.
//!
//! The actual PDF page rendering, embedded/CJK fonts, vertical writing (`縦書き`), Retina zoom,
//! and text selection/copy are handled by Apple PDFKit's embedded `PDFView` positioned directly
//! inside the `CentralPanel` rect returned by [`PdfViewerState::show`].

use egui::{
    Align2, Color32, CornerRadius, Frame, Margin, Rect, RichText, Sense, Stroke, TextEdit, Vec2,
};
use hv_core::{CjkFontPreference, PdfDisplayMode, PdfFitMode, PdfViewerConfig};
use hv_platform_macos::{
    PdfDestinationPos, PdfDocumentInfo, PdfSearchSnapshot, PdfTextLayerStatus,
};
use std::path::PathBuf;

const TOC_MIN_WIDTH: f32 = 200.0;
const SEARCH_MIN_WIDTH: f32 = 240.0;
const PDF_MIN_CANVAS_WIDTH: f32 = 220.0;

#[derive(Debug, Clone)]
pub struct PdfPasswordPrompt {
    pub path: PathBuf,
    pub display_name: String,
    pub password: String,
    pub error_message: Option<String>,
    pub request_focus: bool,
}

#[derive(Debug, Clone)]
pub enum PdfViewerAction {
    OpenBrowser,
    OpenFileDialog,
    PrevPage,
    NextPage,
    FirstPage,
    LastPage,
    GoToPage(usize),
    GoToDestination(PdfDestinationPos),
    ToggleDisplayMode,
    SetFitMode(PdfFitMode),
    ZoomIn,
    ZoomOut,
    ResetZoom,
    StartSearch(String),
    CancelSearch,
    PrevMatch,
    NextMatch,
    SelectMatch(usize),
    CopySelection,
    SubmitPassword(String),
    CancelPassword,
    AddBookmark,
    OpenBookmarks,
    CycleCjkFont,
    FocusHostView,
    FocusPdfView,
}

#[derive(Default)]
pub struct PdfViewerState {
    pub doc_info: Option<PdfDocumentInfo>,
    pub locked_prompt: Option<PdfPasswordPrompt>,
    pub load_error: Option<String>,
    pub current_page: usize,
    pub current_scale: f32,
    pub page_input: String,
    pub page_input_focused: bool,
    pub show_toc: bool,
    pub show_search: bool,
    pub search_query: String,
    pub search_focused: bool,
    pub focus_search_next: bool,
    pub search_snapshot: PdfSearchSnapshot,
    pub ui_hidden: bool,
}

impl PdfViewerState {
    pub fn has_document(&self) -> bool {
        self.doc_info.is_some()
    }

    pub fn has_modal_overlay(&self) -> bool {
        self.locked_prompt.is_some() || self.load_error.is_some()
    }

    pub fn is_text_input_active(&self) -> bool {
        self.locked_prompt.is_some() || self.search_focused || self.page_input_focused
    }

    pub fn set_opened(&mut self, info: PdfDocumentInfo, initial_page: usize, scale: f32) {
        let clamped = initial_page.min(info.page_count.saturating_sub(1));
        self.doc_info = Some(info);
        self.locked_prompt = None;
        self.load_error = None;
        self.current_page = clamped;
        self.current_scale = scale;
        self.page_input = format!("{}", clamped + 1);
        self.search_snapshot = PdfSearchSnapshot::default();
        self.search_query.clear();
    }

    pub fn set_locked(&mut self, path: PathBuf, display_name: String) {
        self.doc_info = None;
        self.load_error = None;
        self.search_snapshot = PdfSearchSnapshot::default();
        self.locked_prompt = Some(PdfPasswordPrompt {
            path,
            display_name,
            password: String::new(),
            error_message: None,
            request_focus: true,
        });
    }

    pub fn set_error(&mut self, msg: String) {
        self.doc_info = None;
        self.locked_prompt = None;
        self.search_snapshot = PdfSearchSnapshot::default();
        self.load_error = Some(msg);
    }

    pub fn sync_page(&mut self, page_index: usize) {
        let max_page = self
            .doc_info
            .as_ref()
            .map(|d| d.page_count.saturating_sub(1))
            .unwrap_or(0);
        let clamped = page_index.min(max_page);
        if self.current_page != clamped {
            self.current_page = clamped;
            if !self.page_input_focused {
                self.page_input = format!("{}", clamped + 1);
            }
        }
    }

    pub fn open_search_bar(&mut self) {
        self.show_search = true;
        self.focus_search_next = true;
    }

    pub fn close_search_bar(&mut self) {
        self.show_search = false;
        self.search_focused = false;
        self.focus_search_next = false;
    }

    pub fn mark_searchable_text_confirmed(&mut self) {
        if let Some(ref mut info) = self.doc_info {
            info.text_layer_status = PdfTextLayerStatus::ConfirmedPresent;
        }
    }

    /// Renders the PDF viewer HUD bars, optional TOC/Search sidebars, password/error overlays,
    /// and returns `(pdf_canvas_rect, actions)` so the caller can position the embedded native
    /// `PDFView` cleanly inside `pdf_canvas_rect`.
    pub fn show(
        &mut self,
        root_ui: &mut egui::Ui,
        cfg: &mut PdfViewerConfig,
        cjk_pref: CjkFontPreference,
        active_toast: Option<&str>,
    ) -> (Option<Rect>, Vec<PdfViewerAction>) {
        let mut actions = Vec::new();
        let bg_bar = Color32::from_rgb(26, 28, 35);
        let bg_panel = Color32::from_rgb(22, 24, 30);
        let border = Color32::from_rgb(48, 52, 66);
        let accent = Color32::from_rgb(245, 204, 84);
        let muted = Color32::from_rgb(148, 156, 174);
        let width = root_ui.available_width();
        let min_canvas_width = PDF_MIN_CANVAS_WIDTH.min(width * 0.4);
        let sidebar_budget = width - min_canvas_width;
        let single_sidebar = sidebar_budget < TOC_MIN_WIDTH + SEARCH_MIN_WIDTH;

        if !self.ui_hidden {
            self.show_top_bar(
                root_ui,
                cfg,
                cjk_pref,
                single_sidebar,
                bg_bar,
                border,
                accent,
                &mut actions,
            );
            // Fixed-height status strip sits at the very bottom edge (below the bottom navigation
            // bar and completely outside the native PDFView canvas), so appearing/disappearing
            // notifications never overlap PDFView and never change the PDF viewport size.
            self.show_status_bar(root_ui, active_toast, bg_bar, border, accent, muted);
            self.show_bottom_bar(root_ui, bg_bar, border, accent, muted, &mut actions);
        }

        if self.doc_info.is_some() && !self.has_modal_overlay() {
            if single_sidebar && self.show_search {
                // Keep active searches when a resize leaves room for a single sidebar.
                self.show_toc = false;
            }
            if self.show_toc {
                let max_width = if self.show_search {
                    sidebar_budget - SEARCH_MIN_WIDTH
                } else {
                    sidebar_budget
                };
                self.show_toc_sidebar(
                    root_ui, max_width, bg_panel, border, accent, muted, &mut actions,
                );
            }
            if self.show_search {
                let max_width = (root_ui.available_width() - min_canvas_width).max(0.0);
                self.show_search_sidebar(
                    root_ui, max_width, bg_panel, border, accent, muted, &mut actions,
                );
            }
        }

        // Central PDF Canvas (either shows password/error UI, or reserves exact rect for native PDFView)
        let mut canvas_rect: Option<Rect> = None;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(Color32::from_rgb(32, 34, 40)).inner_margin(Margin::ZERO))
            .show(root_ui, |ui| {
                let rect = ui.max_rect();
                if let Some(ref err) = self.load_error.clone() {
                    ui.centered_and_justified(|ui| {
                        Frame::new()
                            .fill(Color32::from_rgb(32, 24, 28))
                            .stroke(Stroke::new(1.2, Color32::from_rgb(148, 68, 74)))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::same(22))
                            .show(ui, |ui| {
                                ui.set_max_width(440.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("PDF 파일을 열 수 없습니다")
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::from_rgb(255, 168, 168)),
                                    );
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(err)
                                            .size(13.0)
                                            .color(Color32::from_rgb(224, 228, 236)),
                                    );
                                    ui.add_space(16.0);
                                    ui.horizontal(|ui| {
                                        if ui.button("다른 파일 열기 (Cmd+O)").clicked() {
                                            actions.push(PdfViewerAction::OpenFileDialog);
                                        }
                                        if ui.button("브라우저로 돌아가기 (F)").clicked() {
                                            actions.push(PdfViewerAction::OpenBrowser);
                                        }
                                    });
                                });
                            });
                    });
                } else if self.locked_prompt.is_some() {
                    self.show_password_overlay(ui, accent, &mut actions);
                } else if self.doc_info.is_some() {
                    canvas_rect = Some(rect);
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("열려 있는 PDF 문서가 없습니다.")
                                .size(15.0)
                                .color(muted),
                        );
                    });
                }
            });

        (canvas_rect, actions)
    }

    #[allow(clippy::too_many_arguments)]
    fn show_top_bar(
        &mut self,
        root_ui: &mut egui::Ui,
        cfg: &mut PdfViewerConfig,
        cjk_pref: CjkFontPreference,
        single_sidebar: bool,
        bg_bar: Color32,
        border: Color32,
        accent: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let compact = root_ui.available_width() < 1120.0;
        egui::Panel::top("hv_pdf_top_bar")
            .default_size(42.0)
            .min_size(42.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(bg_bar)
                    .stroke(Stroke::new(1.0, border))
                    .inner_margin(Margin::symmetric(10, 6)),
            )
            .show(root_ui, |ui| {
                if compact {
                    ui.horizontal_wrapped(|ui| self.show_document_controls(ui, accent, actions));
                    ui.horizontal_wrapped(|ui| {
                        self.show_reading_controls(ui, cfg, cjk_pref, single_sidebar, actions);
                    });
                } else {
                    ui.horizontal_centered(|ui| {
                        self.show_document_controls(ui, accent, actions);
                        ui.separator();
                        self.show_reading_controls(ui, cfg, cjk_pref, single_sidebar, actions);
                    });
                }
            });
    }

    fn show_document_controls(
        &mut self,
        ui: &mut egui::Ui,
        accent: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let doc_title = self
            .doc_info
            .as_ref()
            .map(|d| d.title.clone())
            .or_else(|| self.locked_prompt.as_ref().map(|p| p.display_name.clone()))
            .unwrap_or_else(|| "PDF".to_string());
        let page_count = self.doc_info.as_ref().map(|d| d.page_count).unwrap_or(0);
        let allows_copying = self
            .doc_info
            .as_ref()
            .map(|d| d.allows_copying)
            .unwrap_or(true);
        if ui
            .button(RichText::new("← Browser").size(12.0))
            .on_hover_text("파일 브라우저로 돌아가기 (F)")
            .clicked()
        {
            actions.push(PdfViewerAction::OpenBrowser);
        }

        ui.separator();

        // PDF badge + Title
        Frame::new()
            .fill(Color32::from_rgb(176, 52, 56))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(5, 1))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("PDF")
                        .size(10.0)
                        .strong()
                        .color(Color32::WHITE),
                );
            });

        ui.scope(|ui| {
            ui.set_max_width(ui.available_width().min(180.0));
            ui.add(
                egui::Label::new(
                    RichText::new(&doc_title)
                        .size(13.0)
                        .strong()
                        .color(Color32::from_rgb(236, 240, 248)),
                )
                .truncate(),
            )
            .on_hover_text(&doc_title);
        });

        if !allows_copying {
            Frame::new()
                .fill(Color32::from_rgb(92, 54, 34))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(5, 1))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("복사 제한")
                            .size(10.0)
                            .color(Color32::from_rgb(255, 210, 148)),
                    );
                })
                .response
                .on_hover_text("이 PDF 문서의 권한 설정으로 텍스트 복사가 제한되어 있습니다.");
        }

        // Page jump box
        if page_count > 0 {
            ui.separator();
            let edit = ui.add(
                TextEdit::singleline(&mut self.page_input)
                    .desired_width(42.0)
                    .align(egui::Align2::CENTER_CENTER),
            );
            if edit.gained_focus() {
                actions.push(PdfViewerAction::FocusHostView);
            }
            self.page_input_focused = edit.has_focus();
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Ok(p) = self.page_input.trim().parse::<usize>()
                    && p >= 1
                {
                    let clamped = (p - 1).min(page_count.saturating_sub(1));
                    self.page_input = format!("{}", clamped + 1);
                    actions.push(PdfViewerAction::GoToPage(clamped));
                } else {
                    self.page_input = format!("{}", self.current_page + 1);
                }
                actions.push(PdfViewerAction::FocusPdfView);
            }
            ui.label(
                RichText::new(format!("/ {page_count}"))
                    .size(12.0)
                    .color(accent),
            );
        }
    }

    fn show_reading_controls(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &PdfViewerConfig,
        cjk_pref: CjkFontPreference,
        single_sidebar: bool,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let toc_count = self.doc_info.as_ref().map(|d| d.toc.len()).unwrap_or(0);
        // Paged vs Continuous Scroll toggle
        let mode_label = match cfg.display_mode {
            PdfDisplayMode::Paged => "페이지 보기",
            PdfDisplayMode::ContinuousScroll => "연속 스크롤",
        };
        if ui
            .button(RichText::new(mode_label).size(11.5))
            .on_hover_text("PDF 표시 방식 전환: 페이지 넘김 ↔ 연속 스크롤 (M)")
            .clicked()
        {
            actions.push(PdfViewerAction::ToggleDisplayMode);
        }

        if ui
            .selectable_label(
                cfg.fit_mode == PdfFitMode::FitPage,
                RichText::new("페이지 맞춤").size(11.5),
            )
            .clicked()
        {
            actions.push(PdfViewerAction::SetFitMode(PdfFitMode::FitPage));
        }
        if ui
            .selectable_label(
                cfg.fit_mode == PdfFitMode::FitWidth,
                RichText::new("너비 맞춤").size(11.5),
            )
            .clicked()
        {
            actions.push(PdfViewerAction::SetFitMode(PdfFitMode::FitWidth));
        }

        // Zoom controls (independent from TXT font size!)
        if ui
            .button(RichText::new("−").size(12.5).strong())
            .on_hover_text("축소 (Cmd+-)")
            .clicked()
        {
            actions.push(PdfViewerAction::ZoomOut);
        }
        let zoom_pct = (self.current_scale * 100.0).round().max(1.0) as u32;
        if ui
            .button(RichText::new(format!("{zoom_pct}%")).size(11.5))
            .on_hover_text("확대/축소 초기화 (Cmd+0)")
            .clicked()
        {
            actions.push(PdfViewerAction::ResetZoom);
        }
        if ui
            .button(RichText::new("+").size(12.5).strong())
            .on_hover_text("확대 (Cmd+=)")
            .clicked()
        {
            actions.push(PdfViewerAction::ZoomIn);
        }
        ui.separator();

        let toc_label = if toc_count > 0 {
            format!("☰ 목차 ({toc_count})")
        } else {
            "☰ 목차".to_string()
        };
        if ui
            .selectable_label(self.show_toc, RichText::new(toc_label).size(12.0))
            .on_hover_text("PDF 목차(Outline) 사이드바 열기/닫기")
            .clicked()
        {
            self.show_toc = !self.show_toc;
            if single_sidebar && self.show_toc && self.show_search {
                self.close_search_bar();
                actions.push(PdfViewerAction::CancelSearch);
                actions.push(PdfViewerAction::FocusPdfView);
            }
        }

        if ui
            .selectable_label(self.show_search, RichText::new("검색").size(12.0))
            .on_hover_text("PDF 본문 검색 (Cmd+F)")
            .clicked()
        {
            if self.show_search {
                self.close_search_bar();
                actions.push(PdfViewerAction::CancelSearch);
                actions.push(PdfViewerAction::FocusPdfView);
            } else {
                self.open_search_bar();
                actions.push(PdfViewerAction::FocusHostView);
            }
        }

        if ui
            .button(RichText::new("★ 북마크").size(12.0))
            .on_hover_text("현재 페이지/위치 북마크 저장 (B) / 목록 (F3)")
            .clicked()
        {
            actions.push(PdfViewerAction::AddBookmark);
        }

        // CJK UI font preference switcher
        if ui
            .button(RichText::new(format!("CJK: {}", cjk_pref.short_label())).size(11.5))
            .on_hover_text(format!(
                "CJK UI/텍스트 글꼴 우선 언어 전환 (현재: {})",
                cjk_pref.label()
            ))
            .clicked()
        {
            actions.push(PdfViewerAction::CycleCjkFont);
        }
    }

    fn show_status_bar(
        &self,
        root_ui: &mut egui::Ui,
        active_toast: Option<&str>,
        bg_bar: Color32,
        border: Color32,
        accent: Color32,
        muted: Color32,
    ) {
        let single_line_toast = active_toast
            .map(|t| t.replace(['\r', '\n'], " "))
            .filter(|t| !t.trim().is_empty());
        let bg_fill = if single_line_toast.is_some() {
            Color32::from_rgb(33, 37, 48)
        } else {
            bg_bar
        };
        let stroke_color = if single_line_toast.is_some() {
            Color32::from_rgb(86, 98, 126)
        } else {
            border
        };

        egui::Panel::bottom("hv_pdf_status_bar")
            .exact_size(26.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(bg_fill)
                    .stroke(Stroke::new(1.0, stroke_color))
                    .inner_margin(Margin::symmetric(12, 3)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(ref text) = single_line_toast {
                        Frame::new()
                            .fill(Color32::from_rgb(76, 62, 26))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(5, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("알림")
                                        .size(10.5)
                                        .strong()
                                        .color(accent),
                                );
                            });
                        ui.add(
                            egui::Label::new(
                                RichText::new(text)
                                    .size(12.0)
                                    .strong()
                                    .color(Color32::from_rgb(245, 247, 252)),
                            )
                            .truncate(),
                        )
                        .on_hover_text(text);
                    } else {
                        let shortcuts =
                            "Cmd+F 검색 · Cmd+± 확대/축소 · B 북마크 · F3 북마크 목록 · F 브라우저";
                        ui.add(
                            egui::Label::new(RichText::new(shortcuts).size(11.0).color(muted))
                                .truncate(),
                        )
                        .on_hover_text(shortcuts);
                    }
                });
            });
    }

    fn show_bottom_bar(
        &mut self,
        root_ui: &mut egui::Ui,
        bg_bar: Color32,
        border: Color32,
        accent: Color32,
        muted: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let page_count = self.doc_info.as_ref().map(|d| d.page_count).unwrap_or(0);
        let allows_copying = self
            .doc_info
            .as_ref()
            .map(|d| d.allows_copying)
            .unwrap_or(true);

        egui::Panel::bottom("hv_pdf_bottom_bar")
            .default_size(38.0)
            .min_size(38.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(bg_bar)
                    .stroke(Stroke::new(1.0, border))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let has_prev = self.current_page > 0;
                    let has_next = page_count > 0 && self.current_page + 1 < page_count;

                    if ui
                        .add_enabled(has_prev, egui::Button::new(RichText::new("◀ 이전").size(12.0)))
                        .clicked()
                    {
                        actions.push(PdfViewerAction::PrevPage);
                    }
                    if ui
                        .add_enabled(has_next, egui::Button::new(RichText::new("다음 ▶").size(12.0)))
                        .clicked()
                    {
                        actions.push(PdfViewerAction::NextPage);
                    }

                    if page_count > 1 {
                        ui.separator();
                        let mut page_one_based = (self.current_page + 1) as u32;
                        let max_p = page_count as u32;
                        let slider_w = (ui.available_width() - 360.0).clamp(110.0, 480.0);
                        let resp = ui.add_sized(
                            [slider_w, 18.0],
                            egui::Slider::new(&mut page_one_based, 1..=max_p)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        if resp.changed() {
                            let target = (page_one_based as usize).saturating_sub(1);
                            self.current_page = target;
                            self.page_input = format!("{}", target + 1);
                            actions.push(PdfViewerAction::GoToPage(target));
                        }
                    }

                    if page_count > 0 {
                        ui.label(
                            RichText::new(format!("p. {} / {}", self.current_page + 1, page_count))
                                .size(12.0)
                                .strong()
                                .color(accent),
                        );
                    }

                    self.show_footer_actions(ui, allows_copying, page_count, muted, actions);
                });
            });
    }

    fn show_footer_actions(
        &self,
        ui: &mut egui::Ui,
        allows_copying: bool,
        page_count: usize,
        muted: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        if ui
            .button(RichText::new("북마크 목록").size(11.5))
            .on_hover_text("저장된 북마크 및 마지막 읽은 위치 열기 (F3)")
            .clicked()
        {
            actions.push(PdfViewerAction::OpenBookmarks);
        }

        let copy_label = if allows_copying {
            RichText::new("복사 (Cmd+C)").size(11.5)
        } else {
            RichText::new("복사 (Cmd+C)").size(11.5).color(muted)
        };
        let copy_btn = ui.add_enabled(page_count > 0, egui::Button::new(copy_label));
        let copy_btn = if !allows_copying {
            copy_btn.on_hover_text("이 PDF는 권한 설정으로 텍스트 복사가 제한되어 있습니다.")
        } else {
            copy_btn.on_hover_text("선택한 PDF 텍스트를 클립보드로 복사")
        };
        if copy_btn.clicked() {
            actions.push(PdfViewerAction::CopySelection);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_toc_sidebar(
        &mut self,
        root_ui: &mut egui::Ui,
        max_width: f32,
        bg_panel: Color32,
        border: Color32,
        accent: Color32,
        muted: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let toc = self
            .doc_info
            .as_ref()
            .map(|d| d.toc.clone())
            .unwrap_or_default();

        let max_width = max_width.min(380.0);
        egui::Panel::left("hv_pdf_toc_sidebar")
            .default_size(260.0_f32.min(max_width))
            .size_range(TOC_MIN_WIDTH.min(max_width)..=max_width)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(bg_panel)
                    .stroke(Stroke::new(1.0, border))
                    .inner_margin(Margin::same(10)),
            )
            .show(root_ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("목차 (TOC)")
                            .size(13.5)
                            .strong()
                            .color(accent),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("닫기").clicked() {
                            self.show_toc = false;
                        }
                    });
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                if toc.is_empty() {
                    ui.label(
                        RichText::new("이 PDF에는 내장 목차(Outline)가 없습니다.")
                            .size(12.5)
                            .color(muted),
                    );
                    return;
                }

                egui::ScrollArea::vertical()
                    .id_salt("hv_pdf_toc_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for item in &toc {
                            let indent = (item.depth.min(6) as f32) * 14.0;
                            let is_current = item.page_index == Some(self.current_page);
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 26.0),
                                Sense::click(),
                            );
                            let painter = ui.painter();
                            if is_current {
                                painter.rect_filled(
                                    rect,
                                    CornerRadius::same(5),
                                    Color32::from_rgb(56, 48, 26),
                                );
                            } else if resp.hovered() {
                                painter.rect_filled(
                                    rect,
                                    CornerRadius::same(5),
                                    Color32::from_rgb(36, 39, 50),
                                );
                            }

                            let text_color = if is_current {
                                accent
                            } else if item.page_index.is_some() {
                                Color32::from_rgb(228, 232, 240)
                            } else {
                                muted
                            };
                            painter.text(
                                egui::pos2(rect.min.x + 6.0 + indent, rect.center().y),
                                Align2::LEFT_CENTER,
                                &item.title,
                                egui::FontId::proportional(12.5),
                                text_color,
                            );

                            if let Some(p_idx) = item.page_index {
                                painter.text(
                                    egui::pos2(rect.max.x - 6.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    format!("{}", p_idx + 1),
                                    egui::FontId::monospace(11.0),
                                    muted,
                                );
                                if resp.clicked() {
                                    if let (Some(x), Some(y)) = (item.dest_x, item.dest_y) {
                                        actions.push(PdfViewerAction::GoToDestination(
                                            PdfDestinationPos {
                                                page_index: p_idx,
                                                x,
                                                y,
                                            },
                                        ));
                                    } else {
                                        actions.push(PdfViewerAction::GoToPage(p_idx));
                                    }
                                }
                            }
                        }
                    });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_search_sidebar(
        &mut self,
        root_ui: &mut egui::Ui,
        max_width: f32,
        bg_panel: Color32,
        border: Color32,
        accent: Color32,
        muted: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let text_layer_status = self
            .doc_info
            .as_ref()
            .map(|d| d.text_layer_status)
            .unwrap_or(PdfTextLayerStatus::ConfirmedPresent);

        let max_width = max_width.min(420.0);
        egui::Panel::right("hv_pdf_search_sidebar")
            .default_size(295.0_f32.min(max_width))
            .size_range(SEARCH_MIN_WIDTH.min(max_width)..=max_width)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(bg_panel)
                    .stroke(Stroke::new(1.0, border))
                    .inner_margin(Margin::same(10)),
            )
            .show(root_ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("PDF 검색 (Cmd+F)")
                            .size(13.5)
                            .strong()
                            .color(accent),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("닫기").clicked() {
                            self.close_search_bar();
                            actions.push(PdfViewerAction::CancelSearch);
                            actions.push(PdfViewerAction::FocusPdfView);
                        }
                    });
                });

                ui.add_space(6.0);

                // Search input row
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.search_query)
                            .hint_text("검색어 입력 (한글/日/中/Eng)...")
                            .desired_width(ui.available_width() - 62.0),
                    );
                    if self.focus_search_next {
                        resp.request_focus();
                        self.focus_search_next = false;
                    }
                    if resp.gained_focus() {
                        actions.push(PdfViewerAction::FocusHostView);
                    }
                    self.search_focused = resp.has_focus();

                    let enter_pressed =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let shift_held = ui.input(|i| i.modifiers.shift);

                    if ui.button("검색").clicked() || enter_pressed {
                        let q = self.search_query.trim().to_string();
                        if !q.is_empty() {
                            if enter_pressed
                                && !self.search_snapshot.in_progress
                                && self.search_snapshot.query == q
                                && !self.search_snapshot.matches.is_empty()
                            {
                                if shift_held {
                                    actions.push(PdfViewerAction::PrevMatch);
                                } else {
                                    actions.push(PdfViewerAction::NextMatch);
                                }
                            } else {
                                actions.push(PdfViewerAction::StartSearch(q));
                            }
                        }
                    }
                });

                if self.search_snapshot.matches.is_empty() {
                    match text_layer_status {
                        PdfTextLayerStatus::ConfirmedPresent => {}
                        PdfTextLayerStatus::ConfirmedAbsentAllPages => {
                            ui.add_space(8.0);
                            Frame::new()
                                .fill(Color32::from_rgb(56, 44, 24))
                                .stroke(Stroke::new(1.0, Color32::from_rgb(168, 128, 52)))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(
                                            "검색 가능한 텍스트 레이어가 없습니다 (스캔본/이미지 PDF).",
                                        )
                                        .size(12.0)
                                        .color(Color32::from_rgb(255, 224, 148)),
                                    );
                                });
                        }
                        PdfTextLayerStatus::UnverifiedSampleEmpty {
                            sampled_pages,
                            total_pages,
                        } => {
                            ui.add_space(8.0);
                            Frame::new()
                                .fill(Color32::from_rgb(32, 38, 52))
                                .stroke(Stroke::new(1.0, Color32::from_rgb(76, 98, 138)))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "표본 {sampled_pages}/{total_pages}쪽에서는 텍스트가 확인되지 않았습니다. 검색 시 전체 페이지를 확인합니다."
                                        ))
                                        .size(11.5)
                                        .color(Color32::from_rgb(198, 214, 242)),
                                    );
                                });
                        }
                    }
                }

                ui.add_space(6.0);

                // Status & Prev/Next controls
                let total = self.search_snapshot.matches.len();
                ui.horizontal(|ui| {
                    if self.search_snapshot.in_progress {
                        ui.label(
                            RichText::new(format!("검색 중... ({total}건)"))
                                .size(12.0)
                                .color(accent),
                        );
                        if ui.button("중단").clicked() {
                            actions.push(PdfViewerAction::CancelSearch);
                        }
                    } else if self.search_snapshot.finished {
                        if total == 0 {
                            ui.label(
                                RichText::new("일치하는 결과가 없습니다.")
                                    .size(12.0)
                                    .color(muted),
                            );
                        } else {
                            let cur = self.search_snapshot.current_match.map(|i| i + 1).unwrap_or(0);
                            ui.label(
                                RichText::new(format!("{cur} / {total}건"))
                                    .size(12.0)
                                    .strong()
                                    .color(accent),
                            );
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(total > 0, egui::Button::new("▼ 다음"))
                            .clicked()
                        {
                            actions.push(PdfViewerAction::NextMatch);
                        }
                        if ui
                            .add_enabled(total > 0, egui::Button::new("▲ 이전"))
                            .clicked()
                        {
                            actions.push(PdfViewerAction::PrevMatch);
                        }
                    });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                // Match results list
                let matches = self.search_snapshot.matches.clone();
                let current_match = self.search_snapshot.current_match;

                egui::ScrollArea::vertical()
                    .id_salt("hv_pdf_search_results_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (idx, m) in matches.iter().enumerate() {
                            let is_cur = current_match == Some(idx);
                            let bg = if is_cur {
                                Color32::from_rgb(56, 48, 26)
                            } else {
                                Color32::from_rgb(30, 32, 41)
                            };
                            let stroke = if is_cur {
                                Stroke::new(1.0, accent)
                            } else {
                                Stroke::new(1.0, Color32::from_rgb(46, 50, 64))
                            };
                            let resp = Frame::new()
                                .fill(bg)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!("p. {}", m.page_label))
                                            .size(11.0)
                                            .strong()
                                            .color(accent),
                                    );
                                    ui.label(
                                        RichText::new(&m.snippet)
                                            .size(12.0)
                                            .color(Color32::from_rgb(228, 232, 240)),
                                    );
                                })
                                .response
                                .interact(Sense::click());
                            if resp.clicked() {
                                actions.push(PdfViewerAction::SelectMatch(idx));
                            }
                            ui.add_space(4.0);
                        }
                    });
            });
    }

    fn show_password_overlay(
        &mut self,
        ui: &mut egui::Ui,
        accent: Color32,
        actions: &mut Vec<PdfViewerAction>,
    ) {
        let mut submit_pw: Option<String> = None;
        let mut cancel = false;

        ui.centered_and_justified(|ui| {
            Frame::new()
                .fill(Color32::from_rgb(26, 28, 36))
                .stroke(Stroke::new(1.2, Color32::from_rgb(84, 90, 114)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(22))
                .show(ui, |ui| {
                    ui.set_width(400.0);
                    if let Some(ref mut prompt) = self.locked_prompt {
                        ui.label(
                            RichText::new("암호로 보호된 PDF")
                                .size(16.0)
                                .strong()
                                .color(accent),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "'{}' 문서를 열려면 암호를 입력하세요.\n(암호는 저장되거나 로그에 기록되지 않습니다.)",
                                prompt.display_name
                            ))
                            .size(12.5)
                            .color(Color32::from_rgb(212, 218, 230)),
                        );
                        ui.add_space(12.0);

                        let resp = ui.add(
                            TextEdit::singleline(&mut prompt.password)
                                .password(true)
                                .hint_text("PDF 암호 입력...")
                                .desired_width(ui.available_width()),
                        );
                        if prompt.request_focus {
                            resp.request_focus();
                            prompt.request_focus = false;
                            actions.push(PdfViewerAction::FocusHostView);
                        }
                        if resp.changed() {
                            prompt.error_message = None;
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit_pw = Some(std::mem::take(&mut prompt.password));
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            prompt.password.clear();
                            cancel = true;
                        }

                        if let Some(ref err) = prompt.error_message {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(err)
                                    .size(12.0)
                                    .color(Color32::from_rgb(255, 148, 148)),
                            );
                        }

                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("잠금 해제").clicked() {
                                        submit_pw = Some(std::mem::take(&mut prompt.password));
                                    }
                                    if ui.button("취소").clicked() {
                                        prompt.password.clear();
                                        cancel = true;
                                    }
                                },
                            );
                        });
                    }
                });
        });

        if cancel {
            self.locked_prompt = None;
            actions.push(PdfViewerAction::CancelPassword);
        } else if let Some(pw) = submit_pw {
            actions.push(PdfViewerAction::SubmitPassword(pw));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened_viewer(title: String) -> PdfViewerState {
        let mut viewer = PdfViewerState::default();
        viewer.set_opened(
            PdfDocumentInfo {
                path: PathBuf::from("poster.pdf"),
                title,
                page_count: 220,
                allows_copying: false,
                text_layer_status: PdfTextLayerStatus::ConfirmedPresent,
                toc: Vec::new(),
            },
            0,
            1.0,
        );
        viewer
    }

    fn draw_pdf_viewer(
        ctx: &egui::Context,
        viewer: &mut PdfViewerState,
        cfg: &mut PdfViewerConfig,
        width: f32,
        active_toast: Option<&str>,
        events: Vec<egui::Event>,
    ) -> (Rect, egui::FullOutput, Vec<PdfViewerAction>) {
        let mut canvas = None;
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(width, 872.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                (canvas, actions) = viewer.show(ui, cfg, CjkFontPreference::Korean, active_toast);
            },
        );
        output.textures_delta.clear();
        (
            canvas.expect("the open document should have a PDF canvas"),
            output,
            actions,
        )
    }

    fn text_rect(output: &egui::FullOutput, text: &str) -> Rect {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text() == text => {
                    Some(Rect::from_min_size(label.pos, label.galley.size()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text: {text}"))
    }

    fn text_rect_starting_with(output: &egui::FullOutput, prefix: &str) -> (bool, Rect) {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(label) if label.galley.text().starts_with(prefix) => Some((
                    label.galley.elided,
                    Rect::from_min_size(label.pos, label.galley.size()),
                )),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text starting with: {prefix}"))
    }

    fn click_point(
        ctx: &egui::Context,
        viewer: &mut PdfViewerState,
        cfg: &mut PdfViewerConfig,
        width: f32,
        active_toast: Option<&str>,
        pos: egui::Pos2,
    ) -> (Rect, egui::FullOutput, Vec<PdfViewerAction>) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw_pdf_viewer(
            ctx,
            viewer,
            cfg,
            width,
            active_toast,
            vec![egui::Event::PointerMoved(pos), button(true)],
        );
        draw_pdf_viewer(ctx, viewer, cfg, width, active_toast, vec![button(false)])
    }

    #[test]
    fn narrow_window_toolbars_leave_room_for_the_pdf_canvas() {
        let ctx = egui::Context::default();
        let mut viewer = opened_viewer("A long PDF title ".repeat(16));
        let mut cfg = PdfViewerConfig::default();

        for width in [500.0, 400.0] {
            let (canvas, _, _) =
                draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, width, None, vec![]);
            assert!(canvas.width() >= width - 1.0, "{canvas:?}");
            assert!(canvas.min.y < 160.0, "{canvas:?}");
            assert!(canvas.height() > 650.0, "{canvas:?}");
        }
    }

    #[test]
    fn zoom_and_footer_order_and_natural_title_width_match_at_both_window_widths() {
        let ctx = egui::Context::default();
        let mut viewer = opened_viewer("a.pdf".into());
        let mut cfg = PdfViewerConfig::default();
        viewer.current_scale = 0.001;

        for width in [1280.0, 920.0, 400.0] {
            let (_, output, _) =
                draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, width, None, vec![]);
            let minus = text_rect(&output, "−");
            let percent = text_rect(&output, "1%");
            let plus = text_rect(&output, "+");
            assert!(minus.max.x < percent.min.x && percent.max.x < plus.min.x);
            let bookmarks = text_rect(&output, "북마크 목록");
            let copy = text_rect(&output, "복사 (Cmd+C)");
            assert!(bookmarks.max.x < copy.min.x);
            let title = text_rect(&output, "a.pdf");
            let badge = text_rect(&output, "PDF");
            assert!((0.0..24.0).contains(&(title.min.x - badge.max.x)));
        }
    }

    #[test]
    fn sidebars_leave_a_pdf_canvas_and_switch_to_one_panel_in_a_narrow_window() {
        let ctx = egui::Context::default();
        let mut viewer = opened_viewer("a.pdf".into());
        let mut cfg = PdfViewerConfig::default();
        viewer.show_toc = true;
        viewer.open_search_bar();

        let (canvas, _, _) = draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, 680.0, None, vec![]);
        assert!(viewer.show_toc && viewer.show_search);
        assert!(canvas.min.x >= TOC_MIN_WIDTH && canvas.max.x <= 680.0 - SEARCH_MIN_WIDTH);
        assert!(canvas.width() >= PDF_MIN_CANVAS_WIDTH - 1.0, "{canvas:?}");

        let (canvas, output, _) = draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, 440.0, None, vec![]);
        assert!(!viewer.show_toc && viewer.show_search);
        assert_eq!(canvas.min.x, 0.0);
        assert!(canvas.width() >= 175.0, "{canvas:?}");

        let toc = text_rect(&output, "☰ 목차").center();
        let (canvas, _, actions) = click_point(&ctx, &mut viewer, &mut cfg, 440.0, None, toc);
        assert!(viewer.show_toc && !viewer.show_search);
        assert!(!viewer.search_focused);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, PdfViewerAction::CancelSearch))
        );
        assert!(canvas.min.x > 0.0 && canvas.width() >= 175.0, "{canvas:?}");
    }

    #[test]
    fn pdf_notifications_stay_outside_canvas_without_shifting_viewport_and_keep_buttons_clickable()
    {
        let ctx = egui::Context::default();
        let mut cfg = PdfViewerConfig::default();

        let long_open_toast = format!(
            "PDF 열기: {} (220쪽)",
            "매우_긴_한글_일본어_중국어_문서_제목_테스트_".repeat(12)
        );
        let copy_toast = "복사할 텍스트가 선택되지 않았습니다";
        let fit_toast = "PDF 확대: 너비 맞춤";

        // Check all three required window configurations:
        // 1) 440pt narrow window + Search sidebar
        // 2) 680pt window + TOC & Search sidebars simultaneously
        // 3) 1280pt standard window
        for (label, width, show_toc, show_search) in [
            ("440pt+search", 440.0, false, true),
            ("680pt+toc+search", 680.0, true, true),
            ("1280pt-normal", 1280.0, false, false),
        ] {
            let mut viewer = opened_viewer("a.pdf".into());
            viewer.show_toc = show_toc;
            if show_search {
                viewer.open_search_bar();
            }

            // Settle initial egui wrapped panel layout (2 warm-up frames)
            for _ in 0..2 {
                let _ = draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, width, None, vec![]);
            }
            let (canvas_idle, _, _) =
                draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, width, None, vec![]);
            let (canvas_idle_2, _, _) =
                draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, width, None, vec![]);
            assert_eq!(
                canvas_idle, canvas_idle_2,
                "{label}: idle canvas should be stable"
            );

            for (toast_name, toast_text, prefix) in [
                ("long_open", long_open_toast.as_str(), "PDF 열기:"),
                ("copy", copy_toast, "복사할 텍스트가"),
                ("fit_mode", fit_toast, "PDF 확대:"),
            ] {
                let (canvas_with_toast, output, _) = draw_pdf_viewer(
                    &ctx,
                    &mut viewer,
                    &mut cfg,
                    width,
                    Some(toast_text),
                    vec![],
                );
                // Viewport rect MUST NOT shift by even a fraction of a point when a toast appears!
                assert_eq!(
                    canvas_with_toast, canvas_idle,
                    "{label}/{toast_name}: canvas shifted when toast appeared"
                );

                let badge_rect = text_rect(&output, "알림");
                let (elided, msg_rect) = text_rect_starting_with(&output, prefix);

                // Notification must lie strictly BELOW the PDFView canvas (zero overlap!)
                assert!(
                    !badge_rect.intersects(canvas_with_toast),
                    "{label}/{toast_name}: badge overlapped canvas"
                );
                assert!(
                    !msg_rect.intersects(canvas_with_toast),
                    "{label}/{toast_name}: toast text overlapped canvas"
                );
                assert!(
                    msg_rect.min.y >= canvas_with_toast.max.y,
                    "{label}/{toast_name}: toast must sit below PDFView canvas"
                );
                assert!(
                    msg_rect.max.x <= width + 1.0,
                    "{label}/{toast_name}: toast overflowed window width {width}: {msg_rect:?}"
                );
                if toast_name == "long_open" {
                    assert!(
                        elided,
                        "{label}: long filename toast should be ellipsized"
                    );
                }

                // Toolbar buttons (FitWidth & Copy) remain clickable while a toast is active
                let fit_w_pos = text_rect(&output, "너비 맞춤").center();
                let (_, _, fit_actions) = click_point(
                    &ctx,
                    &mut viewer,
                    &mut cfg,
                    width,
                    Some(toast_text),
                    fit_w_pos,
                );
                assert!(
                    fit_actions
                        .iter()
                        .any(|a| matches!(a, PdfViewerAction::SetFitMode(PdfFitMode::FitWidth))),
                    "{label}/{toast_name}: FitWidth button click failed"
                );

                let copy_pos = text_rect(&output, "복사 (Cmd+C)").center();
                let (_, _, copy_actions) = click_point(
                    &ctx,
                    &mut viewer,
                    &mut cfg,
                    width,
                    Some(toast_text),
                    copy_pos,
                );
                assert!(
                    copy_actions
                        .iter()
                        .any(|a| matches!(a, PdfViewerAction::CopySelection)),
                    "{label}/{toast_name}: Copy button click failed (even when allows_copying=false)"
                );
            }

            // Clearing the toast must restore the EXACT same canvas rect (zero jump on dismiss!)
            let (canvas_after_clear, _, _) =
                draw_pdf_viewer(&ctx, &mut viewer, &mut cfg, width, None, vec![]);
            assert_eq!(
                canvas_after_clear, canvas_idle,
                "{label}: canvas shifted when toast disappeared"
            );
        }
    }
}
