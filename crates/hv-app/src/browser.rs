use crate::app::UserEvent;
use egui::{
    Color32, ColorImage, CornerRadius, Frame, Margin, RichText, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use hv_vfs::{
    ArchiveFormat, BrowserEntry, BrowserEntryKind, BrowserSort, DEFAULT_MAX_ENTRY_BYTES,
    list_directory, read_zip_first_image_bytes,
};
use lru::LruCache;
use unicode_segmentation::UnicodeSegmentation;
use std::collections::HashSet;
use std::io::Read;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use winit::event_loop::EventLoopProxy;

/// Maximum resident egui thumbnail textures held in memory by the File Manager.
const MAX_BROWSER_THUMBNAILS: usize = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserViewMode {
    Grid,
    List,
}

/// Actions emitted by the File Manager UI to `KkulPixApp`.
#[derive(Debug, Clone)]
pub enum BrowserAction {
    OpenImage(PathBuf),
    OpenText(PathBuf),
    OpenPdf(PathBuf),
    OpenArchive(PathBuf),
    CloseToViewer,
    OpenNativeDialog,
    OpenBookmarks,
    Toast(String),
}

pub struct RenameDialogState {
    pub original_path: PathBuf,
    pub new_name: String,
    pub error_message: Option<String>,
}

pub struct FileBrowserState {
    pub current_dir: PathBuf,
    pub entries: Vec<BrowserEntry>,
    pub selected_index: Option<usize>,
    pub sort: BrowserSort,
    pub view_mode: BrowserViewMode,
    pub search_query: String,
    pub last_error: Option<String>,
    pub search_focused: bool,
    pub rename_dialog: Option<RenameDialogState>,
    pub grid_columns: usize,

    // Async thumbnail subsystem (strictly bounded LRU cache enforced on every insert)
    thumbnails: LruCache<PathBuf, TextureHandle>,
    in_flight: HashSet<PathBuf>,
    failed_thumbs: HashSet<PathBuf>,
    generation: Arc<AtomicU64>,
    thumb_pool: rayon::ThreadPool,
    proxy: EventLoopProxy<UserEvent>,
}

impl FileBrowserState {
    pub fn new(initial_dir: PathBuf, proxy: EventLoopProxy<UserEvent>) -> Self {
        let thumb_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .thread_name(|i| format!("hv-thumb-{i}"))
            .panic_handler(|_| {
                tracing::error!("Recovered from unexpected panic in thumbnail worker thread");
            })
            .build()
            .expect("failed to build thumbnail thread pool");

        let mut state = Self {
            current_dir: initial_dir.clone(),
            entries: Vec::new(),
            selected_index: None,
            sort: BrowserSort::NameAsc,
            view_mode: BrowserViewMode::Grid,
            search_query: String::new(),
            last_error: None,
            search_focused: false,
            rename_dialog: None,
            grid_columns: 4,
            thumbnails: LruCache::new(NonZeroUsize::new(MAX_BROWSER_THUMBNAILS).unwrap()),
            in_flight: HashSet::new(),
            failed_thumbs: HashSet::new(),
            generation: Arc::new(AtomicU64::new(1)),
            thumb_pool,
            proxy,
        };
        state.navigate_to(initial_dir, None);
        state
    }

    pub fn navigate_to(&mut self, dir: PathBuf, highlight_file: Option<&Path>) {
        let target = std::fs::canonicalize(&dir).unwrap_or(dir);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.in_flight.clear();
        self.failed_thumbs.clear();
        self.search_query.clear();

        match list_directory(&target, false, self.sort) {
            Ok(entries) => {
                self.current_dir = target;
                self.selected_index = highlight_file
                    .and_then(|hf| {
                        let canon_hf = std::fs::canonicalize(hf).unwrap_or_else(|_| hf.to_path_buf());
                        entries.iter().position(|e| {
                            e.path == canon_hf || e.path.file_name() == canon_hf.file_name()
                        })
                    })
                    .or(if entries.is_empty() { None } else { Some(0) });
                self.entries = entries;
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
            }
        }
    }

    pub fn refresh(&mut self) {
        let selected_path = self
            .selected_index
            .and_then(|i| self.entries.get(i))
            .map(|e| e.path.clone());
        let dir = self.current_dir.clone();
        self.navigate_to(dir, selected_path.as_deref());
    }

    pub fn navigate_up(&mut self) {
        let prev_dir = self.current_dir.clone();
        if let Some(parent) = self.current_dir.parent().map(|p| p.to_path_buf()) {
            self.navigate_to(parent, Some(&prev_dir));
        }
    }

    pub fn set_sort(&mut self, sort: BrowserSort) {
        if self.sort != sort {
            self.sort = sort;
            self.refresh();
        }
    }

    pub fn on_thumbnail_ready(
        &mut self,
        ctx: &egui::Context,
        generation: u64,
        path: PathBuf,
        width: u32,
        height: u32,
        rgba: Option<Vec<u8>>,
    ) {
        if generation != self.generation.load(Ordering::Acquire) {
            return;
        }
        self.in_flight.remove(&path);
        match rgba {
            Some(pixels) => {
                let image = ColorImage::from_rgba_unmultiplied(
                    [width as usize, height as usize],
                    &pixels,
                );
                let handle = ctx.load_texture(
                    format!("thumb:{}", path.display()),
                    image,
                    TextureOptions::LINEAR,
                );
                // Strictly bounded LRU insert: automatically evicts and drops the oldest
                // TextureHandle when exceeding MAX_BROWSER_THUMBNAILS, even within one folder.
                let _ = self.thumbnails.push(path, handle);
            }
            None => {
                self.failed_thumbs.insert(path);
            }
        }
    }

    fn request_thumbnail(&mut self, path: &Path, is_archive: bool) {
        if self.thumbnails.contains(path)
            || self.in_flight.contains(path)
            || self.failed_thumbs.contains(path)
        {
            return;
        }
        // Only probe ZIP/CBZ archives for cover thumbnails (instant random-access);
        // RAR/7Z keep crisp format badges so folder browsing stays instantaneous.
        if is_archive && ArchiveFormat::from_path(path) != Some(ArchiveFormat::Zip) {
            return;
        }

        let path_buf = path.to_path_buf();
        self.in_flight.insert(path_buf.clone());

        let gen_atomic = Arc::clone(&self.generation);
        let expected_gen = gen_atomic.load(Ordering::Acquire);
        let proxy = self.proxy.clone();

        self.thumb_pool.spawn(move || {
            if gen_atomic.load(Ordering::Acquire) != expected_gen {
                return;
            }
            let ext_hint = if is_archive {
                None
            } else {
                path_buf
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string())
            };
            let raw_bytes = if is_archive {
                read_zip_first_image_bytes(&path_buf)
            } else {
                read_file_bounded(&path_buf, DEFAULT_MAX_ENTRY_BYTES)
            };
            let result = raw_bytes.and_then(|bytes| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    hv_decoder::decode_thumbnail_with_ext(&bytes, ext_hint.as_deref(), 240).ok()
                }))
                .ok()
                .flatten()
            });

            if gen_atomic.load(Ordering::Acquire) != expected_gen {
                return;
            }
            match result {
                Some((w, h, rgba)) => {
                    let _ = proxy.send_event(UserEvent::ThumbnailReady {
                        generation: expected_gen,
                        path: path_buf,
                        width: w,
                        height: h,
                        rgba: Some(rgba),
                    });
                }
                None => {
                    let _ = proxy.send_event(UserEvent::ThumbnailReady {
                        generation: expected_gen,
                        path: path_buf,
                        width: 0,
                        height: 0,
                        rgba: None,
                    });
                }
            }
        });
    }

    /// Returns filtered indices into `self.entries`.
    fn filtered_indices(&self) -> Vec<usize> {
        if self.search_query.trim().is_empty() {
            (0..self.entries.len()).collect()
        } else {
            let needle = self.search_query.to_lowercase();
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.name.to_lowercase().contains(&needle))
                .map(|(i, _)| i)
                .collect()
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let filtered = self.filtered_indices();
        if filtered.is_empty() {
            self.selected_index = None;
            return;
        }
        let cur_pos = self
            .selected_index
            .and_then(|sel| filtered.iter().position(|&i| i == sel))
            .unwrap_or(0);
        let next_pos = (cur_pos as isize + delta).clamp(0, (filtered.len() - 1) as isize) as usize;
        self.selected_index = Some(filtered[next_pos]);
    }

    pub fn selected_entry(&self) -> Option<&BrowserEntry> {
        self.selected_index.and_then(|i| self.entries.get(i))
    }

    pub fn is_text_input_active(&self) -> bool {
        self.search_focused || self.rename_dialog.is_some()
    }

    pub fn start_rename_selected(&mut self) {
        if let Some(entry) = self.selected_entry().cloned() {
            self.rename_dialog = Some(RenameDialogState {
                original_path: entry.path,
                new_name: entry.name,
                error_message: None,
            });
        }
    }

    pub fn trash_selected(&mut self) -> Option<String> {
        let idx = self.selected_index?;
        let entry = self.entries.get(idx)?.clone();
        self.trash_entry(&entry, idx)
    }

    fn trash_entry(&mut self, entry: &BrowserEntry, fallback_idx: usize) -> Option<String> {
        match hv_platform_macos::move_to_trash(&entry.path) {
            Ok(()) => {
                self.thumbnails.pop(&entry.path);
                let dir = self.current_dir.clone();
                self.navigate_to(dir, None);
                if !self.entries.is_empty() {
                    self.selected_index = Some(fallback_idx.min(self.entries.len() - 1));
                } else {
                    self.selected_index = None;
                }
                Some(format!("Moved to Trash: {}", entry.name))
            }
            Err(err) => Some(format!("Trash failed: {err}")),
        }
    }

    pub fn reveal_selected_in_finder(&self) {
        if let Some(entry) = self.selected_entry() {
            hv_platform_macos::reveal_in_finder(&entry.path);
        } else {
            hv_platform_macos::reveal_in_finder(&self.current_dir);
        }
    }

    pub fn activate_selected(&mut self) -> Option<BrowserAction> {
        let idx = self.selected_index?;
        let entry = self.entries.get(idx)?.clone();
        self.activate_entry(&entry)
    }

    fn activate_entry(&mut self, entry: &BrowserEntry) -> Option<BrowserAction> {
        match entry.kind {
            BrowserEntryKind::Directory => {
                self.navigate_to(entry.path.clone(), None);
                None
            }
            BrowserEntryKind::Archive => Some(BrowserAction::OpenArchive(entry.path.clone())),
            BrowserEntryKind::Image => Some(BrowserAction::OpenImage(entry.path.clone())),
            BrowserEntryKind::Text => Some(BrowserAction::OpenText(entry.path.clone())),
            BrowserEntryKind::Pdf => Some(BrowserAction::OpenPdf(entry.path.clone())),
        }
    }

    /// Renders the full-window KkulPix File Manager UI.
    pub fn show(&mut self, root_ui: &mut egui::Ui, has_active_image: bool) -> Option<BrowserAction> {
        let mut action: Option<BrowserAction> = None;

        // Top Navigation & Address Bar
        egui::Panel::top("hv_browser_top")
            .default_size(48.0)
            .min_size(48.0)
            .max_size(48.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(30, 32, 39))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(46, 49, 60)))
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("⬆ Up")
                                    .size(12.5)
                                    .strong()
                                    .color(Color32::from_rgb(240, 243, 249)),
                            )
                            .fill(Color32::from_rgb(45, 48, 59))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(68, 73, 88))),
                        )
                        .on_hover_text("Parent Folder (Backspace)")
                        .clicked()
                    {
                        self.navigate_up();
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("↻")
                                    .size(13.5)
                                    .color(Color32::from_rgb(235, 239, 246)),
                            )
                            .fill(Color32::from_rgb(45, 48, 59))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(68, 73, 88))),
                        )
                        .on_hover_text("Refresh")
                        .clicked()
                    {
                        self.refresh();
                    }
                    ui.add_space(4.0);

                    // Clickable Breadcrumbs inside a recessed dark address bar pill
                    let mut jump_dir: Option<PathBuf> = None;
                    let mut accum = PathBuf::new();
                    let components: Vec<(String, PathBuf)> = self
                        .current_dir
                        .components()
                        .map(|c| {
                            accum.push(c.as_os_str());
                            let label = match c {
                                std::path::Component::RootDir => "/".to_string(),
                                _ => c.as_os_str().to_string_lossy().into_owned(),
                            };
                            (label, accum.clone())
                        })
                        .collect();

                    Frame::new()
                        .fill(Color32::from_rgb(20, 21, 26))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(50, 54, 66)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 3))
                        .show(ui, |ui| {
                            egui::ScrollArea::horizontal()
                                .id_salt("breadcrumb_scroll")
                                .max_width((ui.available_width() - 410.0).max(160.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for (i, (label, path)) in components.iter().enumerate() {
                                            if i > 1 {
                                                ui.label(
                                                    RichText::new("›")
                                                        .size(13.0)
                                                        .color(Color32::from_rgb(120, 128, 148)),
                                                );
                                            }
                                            let is_last = i + 1 == components.len();
                                            let text = if is_last {
                                                RichText::new(label)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(Color32::from_rgb(252, 216, 102))
                                            } else {
                                                RichText::new(label)
                                                    .size(12.5)
                                                    .color(Color32::from_rgb(212, 218, 230))
                                            };
                                            let btn = egui::Button::new(text)
                                                .fill(Color32::TRANSPARENT)
                                                .stroke(Stroke::NONE)
                                                .frame_when_inactive(false);
                                            if ui.add(btn).clicked() {
                                                jump_dir = Some(path.clone());
                                            }
                                        }
                                    });
                                });
                        });
                    if let Some(target) = jump_dir {
                        self.navigate_to(target, None);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if has_active_image
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Viewer (F)")
                                            .size(12.5)
                                            .strong()
                                            .color(Color32::from_rgb(255, 224, 120)),
                                    )
                                    .fill(Color32::from_rgb(66, 56, 26))
                                    .stroke(Stroke::new(1.0, Color32::from_rgb(214, 174, 68))),
                                )
                                .clicked()
                        {
                            action = Some(BrowserAction::CloseToViewer);
                        }

                        if ui
                            .selectable_label(
                                self.view_mode == BrowserViewMode::List,
                                RichText::new("List").size(12.5),
                            )
                            .clicked()
                        {
                            self.view_mode = BrowserViewMode::List;
                        }
                        if ui
                            .selectable_label(
                                self.view_mode == BrowserViewMode::Grid,
                                RichText::new("Grid").size(12.5),
                            )
                            .clicked()
                        {
                            self.view_mode = BrowserViewMode::Grid;
                        }

                        ui.separator();

                        let mut next_sort = self.sort;
                        egui::ComboBox::from_id_salt("browser_sort")
                            .selected_text(self.sort.label())
                            .width(108.0)
                            .show_ui(ui, |ui| {
                                for opt in [
                                    BrowserSort::NameAsc,
                                    BrowserSort::NameDesc,
                                    BrowserSort::ModifiedDesc,
                                    BrowserSort::SizeDesc,
                                ] {
                                    ui.selectable_value(&mut next_sort, opt, opt.label());
                                }
                            });
                        if next_sort != self.sort {
                            self.set_sort(next_sort);
                        }

                        let search_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text(
                                    RichText::new("Filter...").color(Color32::from_rgb(138, 145, 162)),
                                )
                                .desired_width(126.0),
                        );
                        self.search_focused = search_resp.has_focus();
                    });
                });
            });

        // Bottom Status Bar
        let dir_count = self
            .entries
            .iter()
            .filter(|e| e.kind == BrowserEntryKind::Directory)
            .count();
        let archive_count = self
            .entries
            .iter()
            .filter(|e| e.kind == BrowserEntryKind::Archive)
            .count();
        let text_count = self
            .entries
            .iter()
            .filter(|e| e.kind == BrowserEntryKind::Text)
            .count();
        let pdf_count = self
            .entries
            .iter()
            .filter(|e| e.kind == BrowserEntryKind::Pdf)
            .count();
        let img_count = self.entries.len() - dir_count - archive_count - text_count - pdf_count;

        egui::Panel::bottom("hv_browser_bottom")
            .default_size(32.0)
            .min_size(32.0)
            .max_size(32.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(26, 28, 34))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(44, 47, 58)))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let mut parts = vec![format!("{dir_count} folders")];
                    if archive_count > 0 {
                        parts.push(format!("{archive_count} archives"));
                    }
                    if img_count > 0 || (text_count == 0 && pdf_count == 0) {
                        parts.push(format!("{img_count} images"));
                    }
                    if text_count > 0 {
                        parts.push(format!("{text_count} texts"));
                    }
                    if pdf_count > 0 {
                        parts.push(format!("{pdf_count} PDFs"));
                    }
                    let counts = parts.join(", ");
                    ui.label(
                        RichText::new(counts)
                            .size(12.0)
                            .color(Color32::from_rgb(205, 212, 224)),
                    );
                    if let Some(sel) = self.selected_index.and_then(|i| self.entries.get(i)) {
                        ui.separator();
                        let detail = match sel.kind {
                            BrowserEntryKind::Directory => format!("Folder: {}", sel.name),
                            BrowserEntryKind::Archive => {
                                format!("Archive: {} ({})", sel.name, format_bytes(sel.file_size))
                            }
                            BrowserEntryKind::Image => {
                                format!("{} ({})", sel.name, format_bytes(sel.file_size))
                            }
                            BrowserEntryKind::Text => {
                                format!("Text: {} ({})", sel.name, format_bytes(sel.file_size))
                            }
                            BrowserEntryKind::Pdf => {
                                format!("PDF: {} ({})", sel.name, format_bytes(sel.file_size))
                            }
                        };
                        ui.label(
                            RichText::new(detail)
                                .size(12.0)
                                .strong()
                                .color(Color32::from_rgb(240, 243, 249)),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(
                                "↑↓←→ Select  •  Double-click / Enter: Open  •  Backspace: Up  •  F: Viewer",
                            )
                            .size(11.5)
                            .color(Color32::from_rgb(152, 160, 178)),
                        );
                    });
                });
            });

        // Left Sidebar: macOS Quick Places
        egui::Panel::left("hv_browser_sidebar")
            .default_size(190.0)
            .min_size(160.0)
            .max_size(250.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(23, 24, 30))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(44, 47, 58)))
                    .inner_margin(Margin::symmetric(12, 14)),
            )
            .show(root_ui, |ui| {
                ui.label(
                    RichText::new("PLACES")
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(148, 156, 174)),
                );
                ui.add_space(8.0);

                let mut jump_to: Option<PathBuf> = None;
                if let Some(user_dirs) = directories::UserDirs::new() {
                    let places: [(&str, Option<&Path>); 4] = [
                        ("Downloads", user_dirs.download_dir()),
                        ("Pictures", user_dirs.picture_dir()),
                        ("Desktop", user_dirs.desktop_dir()),
                        ("Home", Some(user_dirs.home_dir())),
                    ];
                    for (label, path_opt) in places {
                        if let Some(p) = path_opt {
                            let active = self.current_dir == p;
                            let (rect, response) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 32.0),
                                Sense::click(),
                            );
                            let painter = ui.painter();
                            if active {
                                painter.rect(
                                    rect,
                                    CornerRadius::same(7),
                                    Color32::from_rgb(56, 48, 25),
                                    Stroke::new(1.0, Color32::from_rgb(225, 184, 72)),
                                    egui::StrokeKind::Inside,
                                );
                                // Left gold accent bar
                                let bar = egui::Rect::from_min_size(
                                    rect.min + Vec2::new(3.0, 6.0),
                                    Vec2::new(3.0, rect.height() - 12.0),
                                );
                                painter.rect_filled(
                                    bar,
                                    CornerRadius::same(2),
                                    Color32::from_rgb(245, 206, 86),
                                );
                            } else if response.hovered() {
                                painter.rect_filled(
                                    rect,
                                    CornerRadius::same(7),
                                    Color32::from_rgb(38, 41, 50),
                                );
                            }

                            let text_color = if active {
                                Color32::from_rgb(255, 228, 128)
                            } else if response.hovered() {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(220, 225, 236)
                            };
                            painter.text(
                                egui::pos2(rect.min.x + 14.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                label,
                                egui::FontId::proportional(13.5),
                                text_color,
                            );

                            if response.clicked() {
                                jump_to = Some(p.to_path_buf());
                            }
                        }
                    }
                }

                if let Some(target) = jump_to {
                    self.navigate_to(target, None);
                }

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);

                if ui
                    .add_sized(
                        [ui.available_width(), 32.0],
                        egui::Button::new(
                            RichText::new("★ Bookmarks (F3)")
                                .size(12.5)
                                .strong()
                                .color(Color32::from_rgb(255, 224, 120)),
                        )
                        .fill(Color32::from_rgb(56, 48, 25))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(205, 168, 66))),
                    )
                    .clicked()
                {
                    action = Some(BrowserAction::OpenBookmarks);
                }

                ui.add_space(6.0);

                if ui
                    .add_sized(
                        [ui.available_width(), 32.0],
                        egui::Button::new(
                            RichText::new("Open File... (Cmd+O)")
                                .size(12.5)
                                .strong()
                                .color(Color32::from_rgb(240, 243, 249)),
                        )
                        .fill(Color32::from_rgb(44, 48, 60))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(72, 78, 96))),
                    )
                    .clicked()
                {
                    action = Some(BrowserAction::OpenNativeDialog);
                }

                // Selected item file management actions
                let has_selection = self.selected_entry().is_some();
                ui.add_space(14.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(
                    RichText::new("FILE ACTIONS")
                        .size(10.5)
                        .strong()
                        .color(Color32::from_rgb(148, 156, 174)),
                );
                ui.add_space(6.0);

                if ui
                    .add_enabled(
                        has_selection,
                        egui::Button::new(RichText::new("Reveal in Finder").size(12.5))
                            .min_size(Vec2::new(ui.available_width(), 28.0)),
                    )
                    .clicked()
                {
                    self.reveal_selected_in_finder();
                }

                if ui
                    .add_enabled(
                        has_selection,
                        egui::Button::new(RichText::new("Rename (F2)").size(12.5))
                            .min_size(Vec2::new(ui.available_width(), 28.0)),
                    )
                    .clicked()
                {
                    self.start_rename_selected();
                }

                if ui
                    .add_enabled(
                        has_selection,
                        egui::Button::new(
                            RichText::new("Move to Trash (Cmd+⌫)")
                                .size(12.0)
                                .color(Color32::from_rgb(255, 170, 170)),
                        )
                        .fill(Color32::from_rgb(66, 30, 34))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(142, 62, 68)))
                        .min_size(Vec2::new(ui.available_width(), 28.0)),
                    )
                    .clicked()
                    && let Some(msg) = self.trash_selected()
                {
                    action = Some(BrowserAction::Toast(msg));
                }
            });

        // Center Content Panel
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(16, 17, 21))
                    .inner_margin(Margin::same(16)),
            )
            .show(root_ui, |ui| {
                if let Some(ref err) = self.last_error {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(format!("Cannot read folder:\n{err}"))
                                .color(Color32::from_rgb(255, 160, 160))
                                .size(14.0),
                        );
                    });
                    return;
                }

                let filtered = self.filtered_indices();
                if filtered.is_empty() {
                    ui.centered_and_justified(|ui| {
                        let msg = if self.search_query.is_empty() {
                            "No subfolders or supported images in this folder."
                        } else {
                            "No matching items found."
                        };
                        ui.label(RichText::new(msg).color(Color32::from_gray(145)).size(14.0));
                    });
                    return;
                }

                let mut activated_entry: Option<BrowserEntry> = None;
                let mut ctx_trash_entry: Option<(BrowserEntry, usize)> = None;
                let mut ctx_rename_entry: Option<BrowserEntry> = None;
                let mut thumbs_to_request: Vec<(PathBuf, bool)> = Vec::new();

                egui::ScrollArea::vertical()
                    .id_salt("browser_content_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.view_mode {
                        BrowserViewMode::Grid => {
                            let card_w = 158.0_f32;
                            let card_h = 166.0_f32;
                            let spacing = 10.0_f32;
                            let avail_w = ui.available_width().max(card_w);
                            let cols = ((avail_w + spacing) / (card_w + spacing)).floor().max(1.0)
                                as usize;
                            self.grid_columns = cols;

                            for row in filtered.chunks(cols) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = spacing;
                                    for &entry_idx in row {
                                        let entry = &self.entries[entry_idx];
                                        let is_selected = self.selected_index == Some(entry_idx);
                                        let (rect, response) = ui.allocate_exact_size(
                                            Vec2::new(card_w, card_h),
                                            Sense::click(),
                                        );

                                        if ui.is_rect_visible(rect) {
                                            if matches!(
                                                entry.kind,
                                                BrowserEntryKind::Image | BrowserEntryKind::Archive
                                            ) && !self.thumbnails.contains(&entry.path)
                                            {
                                                thumbs_to_request.push((
                                                    entry.path.clone(),
                                                    entry.kind == BrowserEntryKind::Archive,
                                                ));
                                            }
                                            paint_grid_card(
                                                ui,
                                                rect,
                                                entry,
                                                is_selected,
                                                response.hovered(),
                                                self.thumbnails.get(&entry.path),
                                            );
                                        }

                                        if response.clicked() || response.secondary_clicked() {
                                            self.selected_index = Some(entry_idx);
                                        }
                                        if response.double_clicked() {
                                            self.selected_index = Some(entry_idx);
                                            activated_entry = Some(entry.clone());
                                        }
                                        let tooltip_name = compose_hangul_for_display(&entry.name);
                                        let response = response.on_hover_text(tooltip_name);
                                        let entry_clone = entry.clone();
                                        response.context_menu(|ui| {
                                            if ui.button("Open").clicked() {
                                                activated_entry = Some(entry_clone.clone());
                                                ui.close();
                                            }
                                            if ui.button("Reveal in Finder").clicked() {
                                                hv_platform_macos::reveal_in_finder(&entry_clone.path);
                                                ui.close();
                                            }
                                            if ui.button("Rename (F2)").clicked() {
                                                ctx_rename_entry = Some(entry_clone.clone());
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui
                                                .button(
                                                    RichText::new("Move to Trash")
                                                        .color(Color32::from_rgb(255, 150, 150)),
                                                )
                                                .clicked()
                                            {
                                                ctx_trash_entry =
                                                    Some((entry_clone.clone(), entry_idx));
                                                ui.close();
                                            }
                                        });
                                        response.on_hover_text(&entry.name);
                                    }
                                });
                                ui.add_space(spacing);
                            }
                        }
                        BrowserViewMode::List => {
                            self.grid_columns = 1;
                            for &entry_idx in &filtered {
                                let entry = &self.entries[entry_idx];
                                let is_selected = self.selected_index == Some(entry_idx);
                                let row_h = 38.0_f32;
                                let (rect, response) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), row_h),
                                    Sense::click(),
                                );

                                if ui.is_rect_visible(rect) {
                                    if matches!(
                                        entry.kind,
                                        BrowserEntryKind::Image | BrowserEntryKind::Archive
                                    ) && !self.thumbnails.contains(&entry.path)
                                    {
                                        thumbs_to_request.push((
                                            entry.path.clone(),
                                            entry.kind == BrowserEntryKind::Archive,
                                        ));
                                    }
                                    paint_list_row(
                                        ui,
                                        rect,
                                        entry,
                                        is_selected,
                                        response.hovered(),
                                        self.thumbnails.get(&entry.path),
                                    );
                                }

                                if response.clicked() || response.secondary_clicked() {
                                    self.selected_index = Some(entry_idx);
                                }
                                if response.double_clicked() {
                                    self.selected_index = Some(entry_idx);
                                    activated_entry = Some(entry.clone());
                                }
                                let entry_clone = entry.clone();
                                response.context_menu(|ui| {
                                    if ui.button("Open").clicked() {
                                        activated_entry = Some(entry_clone.clone());
                                        ui.close();
                                    }
                                    if ui.button("Reveal in Finder").clicked() {
                                        hv_platform_macos::reveal_in_finder(&entry_clone.path);
                                        ui.close();
                                    }
                                    if ui.button("Rename (F2)").clicked() {
                                        ctx_rename_entry = Some(entry_clone.clone());
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui
                                        .button(
                                            RichText::new("Move to Trash")
                                                .color(Color32::from_rgb(255, 150, 150)),
                                        )
                                        .clicked()
                                    {
                                        ctx_trash_entry = Some((entry_clone.clone(), entry_idx));
                                        ui.close();
                                    }
                                });
                            }
                        }
                    });

                for (p, is_archive) in thumbs_to_request {
                    self.request_thumbnail(&p, is_archive);
                }
                if let Some((entry, idx)) = ctx_trash_entry
                    && let Some(msg) = self.trash_entry(&entry, idx)
                {
                    action = Some(BrowserAction::Toast(msg));
                }
                if let Some(entry) = ctx_rename_entry {
                    self.rename_dialog = Some(RenameDialogState {
                        original_path: entry.path,
                        new_name: entry.name,
                        error_message: None,
                    });
                }
                if let Some(entry) = activated_entry
                    && let Some(act) = self.activate_entry(&entry)
                {
                    action = Some(act);
                }
            });

        // Inline Rename Dialog modal
        if self.rename_dialog.is_some() {
            let mut commit_rename = false;
            let mut cancel_rename = false;
            let ctx = root_ui.ctx().clone();

            egui::Area::new(egui::Id::unique("browser_rename_modal"))
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(26, 27, 34, 250))
                        .stroke(Stroke::new(1.2, Color32::from_rgb(90, 96, 118)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width(380.0);
                            ui.label(
                                RichText::new("Rename")
                                    .size(14.5)
                                    .strong()
                                    .color(Color32::from_rgb(252, 216, 102)),
                            );
                            ui.add_space(8.0);
                            if let Some(ref mut dlg) = self.rename_dialog {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut dlg.new_name)
                                        .desired_width(ui.available_width()),
                                );
                                resp.request_focus();
                                if resp.changed() {
                                    dlg.error_message = None;
                                }
                                if let Some(ref err_msg) = dlg.error_message {
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(err_msg)
                                            .size(12.0)
                                            .color(Color32::from_rgb(255, 140, 140)),
                                    );
                                }
                                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    commit_rename = true;
                                }
                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    cancel_rename = true;
                                }
                            }
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("Rename").clicked() {
                                            commit_rename = true;
                                        }
                                        if ui.button("Cancel").clicked() {
                                            cancel_rename = true;
                                        }
                                    },
                                );
                            });
                        });
                });

            if cancel_rename {
                self.rename_dialog = None;
            } else if commit_rename && let Some(mut dlg) = self.rename_dialog.take() {
                let trimmed = dlg.new_name.trim().to_string();
                if trimmed.is_empty()
                    || trimmed.contains('/')
                    || trimmed.contains('\\')
                    || trimmed == "."
                    || trimmed == ".."
                {
                    let msg = "Invalid filename".to_string();
                    dlg.error_message = Some(msg.clone());
                    self.rename_dialog = Some(dlg);
                    action = Some(BrowserAction::Toast(msg));
                } else if let Some(parent) = dlg.original_path.parent() {
                    let target = parent.join(&trimmed);
                    if target != dlg.original_path {
                        match hv_platform_macos::rename_without_overwrite(
                            &dlg.original_path,
                            &target,
                        ) {
                            Ok(()) => {
                                self.thumbnails.pop(&dlg.original_path);
                                let dir = self.current_dir.clone();
                                self.navigate_to(dir, Some(&target));
                                action = Some(BrowserAction::Toast(format!(
                                    "Renamed to: {trimmed}"
                                )));
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                                let msg = format!(
                                    "File already exists: '{trimmed}' (existing file preserved)"
                                );
                                dlg.error_message = Some(msg.clone());
                                self.rename_dialog = Some(dlg);
                                action = Some(BrowserAction::Toast(msg));
                            }
                            Err(err) => {
                                let msg = format!("Rename failed: {err}");
                                dlg.error_message = Some(msg.clone());
                                self.rename_dialog = Some(dlg);
                                action = Some(BrowserAction::Toast(msg));
                            }
                        }
                    }
                }
            }
        }

        action
    }
}

/// Reads a local file for thumbnail generation with a strict byte limit.
fn read_file_bounded(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 || len > max_bytes as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity((len as usize).min(4 * 1024 * 1024));
    file.by_ref()
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

fn paint_grid_card(
    ui: &egui::Ui,
    rect: egui::Rect,
    entry: &BrowserEntry,
    selected: bool,
    hovered: bool,
    thumb: Option<&TextureHandle>,
) {
    let painter = ui.painter();
    let bg = if selected {
        Color32::from_rgb(44, 42, 32)
    } else if hovered {
        Color32::from_rgb(32, 32, 38)
    } else {
        Color32::from_rgb(24, 24, 29)
    };
    let border = if selected {
        Stroke::new(1.8, Color32::from_rgb(245, 210, 90))
    } else if hovered {
        Stroke::new(1.0, Color32::from_gray(85))
    } else {
        Stroke::new(1.0, Color32::from_gray(42))
    };

    painter.rect(rect, CornerRadius::same(8), bg, border, egui::StrokeKind::Inside);

    // Preview box area (top portion of card)
    let preview_rect = egui::Rect::from_min_max(
        rect.min + Vec2::new(8.0, 8.0),
        egui::pos2(rect.max.x - 8.0, rect.max.y - 44.0),
    );
    painter.rect_filled(
        preview_rect,
        CornerRadius::same(5),
        Color32::from_rgb(15, 15, 18),
    );

    match entry.kind {
        BrowserEntryKind::Directory => {
            // Clean stylized folder icon drawn with vector rects
            let center = preview_rect.center();
            let body = egui::Rect::from_center_size(
                center + Vec2::new(0.0, 4.0),
                Vec2::new(58.0, 40.0),
            );
            let tab = egui::Rect::from_min_size(
                body.min - Vec2::new(0.0, 8.0),
                Vec2::new(24.0, 10.0),
            );
            painter.rect_filled(tab, CornerRadius::same(3), Color32::from_rgb(210, 168, 56));
            painter.rect_filled(body, CornerRadius::same(5), Color32::from_rgb(235, 192, 76));
        }
        BrowserEntryKind::Archive => {
            let badge = ArchiveFormat::from_path(&entry.path)
                .map(|f| f.badge())
                .unwrap_or("ARC");

            if let Some(tex) = thumb {
                let tex_sz = tex.resolution_vec2();
                if tex_sz.x > 0.0 && tex_sz.y > 0.0 {
                    let scale = (preview_rect.width() / tex_sz.x)
                        .min(preview_rect.height() / tex_sz.y);
                    let fit_sz = tex_sz * scale;
                    let img_rect = egui::Rect::from_center_size(preview_rect.center(), fit_sz);
                    painter.image(
                        tex.id(),
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            } else {
                // Clean stylized archive box icon
                let center = preview_rect.center();
                let box_rect = egui::Rect::from_center_size(center, Vec2::new(54.0, 44.0));
                painter.rect(
                    box_rect,
                    CornerRadius::same(6),
                    Color32::from_rgb(44, 66, 108),
                    Stroke::new(1.2, Color32::from_rgb(104, 152, 232)),
                    egui::StrokeKind::Inside,
                );
                // Zipper stripe down center
                let stripe = egui::Rect::from_center_size(center, Vec2::new(6.0, 40.0));
                painter.rect_filled(stripe, CornerRadius::same(2), Color32::from_rgb(80, 118, 184));
                painter.text(
                    center,
                    egui::Align2::CENTER_CENTER,
                    badge,
                    egui::FontId::proportional(13.0),
                    Color32::WHITE,
                );
            }

            // Corner format pill badge (always visible even over cover art)
            let pill = egui::Rect::from_min_size(
                preview_rect.min + Vec2::new(5.0, 5.0),
                Vec2::new(34.0, 17.0),
            );
            painter.rect_filled(
                pill,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(46, 98, 186, 235),
            );
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                badge,
                egui::FontId::proportional(10.0),
                Color32::WHITE,
            );
        }
        BrowserEntryKind::Image => {
            if let Some(tex) = thumb {
                let tex_sz = tex.resolution_vec2();
                if tex_sz.x > 0.0 && tex_sz.y > 0.0 {
                    let scale = (preview_rect.width() / tex_sz.x)
                        .min(preview_rect.height() / tex_sz.y);
                    let fit_sz = tex_sz * scale;
                    let img_rect = egui::Rect::from_center_size(preview_rect.center(), fit_sz);
                    painter.image(
                        tex.id(),
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            } else {
                painter.text(
                    preview_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "...",
                    egui::FontId::proportional(13.0),
                    Color32::from_gray(110),
                );
            }
        }
        BrowserEntryKind::Text => {
            // Styled book/page card with teal TXT badge
            let doc_rect = egui::Rect::from_center_size(
                preview_rect.center(),
                Vec2::new(62.0, 76.0),
            );
            painter.rect_filled(doc_rect, CornerRadius::same(6), Color32::from_rgb(36, 44, 54));
            painter.rect_stroke(
                doc_rect,
                CornerRadius::same(6),
                Stroke::new(1.2, Color32::from_rgb(76, 138, 152)),
                egui::StrokeKind::Inside,
            );
            // Decorative text lines
            for i in 0..4 {
                let y = doc_rect.min.y + 18.0 + (i as f32) * 10.0;
                let w = if i == 3 { 28.0 } else { 42.0 };
                painter.line_segment(
                    [
                        egui::pos2(doc_rect.min.x + 10.0, y),
                        egui::pos2(doc_rect.min.x + 10.0 + w, y),
                    ],
                    Stroke::new(2.0, Color32::from_rgb(138, 168, 184)),
                );
            }
            let pill = egui::Rect::from_center_size(
                egui::pos2(doc_rect.center().x, doc_rect.max.y - 12.0),
                Vec2::new(40.0, 16.0),
            );
            painter.rect_filled(pill, CornerRadius::same(4), Color32::from_rgb(42, 132, 128));
            let ext_badge = entry
                .path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_uppercase())
                .unwrap_or_else(|| "TXT".to_string());
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                ext_badge,
                egui::FontId::proportional(9.5),
                Color32::WHITE,
            );
        }
        BrowserEntryKind::Pdf => {
            // Styled document page card with crimson PDF badge
            let doc_rect = egui::Rect::from_center_size(
                preview_rect.center(),
                Vec2::new(62.0, 76.0),
            );
            painter.rect_filled(doc_rect, CornerRadius::same(6), Color32::from_rgb(48, 34, 38));
            painter.rect_stroke(
                doc_rect,
                CornerRadius::same(6),
                Stroke::new(1.2, Color32::from_rgb(186, 76, 82)),
                egui::StrokeKind::Inside,
            );
            for i in 0..4 {
                let y = doc_rect.min.y + 18.0 + (i as f32) * 10.0;
                let w = if i == 3 { 30.0 } else { 42.0 };
                painter.line_segment(
                    [
                        egui::pos2(doc_rect.min.x + 10.0, y),
                        egui::pos2(doc_rect.min.x + 10.0 + w, y),
                    ],
                    Stroke::new(2.0, Color32::from_rgb(198, 152, 156)),
                );
            }
            let pill = egui::Rect::from_center_size(
                egui::pos2(doc_rect.center().x, doc_rect.max.y - 12.0),
                Vec2::new(40.0, 16.0),
            );
            painter.rect_filled(pill, CornerRadius::same(4), Color32::from_rgb(182, 52, 58));
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                "PDF",
                egui::FontId::proportional(9.5),
                Color32::WHITE,
            );
        }
    }

    // Filename & subtitle
    let name_pos = egui::pos2(rect.center().x, rect.max.y - 29.0);
    let truncated = truncate_middle(&entry.name, 20);
    painter.text(
        name_pos,
        egui::Align2::CENTER_CENTER,
        truncated,
        egui::FontId::proportional(12.0),
        if selected {
            Color32::from_rgb(255, 232, 140)
        } else {
            Color32::from_gray(232)
        },
    );

    let sub = match entry.kind {
        BrowserEntryKind::Directory => "Folder".to_string(),
        BrowserEntryKind::Archive => {
            let badge = ArchiveFormat::from_path(&entry.path)
                .map(|f| f.badge())
                .unwrap_or("ARC");
            format!("{badge} • {}", format_bytes(entry.file_size))
        }
        BrowserEntryKind::Image => format_bytes(entry.file_size),
        BrowserEntryKind::Text => format!("TXT • {}", format_bytes(entry.file_size)),
        BrowserEntryKind::Pdf => format!("PDF • {}", format_bytes(entry.file_size)),
    };
    painter.text(
        egui::pos2(rect.center().x, rect.max.y - 13.0),
        egui::Align2::CENTER_CENTER,
        sub,
        egui::FontId::proportional(10.5),
        Color32::from_gray(135),
    );
}

fn paint_list_row(
    ui: &egui::Ui,
    rect: egui::Rect,
    entry: &BrowserEntry,
    selected: bool,
    hovered: bool,
    thumb: Option<&TextureHandle>,
) {
    let painter = ui.painter();
    let bg = if selected {
        Color32::from_rgb(46, 44, 32)
    } else if hovered {
        Color32::from_rgb(30, 30, 36)
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        painter.rect_filled(rect, CornerRadius::same(5), bg);
    }

    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(rect.min.x + 8.0, rect.min.y + 4.0),
        Vec2::new(30.0, 30.0),
    );

    match entry.kind {
        BrowserEntryKind::Directory => {
            let body = egui::Rect::from_center_size(
                icon_rect.center() + Vec2::new(0.0, 2.0),
                Vec2::new(22.0, 15.0),
            );
            painter.rect_filled(body, CornerRadius::same(2), Color32::from_rgb(235, 192, 76));
        }
        BrowserEntryKind::Archive => {
            let badge = ArchiveFormat::from_path(&entry.path)
                .map(|f| f.badge())
                .unwrap_or("ARC");
            let pill = egui::Rect::from_center_size(icon_rect.center(), Vec2::new(28.0, 18.0));
            painter.rect_filled(pill, CornerRadius::same(4), Color32::from_rgb(52, 102, 190));
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                badge,
                egui::FontId::proportional(9.5),
                Color32::WHITE,
            );
        }
        BrowserEntryKind::Image => {
            if let Some(tex) = thumb {
                let tex_sz = tex.resolution_vec2();
                if tex_sz.x > 0.0 && tex_sz.y > 0.0 {
                    let scale =
                        (icon_rect.width() / tex_sz.x).min(icon_rect.height() / tex_sz.y);
                    let img_rect =
                        egui::Rect::from_center_size(icon_rect.center(), tex_sz * scale);
                    painter.image(
                        tex.id(),
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            }
        }
        BrowserEntryKind::Text => {
            let pill = egui::Rect::from_center_size(icon_rect.center(), Vec2::new(28.0, 18.0));
            painter.rect_filled(pill, CornerRadius::same(4), Color32::from_rgb(42, 132, 128));
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                "TXT",
                egui::FontId::proportional(9.5),
                Color32::WHITE,
            );
        }
        BrowserEntryKind::Pdf => {
            let pill = egui::Rect::from_center_size(icon_rect.center(), Vec2::new(28.0, 18.0));
            painter.rect_filled(pill, CornerRadius::same(4), Color32::from_rgb(182, 52, 58));
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                "PDF",
                egui::FontId::proportional(9.5),
                Color32::WHITE,
            );
        }
    }

    let display_row_name = compose_hangul_for_display(&entry.name);
    painter.text(
        egui::pos2(icon_rect.max.x + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &display_row_name,
        egui::FontId::proportional(13.0),
        if selected {
            Color32::from_rgb(255, 232, 140)
        } else {
            Color32::from_gray(232)
        },
    );

    let size_label = match entry.kind {
        BrowserEntryKind::Directory => "Folder".to_string(),
        BrowserEntryKind::Archive => {
            let badge = ArchiveFormat::from_path(&entry.path)
                .map(|f| f.badge())
                .unwrap_or("ARC");
            format!("{badge} • {}", format_bytes(entry.file_size))
        }
        BrowserEntryKind::Image => format_bytes(entry.file_size),
        BrowserEntryKind::Text => format!("TXT • {}", format_bytes(entry.file_size)),
        BrowserEntryKind::Pdf => format!("PDF • {}", format_bytes(entry.file_size)),
    };
    painter.text(
        egui::pos2(rect.max.x - 12.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        size_label,
        egui::FontId::proportional(11.5),
        Color32::from_gray(145),
    );
}

/// Composes macOS NFD Hangul Jamo sequences (`L + V [+ T]`) into NFC syllables for display only.
/// Original paths/names remain untouched for file opening and renaming.
fn compose_hangul_for_display(s: &str) -> String {
    const S_BASE: u32 = 0xAC00;
    const L_BASE: u32 = 0x1100;
    const L_END: u32 = 0x1112;
    const V_BASE: u32 = 0x1161;
    const V_END: u32 = 0x1175;
    const T_BASE: u32 = 0x11A7;
    const T_START: u32 = 0x11A8;
    const T_END: u32 = 0x11C2;
    const V_COUNT: u32 = 21;
    const T_COUNT: u32 = 28;

    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;

    while i < chars.len() {
        let c0 = chars[i] as u32;
        if (L_BASE..=L_END).contains(&c0)
            && i + 1 < chars.len()
            && (V_BASE..=V_END).contains(&(chars[i + 1] as u32))
        {
            let l = c0 - L_BASE;
            let v = (chars[i + 1] as u32) - V_BASE;
            let mut syl = S_BASE + (l * V_COUNT + v) * T_COUNT;
            i += 2;
            if i < chars.len() && (T_START..=T_END).contains(&(chars[i] as u32)) {
                syl += (chars[i] as u32) - T_BASE;
                i += 1;
            }
            if let Some(composed) = char::from_u32(syl) {
                out.push(composed);
            }
            continue;
        }
        // Precomposed LV syllable followed by trailing Jamo T
        if (S_BASE..=(S_BASE + 19 * V_COUNT * T_COUNT - 1)).contains(&c0)
            && (c0 - S_BASE).is_multiple_of(T_COUNT)
            && i + 1 < chars.len()
            && (T_START..=T_END).contains(&(chars[i + 1] as u32))
        {
            let syl = c0 + ((chars[i + 1] as u32) - T_BASE);
            if let Some(composed) = char::from_u32(syl) {
                out.push(composed);
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Truncates a display filename in the middle strictly on Unicode extended grapheme cluster
/// boundaries after Hangul NFD->NFC display composition, so Korean syllables, combining marks,
/// and ZWJ emojis are never split across `…`.
fn truncate_middle(s: &str, max_graphemes: usize) -> String {
    let normalized = compose_hangul_for_display(s);
    let graphemes: Vec<&str> = normalized.graphemes(true).collect();
    if graphemes.len() <= max_graphemes {
        return normalized;
    }
    let keep_end = (max_graphemes / 3).max(4).min(max_graphemes.saturating_sub(2));
    let keep_start = max_graphemes.saturating_sub(keep_end + 1);
    let start: String = graphemes[..keep_start].concat();
    let end: String = graphemes[graphemes.len() - keep_end..].concat();
    format!("{start}…{end}")
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_thumbnail_lru_never_exceeds_cap_within_single_folder() {
        let mut cache: LruCache<PathBuf, u32> =
            LruCache::new(NonZeroUsize::new(MAX_BROWSER_THUMBNAILS).unwrap());
        for i in 0..600u32 {
            let p = PathBuf::from(format!("/folder/img_{i:04}.jpg"));
            let _ = cache.push(p, i);
            assert!(cache.len() <= MAX_BROWSER_THUMBNAILS);
        }
        assert_eq!(cache.len(), MAX_BROWSER_THUMBNAILS);
        assert!(!cache.contains(&PathBuf::from("/folder/img_0000.jpg")));
        assert!(cache.contains(&PathBuf::from("/folder/img_0599.jpg")));
    }

    #[test]
    fn truncate_middle_handles_macos_nfd_korean_combining_and_emoji_graphemes() {
        // Exact example from Codex: `주술회전- 021권.zip` in NFC vs macOS APFS NFD
        let nfc_short = "주술회전- 021권.zip";
        // NFD decomposed Hangul Jamo for `주술회전- 021권.zip`
        let nfd_short = "\u{110C}\u{116E}\u{1109}\u{116E}\u{11AF}\u{1112}\u{116C}\u{110C}\u{1165}\u{11AB}- 021\u{1100}\u{116F}\u{11AB}.zip";
        assert_eq!(truncate_middle(nfc_short, 20), "주술회전- 021권.zip");
        assert_eq!(truncate_middle(nfd_short, 20), "주술회전- 021권.zip");

        // Long filename forcing middle truncation: NFC & NFD must yield identical output with
        // zero split Hangul Jamo (`\u{1100}..=\u{11FF}`) and intact `.zip` extension!
        let nfc_long = "한국웹소설모음집_주술회전- 021권.zip";
        let nfd_long = format!(
            "\u{1112}\u{1161}\u{11AB}\u{1100}\u{116E}\u{11A8}\u{110B}\u{1170}\u{11B8}\u{1109}\u{1169}\u{1109}\u{1165}\u{11AF}\u{1106}\u{1169}\u{110B}\u{1173}\u{11B7}\u{110C}\u{1175}\u{11B8}_{nfd_short}"
        );
        let t_nfc = truncate_middle(nfc_long, 16);
        let t_nfd = truncate_middle(&nfd_long, 16);
        assert_eq!(t_nfc, t_nfd);
        assert!(t_nfd.ends_with(".zip"));
        assert!(t_nfd.contains('…'));
        assert!(
            !t_nfd.chars().any(|c| ('\u{1100}'..='\u{11FF}').contains(&c)),
            "no stray Hangul Jamo may remain: {t_nfd:?}"
        );

        // Combining marks (`e\u{0301}`) and ZWJ family emoji (`👨‍👩‍👧‍👦`) must never split
        let combining = "cafe\u{0301}_re\u{0301}sume\u{0301}_final_draft.txt";
        let t_comb = truncate_middle(combining, 14);
        assert!(t_comb.ends_with(".txt"));
        assert!(!t_comb.starts_with('\u{0301}') && !t_comb.contains("…\u{0301}"));

        let emoji_name = "family_👨‍👩‍👧‍👦_vacation_🇰🇷_album_2026.zip";
        let t_emoji = truncate_middle(emoji_name, 16);
        assert!(t_emoji.ends_with(".zip"));
        assert!(t_emoji.contains("👨‍👩‍👧‍👦"));
    }
}
