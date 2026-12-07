use crate::browser::{BrowserAction, FileBrowserState};
use crate::keymap::map_key_event;
use crate::overlays::{
    BookmarkPanelAction, BookmarksPanelState, ImageListAction, ImageListState,
};
use crate::ui::{OverlayContext, ToastMessage, build_overlay_ui};
use hv_cache::{CacheKey, CacheLookup, ImageCacheManager};
use hv_core::{
    AppAction, AppConfig, BookmarkEntry, BookmarkStore, ContainerKind, DecodedImage, FitMode,
    PageLayoutMode, ViewState, WheelBehavior,
};
use hv_platform_macos::MonitorColorProfile;
use hv_renderer::{
    DEFAULT_MAX_VRAM_BYTES, FrameStatus, GpuRenderer, ImageDrawLayout, ImageSlot, QuadSlot,
    TextureKey,
};
use hv_vfs::{
    ArchiveContainer, ContainerDirection, FolderContainer, ImageContainer,
    find_adjacent_container, is_supported_archive,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Theme, Window, WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Browser,
    Viewer,
}

#[derive(Debug, Clone)]
pub enum UserEvent {
    ImageDecoded(CacheKey),
    ThumbnailReady {
        generation: u64,
        path: PathBuf,
        width: u32,
        height: u32,
        rgba: Option<Vec<u8>>,
    },
}

/// Loads native macOS system fonts (San Francisco, AppleGothic for Korean/CJK, Apple Symbols, Monaco)
/// into egui so UI text and Korean/CJK filenames render crisply with zero missing glyphs.
fn configure_system_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let proportional_candidates: &[(&str, &str)] = &[
        ("sf_pro", "/System/Library/Fonts/SFNS.ttf"),
        ("apple_gothic", "/System/Library/Fonts/Supplemental/AppleGothic.ttf"),
        ("apple_sd_gothic", "/System/Library/Fonts/AppleSDGothicNeo.ttc"),
        ("apple_symbols", "/System/Library/Fonts/Apple Symbols.ttf"),
    ];

    let mut prop_list = Vec::new();
    for (name, path) in proportional_candidates {
        // Skip heavy TTC if AppleGothic.ttf already loaded
        if *name == "apple_sd_gothic" && prop_list.iter().any(|n| n == "apple_gothic") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert((*name).to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
            prop_list.push((*name).to_owned());
        }
    }

    let mut mono_list = Vec::new();
    for (name, path) in [
        ("sf_mono", "/System/Library/Fonts/SFNSMono.ttf"),
        ("monaco", "/System/Library/Fonts/Monaco.ttf"),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert((*name).to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
            mono_list.push((*name).to_owned());
            break;
        }
    }
    for fallback in &prop_list {
        mono_list.push(fallback.clone());
    }

    if !prop_list.is_empty() {
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .splice(0..0, prop_list);
    }
    if !mono_list.is_empty() {
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .splice(0..0, mono_list);
    }

    ctx.set_fonts(fonts);
}

/// Applies a cohesive, high-contrast Dark Studio theme (Honeyview / Lightroom style)
/// so all buttons, breadcrumbs, sidebar labels, and overlays remain razor-sharp
/// regardless of macOS Light/Dark system appearance.
fn configure_studio_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();

    visuals.dark_mode = true;
    visuals.override_text_color = None;

    // Surfaces
    visuals.panel_fill = egui::Color32::from_rgb(24, 25, 30);
    visuals.window_fill = egui::Color32::from_rgb(26, 27, 33);
    visuals.extreme_bg_color = egui::Color32::from_rgb(16, 17, 21);
    visuals.faint_bg_color = egui::Color32::from_rgb(32, 34, 42);

    // Borders & strokes
    visuals.window_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(56, 60, 72));
    visuals.window_corner_radius = egui::CornerRadius::same(10);

    // Selection (Honeyview warm gold accent)
    visuals.selection.bg_fill = egui::Color32::from_rgb(66, 56, 28);
    visuals.selection.stroke = egui::Stroke::new(1.2, egui::Color32::from_rgb(245, 204, 84));

    // Widgets: Non-interactive (labels, separators)
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(24, 25, 30);
    visuals.widgets.noninteractive.weak_bg_fill = egui::Color32::from_rgb(24, 25, 30);
    visuals.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(48, 51, 62));
    visuals.widgets.noninteractive.fg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(228, 232, 240));
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Inactive (resting buttons, combo boxes)
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(42, 45, 55);
    visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(38, 41, 50);
    visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(64, 68, 82));
    visuals.widgets.inactive.fg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(236, 239, 246));
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Hovered
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(56, 60, 74);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(50, 54, 66);
    visuals.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(108, 114, 134));
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Active (pressed)
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(72, 77, 94);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(64, 69, 85);
    visuals.widgets.active.bg_stroke =
        egui::Stroke::new(1.2, egui::Color32::from_rgb(245, 204, 84));
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Open (dropdown open)
    visuals.widgets.open.bg_fill = egui::Color32::from_rgb(52, 56, 68);
    visuals.widgets.open.weak_bg_fill = egui::Color32::from_rgb(46, 50, 62);
    visuals.widgets.open.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(245, 204, 84));
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    visuals.widgets.open.corner_radius = egui::CornerRadius::same(6);

    visuals.hyperlink_color = egui::Color32::from_rgb(122, 192, 255);

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);

    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.item_spacing = egui::vec2(7.0, 6.0);
        });
    }
}

pub struct KkulPixApp {
    config: AppConfig,
    bookmarks: BookmarkStore,
    initial_path: Option<PathBuf>,
    mode: AppMode,
    browser: FileBrowserState,
    image_list: ImageListState,
    bookmarks_panel: BookmarksPanelState,

    window: Option<Arc<Window>>,
    renderer: Option<GpuRenderer>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,

    container: Option<Arc<dyn ImageContainer>>,
    current_index: usize,
    active_decoded: Option<Arc<DecodedImage>>,
    secondary_decoded: Option<Arc<DecodedImage>>,
    active_error: Option<String>,
    cache: ImageCacheManager,

    view_state: ViewState,
    modifiers: ModifiersState,
    cursor_physical: Option<(f32, f32)>,
    is_dragging: bool,
    last_drag_pos: Option<(f32, f32)>,
    last_left_click: Option<Instant>,
    wheel_accum: f32,
    webtoon_scroll_y: f32,
    webtoon_width_ratio: f32,
    anim_frame_index: usize,
    anim_playing: bool,
    anim_next_frame_at: Option<Instant>,
    monitor_profile: Option<MonitorColorProfile>,
    toast: Option<ToastMessage>,
}

fn default_browser_dir() -> PathBuf {
    if let Some(dirs) = directories::UserDirs::new() {
        if let Some(dl) = dirs.download_dir()
            && dl.exists()
        {
            return dl.to_path_buf();
        }
        return dirs.home_dir().to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

impl KkulPixApp {
    pub fn new(
        config: AppConfig,
        initial_path: Option<PathBuf>,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let wake_proxy = proxy.clone();
        let cache = ImageCacheManager::new(
            config.cache_memory_mb,
            config.prefetch_ahead,
            config.prefetch_behind,
            Arc::new(move |key| {
                let _ = wake_proxy.send_event(UserEvent::ImageDecoded(key));
            }),
        );

        let view_state = ViewState {
            layout_mode: config.default_layout_mode,
            last_double_direction: if config.last_double_direction.is_double() {
                config.last_double_direction
            } else {
                PageLayoutMode::DoubleLeftToRight
            },
            cover_single: config.cover_single,
            fit_mode: config.default_fit_mode,
            filter_mode: config.default_filter_mode,
            auto_rotate_exif: config.auto_rotate_exif,
            use_monitor_icc: config.use_monitor_icc,
            ..ViewState::default()
        };

        let egui_ctx = egui::Context::default();
        configure_system_fonts(&egui_ctx);
        configure_studio_theme(&egui_ctx);

        let start_dir = initial_path
            .as_ref()
            .and_then(|p| {
                if p.is_dir() {
                    Some(p.clone())
                } else {
                    p.parent().map(|parent| parent.to_path_buf())
                }
            })
            .unwrap_or_else(default_browser_dir);

        let browser = FileBrowserState::new(start_dir, proxy);
        let bookmarks = BookmarkStore::load();

        Self {
            config,
            bookmarks,
            initial_path,
            mode: AppMode::Browser,
            browser,
            image_list: ImageListState::default(),
            bookmarks_panel: BookmarksPanelState::default(),
            window: None,
            renderer: None,
            egui_ctx,
            egui_state: None,
            container: None,
            current_index: 0,
            active_decoded: None,
            secondary_decoded: None,
            active_error: None,
            cache,
            view_state,
            modifiers: ModifiersState::empty(),
            cursor_physical: None,
            is_dragging: false,
            last_drag_pos: None,
            last_left_click: None,
            wheel_accum: 0.0,
            webtoon_scroll_y: 0.0,
            webtoon_width_ratio: 0.78,
            anim_frame_index: 0,
            anim_playing: true,
            anim_next_frame_at: None,
            monitor_profile: None,
            toast: None,
        }
    }

    /// Reads the active macOS monitor's ICC color profile and updates the decoder cache.
    /// If the display profile changed while viewing an image, reloads with the new profile.
    fn sync_monitor_color_profile(&mut self, reload_if_changed: bool) {
        let detected = self
            .window
            .as_ref()
            .and_then(|w| hv_platform_macos::current_monitor_color_profile(w.as_ref()));

        if let Some(ref prof) = detected {
            let changed_name = self
                .monitor_profile
                .as_ref()
                .map(|p| p.name.as_str() != prof.name.as_str())
                .unwrap_or(true);
            if changed_name {
                tracing::info!(
                    "Detected display ICC profile: {} ({} bytes)",
                    prof.name,
                    prof.icc_bytes.len()
                );
            }
            self.monitor_profile = Some(prof.clone());
        }

        let target_icc = if self.view_state.use_monitor_icc {
            self.monitor_profile
                .as_ref()
                .map(|p| Arc::new(p.icc_bytes.clone()))
        } else {
            None
        };

        let icc_changed = self.cache.set_monitor_icc(target_icc);
        if icc_changed && reload_if_changed && self.container.is_some() {
            self.cache.reset_generation();
            if let Some(ref mut r) = self.renderer {
                r.clear_vram_textures();
            }
            self.active_decoded = None;
            self.secondary_decoded = None;
            self.load_current_image(false);
            if let Some(ref prof) = self.monitor_profile
                && self.view_state.use_monitor_icc
            {
                self.show_toast(format!("Display ICC: {}", prof.name));
            }
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(ToastMessage {
            text: msg.into(),
            expires_at: Instant::now() + Duration::from_millis(1600),
        });
        self.request_redraw();
    }

    fn request_redraw(&self) {
        if let Some(ref w) = self.window {
            w.request_redraw();
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.browser.navigate_to(path, None);
            self.mode = AppMode::Browser;
            self.update_window_title();
            self.request_redraw();
            return;
        }
        if is_supported_archive(&path) {
            self.open_archive_file(path);
            return;
        }
        self.open_image_file(path);
    }

    fn open_image_file(&mut self, path: PathBuf) {
        match FolderContainer::open_from_path(&path) {
            Ok((folder, start_index)) => {
                self.mode = AppMode::Viewer;
                self.set_container(Arc::new(folder), start_index, false);
            }
            Err(err) => {
                tracing::warn!("Could not open {}: {err}", path.display());
                self.show_toast(format!("Cannot open: {err}"));
            }
        }
    }

    fn current_bookmark_entry(&self) -> Option<BookmarkEntry> {
        let container = self.container.as_ref()?;
        let entry = container.entries().get(self.current_index)?;
        Some(BookmarkEntry {
            container_path: container.root_path().to_path_buf(),
            container_kind: container.kind(),
            display_name: container.display_name(),
            entry_name: entry.name.clone(),
            page_index: self.current_index,
            total_pages: container.len(),
            layout_mode: self.view_state.layout_mode,
            saved_at_unix: BookmarkEntry::now_unix(),
        })
    }

    fn record_current_auto_bookmark(&mut self) {
        if let Some(entry) = self.current_bookmark_entry() {
            self.bookmarks.record_last_position(entry);
            if let Err(err) = self.bookmarks.save() {
                tracing::warn!("Failed to save bookmarks: {err}");
            }
        }
    }

    fn persist_window_size(&mut self) {
        let Some(ref window) = self.window else {
            return;
        };
        if window.fullscreen().is_some() {
            return;
        }
        let phys = window.inner_size();
        if phys.width == 0 || phys.height == 0 {
            return;
        }
        let scale = window.scale_factor().max(0.5);
        let logical_w = ((phys.width as f64) / scale).round() as u32;
        let logical_h = ((phys.height as f64) / scale).round() as u32;
        if logical_w >= 480 && logical_h >= 360 {
            self.config.window_width = logical_w;
            self.config.window_height = logical_h;
            if let Err(err) = self.config.save() {
                tracing::warn!("Failed to save config: {err}");
            }
        }
    }

    fn persist_view_preferences(&mut self) {
        self.config.default_layout_mode = self.view_state.layout_mode;
        self.config.last_double_direction = self.view_state.last_double_direction;
        self.config.cover_single = self.view_state.cover_single;
        self.config.use_monitor_icc = self.view_state.use_monitor_icc;
        if let Err(err) = self.config.save() {
            tracing::warn!("Failed to save view preferences: {err}");
        }
    }

    fn persist_state_on_exit(&mut self) {
        self.record_current_auto_bookmark();
        self.config.default_layout_mode = self.view_state.layout_mode;
        self.config.last_double_direction = self.view_state.last_double_direction;
        self.config.cover_single = self.view_state.cover_single;
        self.config.use_monitor_icc = self.view_state.use_monitor_icc;
        self.persist_window_size();
    }

    fn open_bookmark_entry(&mut self, bm: BookmarkEntry) {
        self.bookmarks_panel.open = false;
        self.image_list.close();

        match bm.container_kind {
            ContainerKind::Archive => match ArchiveContainer::open(&bm.container_path) {
                Ok(archive) => {
                    let target = bm.page_index.min(archive.len().saturating_sub(1));
                    let name = archive.display_name();
                    let total = archive.len();
                    self.mode = AppMode::Viewer;
                    self.set_container(Arc::new(archive), target, false);
                    self.show_toast(format!("Resumed: {name} [{}/{}]", target + 1, total));
                }
                Err(err) => {
                    self.show_toast(format!("Cannot resume archive: {err}"));
                }
            },
            ContainerKind::Folder => match FolderContainer::open_from_path(&bm.container_path) {
                Ok((folder, _)) => {
                    let target = folder
                        .entries()
                        .iter()
                        .position(|e| e.name == bm.entry_name)
                        .unwrap_or_else(|| bm.page_index.min(folder.len().saturating_sub(1)));
                    let name = folder.display_name();
                    let total = folder.len();
                    self.mode = AppMode::Viewer;
                    self.set_container(Arc::new(folder), target, false);
                    self.show_toast(format!("Resumed: {name} [{}/{}]", target + 1, total));
                }
                Err(err) => {
                    self.show_toast(format!("Cannot resume folder: {err}"));
                }
            },
        }
    }

    fn open_archive_file(&mut self, path: PathBuf) {
        match ArchiveContainer::open(&path) {
            Ok(archive) => {
                let saved = self.bookmarks.find_last_position(archive.root_path()).cloned();
                let (start_index, resumed) = match saved {
                    Some(bm) if bm.page_index > 0 && bm.page_index < archive.len() => {
                        (bm.page_index, true)
                    }
                    _ => (0, false),
                };
                let name = archive.display_name();
                let count = archive.len();
                self.mode = AppMode::Viewer;
                self.set_container(Arc::new(archive), start_index, false);
                if resumed {
                    self.show_toast(format!(
                        "Resumed {name} at [{}/{}]",
                        start_index + 1,
                        count
                    ));
                } else {
                    self.show_toast(format!("Archive: {name} ({count} images)"));
                }
            }
            Err(err) => {
                tracing::warn!("Could not open archive {}: {err}", path.display());
                self.show_toast(format!("Cannot open archive: {err}"));
            }
        }
    }

    fn toggle_browser(&mut self) {
        match self.mode {
            AppMode::Viewer => {
                if let Some(ref container) = self.container {
                    match container.kind() {
                        ContainerKind::Folder => {
                            let cur_path = container
                                .entries()
                                .get(self.current_index)
                                .map(|e| e.path.clone());
                            let dir = container.root_path().to_path_buf();
                            self.browser.navigate_to(dir, cur_path.as_deref());
                        }
                        ContainerKind::Archive => {
                            let archive_path = container.root_path().to_path_buf();
                            if let Some(parent) = archive_path.parent() {
                                self.browser
                                    .navigate_to(parent.to_path_buf(), Some(&archive_path));
                            }
                        }
                    }
                }
                self.mode = AppMode::Browser;
                self.is_dragging = false;
                self.last_drag_pos = None;
                self.update_window_title();
                self.request_redraw();
            }
            AppMode::Browser => {
                if self.container.is_some() {
                    self.mode = AppMode::Viewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if let Some(act) = self.browser.activate_selected() {
                    match act {
                        BrowserAction::OpenImage(img_path) => self.open_image_file(img_path),
                        BrowserAction::OpenArchive(arc_path) => self.open_archive_file(arc_path),
                        _ => {}
                    }
                }
            }
        }
    }

    fn handle_image_list_key_event(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let Some(ref container) = self.container else {
            self.image_list.close();
            return;
        };
        let entries = container.entries();

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.image_list.close();
                self.request_redraw();
            }
            Key::Named(NamedKey::Enter) => {
                let target = self.image_list.selected_index;
                self.image_list.close();
                self.navigate_to(target);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.image_list.move_selection(entries, 1);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.image_list.move_selection(entries, -1);
                self.request_redraw();
            }
            Key::Named(NamedKey::PageDown) => {
                self.image_list.move_selection(entries, 12);
                self.request_redraw();
            }
            Key::Named(NamedKey::PageUp) => {
                self.image_list.move_selection(entries, -12);
                self.request_redraw();
            }
            Key::Named(NamedKey::Home) if !self.image_list.filter_focused => {
                self.image_list.select_edge(entries, false);
                self.request_redraw();
            }
            Key::Named(NamedKey::End) if !self.image_list.filter_focused => {
                self.image_list.select_edge(entries, true);
                self.request_redraw();
            }
            _ => {}
        }
    }

    fn handle_browser_key_event(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        if event.state != ElementState::Pressed {
            return;
        }
        let cmd = self.modifiers.super_key();
        let shift = self.modifiers.shift_key();

        // Always allow Cmd shortcuts even while typing in the search filter
        if let Key::Character(ref s) = event.logical_key {
            match s.to_ascii_lowercase().as_str() {
                "q" | "w" if cmd => {
                    self.persist_state_on_exit();
                    event_loop.exit();
                    return;
                }
                "o" if cmd => {
                    if let Some(path) = hv_platform_macos::open_image_dialog() {
                        self.open_path(path);
                    }
                    return;
                }
                "r" if cmd && shift => {
                    self.browser.reveal_selected_in_finder();
                    return;
                }
                _ => {}
            }
        }

        // Let egui TextEdit consume typing when search box or rename dialog is active
        if self.browser.is_text_input_active() {
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                if self.browser.rename_dialog.is_some() {
                    self.browser.rename_dialog = None;
                } else {
                    self.browser.search_query.clear();
                }
                self.request_redraw();
            }
            return;
        }

        match &event.logical_key {
            Key::Named(NamedKey::F3) => {
                self.bookmarks_panel.open = !self.bookmarks_panel.open;
                self.request_redraw();
            }
            Key::Named(NamedKey::F2) => {
                self.browser.start_rename_selected();
                self.request_redraw();
            }
            Key::Named(NamedKey::Delete) => {
                if let Some(msg) = self.browser.trash_selected() {
                    self.show_toast(msg);
                }
            }
            Key::Named(NamedKey::Backspace) if cmd => {
                if let Some(msg) = self.browser.trash_selected() {
                    self.show_toast(msg);
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.browser.move_selection(1);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.browser.move_selection(-1);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                let step = self.browser.grid_columns.max(1) as isize;
                self.browser.move_selection(step);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowUp) => {
                let step = self.browser.grid_columns.max(1) as isize;
                self.browser.move_selection(-step);
                self.request_redraw();
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                match self.browser.activate_selected() {
                    Some(BrowserAction::OpenImage(img_path)) => self.open_image_file(img_path),
                    Some(BrowserAction::OpenArchive(arc_path)) => self.open_archive_file(arc_path),
                    _ => {
                        self.update_window_title();
                        self.request_redraw();
                    }
                }
            }
            Key::Named(NamedKey::Backspace) => {
                self.browser.navigate_up();
                self.update_window_title();
                self.request_redraw();
            }
            Key::Named(NamedKey::Escape) => {
                if self.container.is_some() {
                    self.mode = AppMode::Viewer;
                    self.update_window_title();
                    self.request_redraw();
                } else {
                    self.persist_state_on_exit();
                    event_loop.exit();
                }
            }
            Key::Character(s) if s.eq_ignore_ascii_case("f") && !cmd => {
                self.toggle_browser();
            }
            _ => {}
        }
    }

    fn set_container(
        &mut self,
        container: Arc<dyn ImageContainer>,
        start_index: usize,
        notify: bool,
    ) {
        // Auto-save reading position of the previous container before switching
        self.record_current_auto_bookmark();
        self.image_list.close();

        let name = container.display_name();
        let count = container.len();
        let kind_label = match container.kind() {
            ContainerKind::Folder => "Folder",
            ContainerKind::Archive => "Archive",
        };
        self.container = Some(container);
        self.current_index = start_index.min(count.saturating_sub(1));
        self.cache.reset_generation();
        if let Some(ref mut r) = self.renderer {
            r.clear_vram_textures();
        }
        self.active_decoded = None;
        self.secondary_decoded = None;
        self.active_error = None;
        self.webtoon_scroll_y = 0.0;
        self.load_current_image(true);
        if notify {
            self.show_toast(format!("{kind_label}: {name} ({count} images)"));
        }
    }

    fn load_current_image(&mut self, reset_view: bool) {
        let Some(ref container) = self.container else {
            self.update_window_title();
            return;
        };

        self.secondary_decoded = None;

        let container_dyn = Arc::clone(container);
        let lookup = self
            .cache
            .request_and_prefetch(&container_dyn, self.current_index);

        match lookup {
            CacheLookup::Hit(decoded) => {
                self.apply_active_decoded(decoded, reset_view);
            }
            CacheLookup::Loading => {
                self.active_decoded = None;
                self.active_error = None;
                self.update_window_title();
            }
            CacheLookup::Error(err) => {
                self.active_decoded = None;
                self.active_error = Some(err);
                self.update_window_title();
            }
        }
        self.request_redraw();
    }

    fn is_wide_image(&self, decoded: &DecodedImage) -> bool {
        let combined = self
            .view_state
            .transform
            .combined_matrix(decoded.orientation, self.view_state.auto_rotate_exif);
        let (w, h) = decoded.oriented_dimensions(combined);
        w > h
    }

    /// Returns true if two-page mode should attempt pairing `current_index` with `current_index + 1`.
    fn should_attempt_pair(&self) -> bool {
        if !self.view_state.layout_mode.is_double() {
            return false;
        }
        let Some(ref container) = self.container else {
            return false;
        };
        if self.current_index + 1 >= container.len() {
            return false;
        }
        if self.view_state.cover_single && self.current_index == 0 {
            return false;
        }
        if self.view_state.smart_wide_single
            && let Some(ref primary) = self.active_decoded
            && self.is_wide_image(primary)
        {
            return false;
        }
        true
    }

    /// Attempts to pair `current_index + 1` as the secondary page if decoded and not a wide spread.
    fn sync_secondary_page(&mut self, reset_view: bool) {
        if !self.should_attempt_pair() {
            self.secondary_decoded = None;
            return;
        }

        let sec_idx = self.current_index + 1;
        match self.cache.get(sec_idx) {
            CacheLookup::Hit(sec) => {
                if self.view_state.smart_wide_single && self.is_wide_image(&sec) {
                    self.secondary_decoded = None;
                    return;
                }
                let generation = self.cache.generation();
                let key = TextureKey {
                    generation,
                    index: sec_idx,
                };
                if let Some(ref mut renderer) = self.renderer {
                    let primary_key = TextureKey {
                        generation,
                        index: self.current_index,
                    };
                    let combined_bytes = self
                        .active_decoded
                        .as_ref()
                        .map(|p| (p.width as usize) * (p.height as usize) * 4)
                        .unwrap_or(0)
                        .saturating_add((sec.width as usize) * (sec.height as usize) * 4);
                    let slot_cap = if combined_bytes > DEFAULT_MAX_VRAM_BYTES {
                        Some(DEFAULT_MAX_VRAM_BYTES / 2)
                    } else {
                        None
                    };
                    renderer.set_protected_textures(&[primary_key, key]);
                    if let Err(err) = renderer.ensure_texture_for_display(key, &sec, slot_cap) {
                        self.secondary_decoded = None;
                        self.show_toast(format!("2P VRAM limit: {err}"));
                        return;
                    }
                }
                self.secondary_decoded = Some(sec);
                self.recompute_view_bounds(reset_view);
            }
            _ => {
                self.secondary_decoded = None;
            }
        }
    }

    fn recompute_view_bounds(&mut self, reset_view: bool) {
        let (dw, dh) = self.active_display_dims();
        let (vw, vh) = self.viewport_physical();
        if dw == 0 || dh == 0 {
            return;
        }
        if reset_view {
            self.view_state
                .on_image_changed(self.config.default_fit_mode, dw, dh, vw, vh);
        } else {
            self.view_state.clamp_pan(dw, dh, vw, vh);
        }
    }

    fn apply_active_decoded(&mut self, decoded: Arc<DecodedImage>, reset_view: bool) {
        let generation = self.cache.generation();
        let key = TextureKey {
            generation,
            index: self.current_index,
        };

        if let Some(ref mut renderer) = self.renderer {
            renderer.set_protected_textures(&[key]);
            if let Err(err) = renderer.ensure_texture(key, &decoded) {
                self.active_error = Some(err.to_string());
                self.active_decoded = Some(decoded);
                self.secondary_decoded = None;
                self.update_window_title();
                return;
            }
        }

        if reset_view {
            self.view_state.transform.reset();
        }
        self.active_error = None;
        self.active_decoded = Some(decoded);
        self.reset_animation_for_active();

        // Try pairing N+1 immediately if already decoded, then compute unified spread fit/pan
        self.sync_secondary_page(false);
        self.recompute_view_bounds(reset_view);
        self.update_window_title();
        self.preupload_neighbors_to_vram();
    }

    fn reset_animation_for_active(&mut self) {
        self.anim_frame_index = 0;
        self.anim_playing = true;
        if let Some(ref dec) = self.active_decoded
            && dec.is_animated()
        {
            let key = TextureKey {
                generation: self.cache.generation(),
                index: self.current_index,
            };
            if let Some(ref mut r) = self.renderer {
                r.update_texture_pixels(key, dec.frame_rgba(0));
            }
            let delay = Duration::from_millis(dec.frame_delay_ms(0) as u64);
            self.anim_next_frame_at = Some(Instant::now() + delay);
        } else {
            self.anim_next_frame_at = None;
        }
    }

    fn step_animation_frame(&mut self, delta: isize, pause: bool) {
        let Some(ref dec) = self.active_decoded else {
            return;
        };
        if !dec.is_animated() {
            return;
        }
        let count = dec.frame_count() as isize;
        let next = (self.anim_frame_index as isize + delta).rem_euclid(count) as usize;
        self.anim_frame_index = next;

        let key = TextureKey {
            generation: self.cache.generation(),
            index: self.current_index,
        };
        if let Some(ref mut r) = self.renderer {
            r.update_texture_pixels(key, dec.frame_rgba(next));
        }

        if pause {
            self.anim_playing = false;
            self.anim_next_frame_at = None;
        } else if self.anim_playing {
            let delay = Duration::from_millis(dec.frame_delay_ms(next) as u64);
            self.anim_next_frame_at = Some(Instant::now() + delay);
        }
        self.request_redraw();
    }

    /// Uploads already-decoded neighbors (N+1, N+2, N+3, N-1) to Metal VRAM so next page flip is <1ms.
    fn preupload_neighbors_to_vram(&mut self) {
        let Some(ref folder) = self.container else {
            return;
        };
        let Some(ref mut renderer) = self.renderer else {
            return;
        };

        let generation = self.cache.generation();
        let mut protected = Vec::with_capacity(2);
        protected.push(TextureKey {
            generation,
            index: self.current_index,
        });
        if self.secondary_decoded.is_some() {
            protected.push(TextureKey {
                generation,
                index: self.current_index + 1,
            });
        }
        renderer.set_protected_textures(&protected);
        let total = folder.len();
        let mut neighbors = Vec::with_capacity(4);
        for d in 1..=3 {
            if self.current_index + d < total {
                neighbors.push(self.current_index + d);
            }
        }
        if self.current_index > 0 {
            neighbors.push(self.current_index - 1);
        }

        for idx in neighbors {
            let key = TextureKey {
                generation,
                index: idx,
            };
            if renderer.has_texture(key) {
                continue;
            }
            if let CacheLookup::Hit(img) = self.cache.get(idx) {
                let _ = renderer.try_ensure_texture_prefetch(key, &img);
            }
        }
    }

    fn active_display_dims(&self) -> (u32, u32) {
        let Some(ref dec) = self.active_decoded else {
            return (0, 0);
        };
        let combined = self
            .view_state
            .transform
            .combined_matrix(dec.orientation, self.view_state.auto_rotate_exif);
        let (pw, ph) = dec.oriented_dimensions(combined);

        if let Some(ref sec) = self.secondary_decoded {
            let sec_combined = self
                .view_state
                .transform
                .combined_matrix(sec.orientation, self.view_state.auto_rotate_exif);
            let (sw, sh) = sec.oriented_dimensions(sec_combined);
            let ref_h = (ph as f32).max(sh as f32).max(1.0);
            let p_virt_w = pw as f32 * (ref_h / (ph as f32).max(1.0));
            let s_virt_w = sw as f32 * (ref_h / (sh as f32).max(1.0));
            (
                (p_virt_w + s_virt_w).round().max(1.0) as u32,
                ref_h.round().max(1.0) as u32,
            )
        } else {
            (pw, ph)
        }
    }

    fn viewport_physical(&self) -> (u32, u32) {
        self.renderer
            .as_ref()
            .map(|r| r.viewport_size())
            .unwrap_or((1, 1))
    }

    fn update_window_title(&self) {
        let Some(ref window) = self.window else {
            return;
        };
        if self.mode == AppMode::Browser {
            let folder_name = self
                .browser
                .current_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| self.browser.current_dir.display().to_string());
            window.set_title(&format!("{folder_name} — KkulPix"));
            return;
        }
        let Some(ref folder) = self.container else {
            window.set_title("KkulPix");
            return;
        };
        let Some(entry) = folder.entries().get(self.current_index) else {
            window.set_title("KkulPix");
            return;
        };

        let sec_entry = if self.secondary_decoded.is_some() {
            folder.entries().get(self.current_index + 1)
        } else {
            None
        };

        let title = if let Some(ref dec) = self.active_decoded {
            let (dw, dh) = self.active_display_dims();
            let (vw, vh) = self.viewport_physical();
            let zoom_pct = self.view_state.effective_zoom(dw, dh, vw, vh) * 100.0;
            if let Some(sec) = sec_entry {
                let names = match self.view_state.layout_mode {
                    PageLayoutMode::DoubleRightToLeft => format!("{} | {}", sec.name, entry.name),
                    _ => format!("{} | {}", entry.name, sec.name),
                };
                format!(
                    "[{}-{}/{}] {} ({}, {:.0}%) — KkulPix",
                    self.current_index + 1,
                    self.current_index + 2,
                    folder.len(),
                    names,
                    self.view_state.layout_mode.label(),
                    zoom_pct
                )
            } else {
                format!(
                    "[{}/{}] {} ({}×{}, {:.0}%) — KkulPix",
                    self.current_index + 1,
                    folder.len(),
                    entry.name,
                    dec.width,
                    dec.height,
                    zoom_pct
                )
            }
        } else {
            format!(
                "[{}/{}] {} — KkulPix",
                self.current_index + 1,
                folder.len(),
                entry.name
            )
        };
        window.set_title(&title);
    }

    fn navigate_next(&mut self) {
        let step = if self.secondary_decoded.is_some() { 2 } else { 1 };
        self.navigate_delta(step);
    }

    fn navigate_prev(&mut self) {
        if !self.view_state.layout_mode.is_double() || self.current_index <= 1 {
            self.navigate_delta(-1);
            return;
        }

        let prev_1 = self.current_index - 1;
        let prev_2 = self.current_index - 2;

        // Keep cover (0) alone when cover_single is enabled
        if self.view_state.cover_single && prev_2 == 0 {
            self.navigate_to(prev_1);
            return;
        }

        // If N-1 or N-2 is already cached and is a wide landscape spread, step back by 1
        if self.view_state.smart_wide_single {
            if let CacheLookup::Hit(img) = self.cache.get(prev_1)
                && self.is_wide_image(&img)
            {
                self.navigate_to(prev_1);
                return;
            }
            if let CacheLookup::Hit(img) = self.cache.get(prev_2)
                && self.is_wide_image(&img)
            {
                self.navigate_to(prev_1);
                return;
            }
        }

        self.navigate_to(prev_2);
    }

    fn webtoon_column_width(&self) -> f32 {
        let (vw, _) = self.viewport_physical();
        let vw = vw.max(1) as f32;
        (vw * self.webtoon_width_ratio).clamp(240.0, vw * 2.0)
    }

    fn webtoon_page_metrics(&self, decoded: &DecodedImage) -> (f32, f32) {
        let combined = self
            .view_state
            .transform
            .combined_matrix(decoded.orientation, self.view_state.auto_rotate_exif);
        let (dw, dh) = decoded.oriented_dimensions(combined);
        let col_w = self.webtoon_column_width();
        let zoom = col_w / (dw.max(1) as f32);
        let rendered_h = (dh.max(1) as f32) * zoom;
        (zoom, rendered_h)
    }

    /// Scrolls the continuous vertical webtoon strip by `delta_y` physical pixels (>0 scrolls down).
    /// Automatically advances/rewinds `current_index` so only pages near the viewport stay in VRAM.
    fn scroll_webtoon(&mut self, delta_y: f32) {
        let Some(ref container) = self.container else {
            return;
        };
        let total = container.len();
        if total == 0 {
            return;
        }
        let (_, vh) = self.viewport_physical();
        let vh = vh.max(1) as f32;

        self.webtoon_scroll_y += delta_y;
        let start_idx = self.current_index;

        // Scroll forward across page boundaries
        while self.current_index + 1 < total {
            let cur_img = match self.cache.get(self.current_index) {
                CacheLookup::Hit(img) => img,
                _ => break,
            };
            let (_, cur_h) = self.webtoon_page_metrics(&cur_img);
            if self.webtoon_scroll_y >= cur_h {
                self.webtoon_scroll_y -= cur_h;
                self.current_index += 1;
            } else {
                break;
            }
        }

        // Scroll backward across page boundaries
        while self.webtoon_scroll_y < 0.0 && self.current_index > 0 {
            let prev_idx = self.current_index - 1;
            match self.cache.get(prev_idx) {
                CacheLookup::Hit(prev_img) => {
                    let (_, prev_h) = self.webtoon_page_metrics(&prev_img);
                    self.current_index = prev_idx;
                    self.webtoon_scroll_y += prev_h;
                }
                _ => {
                    self.webtoon_scroll_y = 0.0;
                    break;
                }
            }
        }

        // Clamp top of first page
        if self.current_index == 0 && self.webtoon_scroll_y < 0.0 {
            self.webtoon_scroll_y = 0.0;
        }

        // Clamp bottom of last page
        if self.current_index + 1 == total
            && let CacheLookup::Hit(last_img) = self.cache.get(self.current_index)
        {
            let (_, last_h) = self.webtoon_page_metrics(&last_img);
            let max_scroll = (last_h - vh).max(0.0);
            if self.webtoon_scroll_y > max_scroll {
                self.webtoon_scroll_y = max_scroll;
            }
        }

        if self.current_index != start_idx {
            let container_dyn = Arc::clone(container);
            match self
                .cache
                .request_and_prefetch(&container_dyn, self.current_index)
            {
                CacheLookup::Hit(img) => {
                    self.active_decoded = Some(img);
                    self.active_error = None;
                }
                CacheLookup::Error(err) => {
                    self.active_error = Some(err);
                }
                CacheLookup::Loading => {}
            }
            self.preupload_neighbors_to_vram();
            self.update_window_title();
        }

        self.request_redraw();
    }

    /// Plans ALL visible Webtoon pages for the current frame first, protects their texture keys
    /// together, and uploads them within the 256 MiB Metal VRAM cap (auto-downscaling if needed)
    /// so no visible page is evicted mid-frame or silently dropped.
    fn build_webtoon_strip(&mut self) -> Option<ImageDrawLayout> {
        let container = self.container.as_ref()?.clone();
        let total = container.len();
        if total == 0 {
            return None;
        }
        let (_, vh) = self.viewport_physical();
        let vh_f = vh.max(1) as f32;
        let half_vh = vh_f * 0.5;
        let generation = self.cache.generation();

        // Phase 1: Plan the complete set of visible pages for this frame BEFORE touching VRAM.
        let mut planned: Vec<(Arc<DecodedImage>, QuadSlot)> = Vec::with_capacity(8);

        // Walk upward from current_index - 1 while visible above anchor top
        let mut up_bottom = -self.webtoon_scroll_y;
        let mut up_idx = self.current_index;
        while up_bottom > 0.0 && up_idx > 0 && planned.len() < 8 {
            up_idx -= 1;
            let CacheLookup::Hit(img) = self.cache.get(up_idx) else {
                break;
            };
            let key = TextureKey {
                generation,
                index: up_idx,
            };
            let (zoom, rendered_h) = self.webtoon_page_metrics(&img);
            let top_y = up_bottom - rendered_h;
            let combined = self
                .view_state
                .transform
                .combined_matrix(img.orientation, self.view_state.auto_rotate_exif);
            planned.push((
                img,
                QuadSlot {
                    key,
                    combined_matrix: combined,
                    offset_x: 0.0,
                    offset_y: (top_y + rendered_h * 0.5) - half_vh,
                    zoom,
                },
            ));
            up_bottom = top_y;
        }

        // Walk downward from current_index while visible within viewport
        let mut cur_top = -self.webtoon_scroll_y;
        let mut down_idx = self.current_index;
        while cur_top < vh_f && down_idx < total && planned.len() < 8 {
            let CacheLookup::Hit(img) = self.cache.get(down_idx) else {
                break;
            };
            let key = TextureKey {
                generation,
                index: down_idx,
            };
            let (zoom, rendered_h) = self.webtoon_page_metrics(&img);
            let bottom_y = cur_top + rendered_h;
            if bottom_y > 0.0 {
                let combined = self
                    .view_state
                    .transform
                    .combined_matrix(img.orientation, self.view_state.auto_rotate_exif);
                planned.push((
                    img,
                    QuadSlot {
                        key,
                        combined_matrix: combined,
                        offset_x: 0.0,
                        offset_y: (cur_top + rendered_h * 0.5) - half_vh,
                        zoom,
                    },
                ));
            }
            cur_top = bottom_y;
            down_idx += 1;
        }

        if planned.is_empty() {
            return None;
        }

        // Phase 2: Protect ALL visible pages together before uploading any of them.
        let visible_keys: Vec<TextureKey> = planned.iter().map(|(_, q)| q.key).collect();
        let total_raw_bytes: usize = planned
            .iter()
            .map(|(img, _)| {
                (img.width as usize)
                    .saturating_mul(img.height as usize)
                    .saturating_mul(4)
            })
            .fold(0usize, usize::saturating_add);
        let slot_budget = if total_raw_bytes > DEFAULT_MAX_VRAM_BYTES {
            Some(DEFAULT_MAX_VRAM_BYTES / planned.len().max(1))
        } else {
            None
        };

        let mut quads: Vec<QuadSlot> = Vec::with_capacity(planned.len());
        let mut upload_err: Option<String> = None;

        if let Some(ref mut r) = self.renderer {
            r.set_protected_textures(&visible_keys);
            for (img, quad) in planned {
                match r.ensure_texture_for_display(quad.key, &img, slot_budget) {
                    Ok(()) => quads.push(quad),
                    Err(err) => {
                        upload_err = Some(err.to_string());
                    }
                }
            }
        }

        if let Some(err) = upload_err {
            self.active_error = Some(err);
        } else if self
            .active_error
            .as_deref()
            .is_some_and(|e| e.contains("VRAM budget"))
        {
            self.active_error = None;
        }

        if quads.is_empty() {
            None
        } else {
            Some(ImageDrawLayout::Strip(quads))
        }
    }

    fn set_layout_mode(&mut self, mode: PageLayoutMode) {
        if mode.is_double() {
            self.view_state.last_double_direction = mode;
        }
        self.view_state.layout_mode = mode;
        self.persist_view_preferences();
        if mode.is_webtoon() {
            self.secondary_decoded = None;
            self.webtoon_scroll_y = 0.0;
            self.preupload_neighbors_to_vram();
            self.update_window_title();
        } else if self.active_decoded.is_some() {
            self.sync_secondary_page(false);
            let (dw, dh) = self.active_display_dims();
            let (vw, vh) = self.viewport_physical();
            if !self.view_state.lock_zoom {
                let fit = self.view_state.fit_mode;
                self.view_state.set_fit_mode(fit, dw, dh, vw, vh);
            } else {
                self.view_state.clamp_pan(dw, dh, vw, vh);
            }
            self.update_window_title();
        }
        let msg = match mode {
            PageLayoutMode::Single => "Single Page View (1P)",
            PageLayoutMode::DoubleLeftToRight => "Two-Page View: Left → Right (7)",
            PageLayoutMode::DoubleRightToLeft => "Two-Page View: Right → Left / Manga (6)",
            PageLayoutMode::Webtoon => "Webtoon Continuous Scroll Mode (3)",
        };
        self.show_toast(msg);
    }

    fn navigate_to(&mut self, new_index: usize) {
        let Some(ref folder) = self.container else {
            return;
        };
        if folder.is_empty() {
            return;
        }
        let clamped = new_index.min(folder.len() - 1);
        if clamped == self.current_index {
            return;
        }
        self.current_index = clamped;
        self.webtoon_scroll_y = 0.0;
        self.load_current_image(true);
    }

    fn navigate_delta(&mut self, delta: isize) {
        let Some(ref folder) = self.container else {
            return;
        };
        if folder.is_empty() {
            return;
        }
        let max_idx = (folder.len() - 1) as isize;
        let next = (self.current_index as isize + delta).clamp(0, max_idx) as usize;
        if next != self.current_index {
            self.navigate_to(next);
        } else if delta > 0 {
            self.show_toast("Last image in folder (press ] for next folder)");
        } else if delta < 0 {
            self.show_toast("First image in folder (press [ for previous folder)");
        }
    }

    fn switch_adjacent_folder(&mut self, direction: ContainerDirection) {
        let Some(ref container) = self.container else {
            return;
        };
        let current_root = container.root_path().to_path_buf();
        match find_adjacent_container(&current_root, direction) {
            Some(next_container) => {
                self.set_container(next_container, 0, true);
            }
            None => {
                let msg = match direction {
                    ContainerDirection::Next => "No next folder or archive",
                    ContainerDirection::Previous => "No previous folder or archive",
                };
                self.show_toast(msg);
            }
        }
    }

    fn handle_action(&mut self, action: AppAction, event_loop: &ActiveEventLoop) {
        let (dw, dh) = self.active_display_dims();
        let (vw, vh) = self.viewport_physical();

        match action {
            AppAction::NextImage => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.scroll_webtoon(vh as f32 * 0.8);
                } else {
                    self.navigate_next();
                }
            }
            AppAction::PrevImage => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.scroll_webtoon(-(vh as f32 * 0.8));
                } else {
                    self.navigate_prev();
                }
            }
            AppAction::ShiftPageForward => self.navigate_delta(1),
            AppAction::ShiftPageBackward => self.navigate_delta(-1),
            AppAction::JumpForward(n) => self.navigate_delta(n as isize),
            AppAction::JumpBackward(n) => self.navigate_delta(-(n as isize)),
            AppAction::FirstImage => self.navigate_to(0),
            AppAction::LastImage => {
                if let Some(ref f) = self.container
                    && !f.is_empty()
                {
                    self.navigate_to(f.len() - 1);
                }
            }
            AppAction::NextContainer => self.switch_adjacent_folder(ContainerDirection::Next),
            AppAction::PrevContainer => self.switch_adjacent_folder(ContainerDirection::Previous),

            AppAction::SetLayoutMode(mode) => self.set_layout_mode(mode),
            AppAction::ToggleDoublePage => {
                let target = if self.view_state.layout_mode.is_double() {
                    PageLayoutMode::Single
                } else {
                    self.view_state.last_double_direction
                };
                self.set_layout_mode(target);
            }
            AppAction::ToggleCoverSingle => {
                self.view_state.cover_single = !self.view_state.cover_single;
                self.persist_view_preferences();
                self.sync_secondary_page(false);
                self.update_window_title();
                let msg = if self.view_state.cover_single {
                    "Cover Page Alone: ON"
                } else {
                    "Cover Page Alone: OFF"
                };
                self.show_toast(msg);
            }

            AppAction::SetFitMode(mode) => {
                self.view_state.set_fit_mode(mode, dw, dh, vw, vh);
                self.update_window_title();
                self.show_toast(format!("View: {}", mode.label()));
            }
            AppAction::ToggleLockZoom => {
                self.view_state.lock_zoom = !self.view_state.lock_zoom;
                let msg = if self.view_state.lock_zoom {
                    "Zoom Locked (Cmd+K)"
                } else {
                    "Zoom Unlocked"
                };
                self.show_toast(msg);
            }
            AppAction::ZoomIn => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.webtoon_width_ratio = (self.webtoon_width_ratio * 1.12).clamp(0.25, 1.8);
                    self.request_redraw();
                } else {
                    let (cx, cy) = self
                        .cursor_physical
                        .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                    self.view_state
                        .zoom_at(self.config.zoom_step_factor, cx, cy, dw, dh, vw, vh);
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            AppAction::ZoomOut => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.webtoon_width_ratio = (self.webtoon_width_ratio / 1.12).clamp(0.25, 1.8);
                    self.request_redraw();
                } else {
                    let (cx, cy) = self
                        .cursor_physical
                        .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                    self.view_state.zoom_at(
                        1.0 / self.config.zoom_step_factor,
                        cx,
                        cy,
                        dw,
                        dh,
                        vw,
                        vh,
                    );
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            AppAction::ResetView => {
                self.view_state.transform.reset();
                self.view_state
                    .set_fit_mode(self.config.default_fit_mode, dw, dh, vw, vh);
                self.update_window_title();
                self.request_redraw();
            }

            AppAction::RotateCW => {
                self.view_state.transform.rotate_cw();
                let (ndw, ndh) = self.active_display_dims();
                self.view_state.clamp_pan(ndw, ndh, vw, vh);
                self.update_window_title();
                self.show_toast("Rotated 90° CW");
            }
            AppAction::RotateCCW => {
                self.view_state.transform.rotate_ccw();
                let (ndw, ndh) = self.active_display_dims();
                self.view_state.clamp_pan(ndw, ndh, vw, vh);
                self.update_window_title();
                self.show_toast("Rotated 90° CCW");
            }
            AppAction::FlipHorizontal => {
                self.view_state.transform.flip_horizontal();
                self.show_toast("Flipped Horizontally");
            }
            AppAction::FlipVertical => {
                self.view_state.transform.flip_vertical();
                self.show_toast("Flipped Vertically");
            }
            AppAction::ToggleInvertColors => {
                self.view_state.transform.invert_colors = !self.view_state.transform.invert_colors;
                let msg = if self.view_state.transform.invert_colors {
                    "Colors Inverted"
                } else {
                    "Normal Colors"
                };
                self.show_toast(msg);
            }
            AppAction::CycleFilterMode => {
                self.view_state.filter_mode = self.view_state.filter_mode.next();
                self.show_toast(format!("Filter: {}", self.view_state.filter_mode.label()));
            }
            AppAction::ToggleAutoRotateExif => {
                self.view_state.auto_rotate_exif = !self.view_state.auto_rotate_exif;
                let (ndw, ndh) = self.active_display_dims();
                self.view_state.clamp_pan(ndw, ndh, vw, vh);
                let msg = if self.view_state.auto_rotate_exif {
                    "EXIF Auto-Rotate: ON"
                } else {
                    "EXIF Auto-Rotate: OFF"
                };
                self.show_toast(msg);
            }
            AppAction::ToggleColorManagement => {
                self.view_state.use_monitor_icc = !self.view_state.use_monitor_icc;
                self.persist_view_preferences();
                self.sync_monitor_color_profile(true);
                let msg = if self.view_state.use_monitor_icc {
                    match self.monitor_profile.as_ref() {
                        Some(p) => format!("Color Management (ICC): ON ({})", p.name),
                        None => "Color Management (ICC): ON".to_string(),
                    }
                } else {
                    "Color Management (ICC): OFF (Raw)".to_string()
                };
                self.show_toast(msg);
            }

            AppAction::ToggleAnimPlayPause => {
                if let Some(ref dec) = self.active_decoded
                    && dec.is_animated()
                {
                    self.anim_playing = !self.anim_playing;
                    if self.anim_playing {
                        let delay =
                            Duration::from_millis(dec.frame_delay_ms(self.anim_frame_index) as u64);
                        self.anim_next_frame_at = Some(Instant::now() + delay);
                        self.show_toast("Animation: Playing");
                    } else {
                        self.anim_next_frame_at = None;
                        self.show_toast(format!(
                            "Animation: Paused ({}/{})",
                            self.anim_frame_index + 1,
                            dec.frame_count()
                        ));
                    }
                }
            }
            AppAction::AnimNextFrame => self.step_animation_frame(1, true),
            AppAction::AnimPrevFrame => self.step_animation_frame(-1, true),

            AppAction::ToggleUiHidden => {
                self.view_state.ui_hidden = !self.view_state.ui_hidden;
                self.request_redraw();
            }
            AppAction::EnterKeyPressed => {
                let is_archive = self
                    .container
                    .as_ref()
                    .is_some_and(|c| c.kind() == ContainerKind::Archive);
                if is_archive {
                    if self.image_list.open {
                        self.image_list.close();
                    } else {
                        self.image_list.open_at(self.current_index);
                    }
                } else {
                    self.view_state.ui_hidden = !self.view_state.ui_hidden;
                }
                self.request_redraw();
            }
            AppAction::ToggleImageList => {
                if self.container.is_some() {
                    if self.image_list.open {
                        self.image_list.close();
                    } else {
                        self.image_list.open_at(self.current_index);
                    }
                    self.request_redraw();
                }
            }
            AppAction::AddBookmark => {
                if let Some(bm) = self.current_bookmark_entry() {
                    let msg = format!(
                        "Bookmarked: {} [{}/{}]",
                        bm.display_name,
                        bm.page_index + 1,
                        bm.total_pages
                    );
                    self.bookmarks.add_manual_bookmark(bm);
                    let _ = self.bookmarks.save();
                    self.show_toast(msg);
                }
            }
            AppAction::ToggleBookmarksPanel => {
                self.bookmarks_panel.open = !self.bookmarks_panel.open;
                self.request_redraw();
            }
            AppAction::ToggleFullscreen => {
                if let Some(ref w) = self.window {
                    if w.fullscreen().is_some() {
                        w.set_fullscreen(None);
                    } else {
                        w.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    }
                }
            }
            AppAction::ToggleExifOverlay => {
                self.view_state.show_exif_overlay = !self.view_state.show_exif_overlay;
                self.request_redraw();
            }
            AppAction::ToggleBrowser => {
                self.toggle_browser();
            }

            AppAction::OpenFileDialog => {
                if let Some(path) = hv_platform_macos::open_image_dialog() {
                    self.open_path(path);
                }
            }
            AppAction::RevealInFinder => {
                if let Some(ref container) = self.container {
                    match container.kind() {
                        ContainerKind::Archive => {
                            hv_platform_macos::reveal_in_finder(container.root_path());
                        }
                        ContainerKind::Folder => {
                            if let Some(entry) = container.entries().get(self.current_index) {
                                hv_platform_macos::reveal_in_finder(&entry.path);
                            }
                        }
                    }
                }
            }
            AppAction::MoveToTrash => {
                let is_archive = self
                    .container
                    .as_ref()
                    .is_some_and(|c| c.kind() == ContainerKind::Archive);
                if is_archive {
                    self.show_toast("Cannot trash individual image inside an archive");
                    return;
                }

                let target = self
                    .container
                    .as_ref()
                    .and_then(|f| f.entries().get(self.current_index))
                    .map(|e| (e.path.clone(), e.name.clone()));

                if let Some((path, name)) = target {
                    match hv_platform_macos::move_to_trash(&path) {
                        Ok(()) => {
                            let root_dir = self
                                .container
                                .as_ref()
                                .map(|c| c.root_path().to_path_buf());
                            let next_idx = self.current_index;
                            if let Some(dir) = root_dir {
                                match FolderContainer::open_from_path(&dir) {
                                    Ok((refreshed, _)) => {
                                        let clamped =
                                            next_idx.min(refreshed.len().saturating_sub(1));
                                        self.set_container(Arc::new(refreshed), clamped, false);
                                    }
                                    Err(_) => {
                                        self.container = None;
                                        self.active_decoded = None;
                                        self.active_error = None;
                                        self.cache.reset_generation();
                                        if let Some(ref mut r) = self.renderer {
                                            r.clear_vram_textures();
                                        }
                                        self.update_window_title();
                                    }
                                }
                            }
                            self.show_toast(format!("Moved to Trash: {name}"));
                        }
                        Err(err) => {
                            self.show_toast(format!("Trash failed: {err}"));
                        }
                    }
                }
            }

            AppAction::CloseOrQuit | AppAction::Quit => {
                self.persist_state_on_exit();
                event_loop.exit();
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };

        let (vw, vh) = self.viewport_physical();
        let (dw, dh) = self.active_display_dims();
        let scale_factor = window.scale_factor() as f32;
        let effective_zoom = self.view_state.effective_zoom(dw, dh, vw, vh);

        let raw_input = {
            let Some(ref mut egui_state) = self.egui_state else {
                return;
            };
            egui_state.take_egui_input(&window)
        };

        let mut ui_action: Option<AppAction> = None;
        let mut browser_action: Option<BrowserAction> = None;
        let mut image_list_action: Option<ImageListAction> = None;
        let mut bookmark_action: Option<BookmarkPanelAction> = None;

        let egui_output = match self.mode {
            AppMode::Browser => {
                let prev_dir = self.browser.current_dir.clone();
                let has_active_image = self.container.is_some();
                let toast_ref = self.toast.as_ref();
                let out = self.egui_ctx.run_ui(raw_input, |ui| {
                    browser_action = self.browser.show(ui, has_active_image);
                    bookmark_action = self.bookmarks_panel.show(ui.ctx(), &self.bookmarks);

                    // Show toast notifications in File Manager mode too
                    if let Some(toast) = toast_ref
                        && Instant::now() < toast.expires_at
                    {
                        egui::Area::new(egui::Id::unique("browser_toast_overlay"))
                            .anchor(egui::Align2::CENTER_BOTTOM, egui::Vec2::new(0.0, -48.0))
                            .order(egui::Order::Tooltip)
                            .interactable(false)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(20, 22, 28, 240))
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgb(84, 90, 110),
                                    ))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::symmetric(14, 7))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(&toast.text)
                                                .color(egui::Color32::WHITE)
                                                .size(12.5),
                                        );
                                    });
                            });
                    }
                });
                if self.browser.current_dir != prev_dir {
                    self.update_window_title();
                }
                out
            }
            AppMode::Viewer => {
                let entry = self
                    .container
                    .as_ref()
                    .and_then(|f| f.entries().get(self.current_index));
                let secondary_entry = if self.secondary_decoded.is_some() {
                    self.container
                        .as_ref()
                        .and_then(|f| f.entries().get(self.current_index + 1))
                } else {
                    None
                };
                let container_name = self.container.as_ref().map(|f| f.display_name());
                let container_kind = self
                    .container
                    .as_ref()
                    .map(|f| f.kind())
                    .unwrap_or(ContainerKind::Folder);
                let entries_slice = self
                    .container
                    .as_ref()
                    .map(|f| f.entries())
                    .unwrap_or(&[]);
                let total_images = entries_slice.len();
                let cursor_logical = self
                    .cursor_physical
                    .map(|(x, y)| (x / scale_factor, y / scale_factor));

                let overlay_info = OverlayContext {
                    container_name: container_name.as_deref(),
                    entry,
                    secondary_entry,
                    current_index: self.current_index,
                    total_images,
                    decoded: self.active_decoded.as_deref(),
                    anim_frame_index: self.anim_frame_index,
                    anim_playing: self.anim_playing,
                    load_error: self.active_error.as_deref(),
                    is_loading: self.container.is_some()
                        && self.active_decoded.is_none()
                        && self.active_error.is_none(),
                    view_state: &self.view_state,
                    monitor_profile_name: self.monitor_profile.as_ref().map(|p| p.name.as_str()),
                    effective_zoom,
                    cursor_logical,
                    viewport_logical: (vw as f32 / scale_factor, vh as f32 / scale_factor),
                    toast: self.toast.as_ref(),
                    cache_mb: self.cache.cached_bytes() as f32 / (1024.0 * 1024.0),
                };

                self.egui_ctx.run_ui(raw_input, |ui| {
                    ui_action = build_overlay_ui(ui, &overlay_info);
                    if let Some(ref name) = container_name {
                        image_list_action = self.image_list.show(
                            ui.ctx(),
                            name,
                            container_kind,
                            entries_slice,
                            self.current_index,
                        );
                    }
                    bookmark_action = self.bookmarks_panel.show(ui.ctx(), &self.bookmarks);
                })
            }
        };

        if let Some(ref mut egui_state) = self.egui_state {
            egui_state.handle_platform_output(&window, egui_output.platform_output.clone());
        }

        let draw_layout = if self.mode == AppMode::Viewer {
            if self.view_state.layout_mode.is_webtoon() {
                self.build_webtoon_strip()
            } else {
                self.active_decoded.as_ref().map(|dec| {
                    let generation = self.cache.generation();
                    let primary_slot = ImageSlot {
                        key: TextureKey {
                            generation,
                            index: self.current_index,
                        },
                        combined_matrix: self
                            .view_state
                            .transform
                            .combined_matrix(dec.orientation, self.view_state.auto_rotate_exif),
                    };

                    if let Some(ref sec) = self.secondary_decoded {
                        let secondary_slot = ImageSlot {
                            key: TextureKey {
                                generation,
                                index: self.current_index + 1,
                            },
                            combined_matrix: self
                                .view_state
                                .transform
                                .combined_matrix(sec.orientation, self.view_state.auto_rotate_exif),
                        };

                        let (left, right) = match self.view_state.layout_mode {
                            PageLayoutMode::DoubleRightToLeft => (secondary_slot, primary_slot),
                            _ => (primary_slot, secondary_slot),
                        };
                        ImageDrawLayout::Double {
                            left,
                            right,
                            gap_px: 0.0,
                        }
                    } else {
                        ImageDrawLayout::Single(primary_slot)
                    }
                })
            }
        } else {
            None
        };

        if let Some(ref mut renderer) = self.renderer {
            match renderer.render_frame(
                draw_layout.as_ref(),
                &self.view_state,
                self.config.background_rgb,
                &self.egui_ctx,
                egui_output,
                scale_factor,
            ) {
                FrameStatus::Presented | FrameStatus::Skipped => {}
                FrameStatus::NeedsReconfigure => {
                    let size = window.inner_size();
                    renderer.resize(size.width, size.height);
                    window.request_redraw();
                }
            }
        }

        if let Some(act) = ui_action {
            self.handle_action(act, event_loop);
        }
        if let Some(b_act) = browser_action {
            match b_act {
                BrowserAction::OpenImage(path) => self.open_image_file(path),
                BrowserAction::OpenArchive(path) => self.open_archive_file(path),
                BrowserAction::CloseToViewer => self.toggle_browser(),
                BrowserAction::OpenNativeDialog => {
                    self.handle_action(AppAction::OpenFileDialog, event_loop);
                }
                BrowserAction::OpenBookmarks => {
                    self.bookmarks_panel.open = true;
                    self.request_redraw();
                }
                BrowserAction::Toast(msg) => self.show_toast(msg),
            }
        }
        if let Some(list_act) = image_list_action {
            match list_act {
                ImageListAction::JumpTo(idx) => {
                    self.image_list.close();
                    self.navigate_to(idx);
                }
                ImageListAction::Close => {
                    self.image_list.close();
                    self.request_redraw();
                }
            }
        }
        if let Some(bm_act) = bookmark_action {
            match bm_act {
                BookmarkPanelAction::Open(entry) => self.open_bookmark_entry(entry),
                BookmarkPanelAction::DeleteAuto(idx) => {
                    self.bookmarks.remove_last_position(idx);
                    let _ = self.bookmarks.save();
                    self.request_redraw();
                }
                BookmarkPanelAction::DeleteManual(idx) => {
                    self.bookmarks.remove_manual_bookmark(idx);
                    let _ = self.bookmarks.save();
                    self.request_redraw();
                }
                BookmarkPanelAction::Close => {
                    self.bookmarks_panel.open = false;
                    self.request_redraw();
                }
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for KkulPixApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let attrs = Window::default_attributes()
            .with_title("KkulPix")
            .with_theme(Some(Theme::Dark))
            .with_inner_size(LogicalSize::new(
                self.config.window_width,
                self.config.window_height,
            ));

        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create main window"),
        );

        let renderer = GpuRenderer::new(Arc::clone(&window))
            .expect("failed to initialize wgpu Metal renderer");

        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            Some(Theme::Dark),
            None,
        );

        self.window = Some(window);
        self.renderer = Some(renderer);
        self.egui_state = Some(egui_state);
        self.sync_monitor_color_profile(false);

        if let Some(path) = self.initial_path.take() {
            self.open_path(path);
        } else {
            self.mode = AppMode::Browser;
            self.update_window_title();
            self.request_redraw();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::ImageDecoded(key) => {
                if key.generation != self.cache.generation() {
                    return;
                }
                if key.index == self.current_index {
                    match self.cache.get(key.index) {
                        CacheLookup::Hit(decoded) => {
                            self.apply_active_decoded(decoded, true);
                        }
                        CacheLookup::Error(err) => {
                            self.active_decoded = None;
                            self.secondary_decoded = None;
                            self.active_error = Some(err);
                            self.update_window_title();
                        }
                        CacheLookup::Loading => {}
                    }
                    self.request_redraw();
                } else if key.index == self.current_index + 1 && self.should_attempt_pair() {
                    // Partner page for two-page spread just finished decoding!
                    self.sync_secondary_page(false);
                    self.update_window_title();
                    self.request_redraw();
                } else {
                    // Background neighbor finished decoding: pre-upload into Metal VRAM now!
                    self.preupload_neighbors_to_vram();
                    if self.view_state.layout_mode.is_webtoon()
                        && key.index.abs_diff(self.current_index) <= 4
                    {
                        self.request_redraw();
                    }
                }
            }
            UserEvent::ThumbnailReady {
                generation,
                path,
                width,
                height,
                rgba,
            } => {
                self.browser
                    .on_thumbnail_ready(&self.egui_ctx, generation, path, width, height, rgba);
                if self.mode == AppMode::Browser {
                    self.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        // Let egui process the event first so overlay buttons work cleanly
        let egui_consumed = if let (Some(window), Some(egui_state)) =
            (self.window.as_ref(), self.egui_state.as_mut())
        {
            let response = egui_state.on_window_event(window, &event);
            if response.repaint {
                window.request_redraw();
            }
            response.consumed
        } else {
            false
        };

        match event {
            WindowEvent::CloseRequested => {
                self.persist_state_on_exit();
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(ref mut r) = self.renderer {
                    r.resize(new_size.width, new_size.height);
                }
                self.persist_window_size();
                let (dw, dh) = self.active_display_dims();
                let (vw, vh) = self.viewport_physical();
                self.view_state.clamp_pan(dw, dh, vw, vh);
                self.update_window_title();
                self.request_redraw();
            }
            WindowEvent::Moved(_) => {
                self.sync_monitor_color_profile(true);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let (Some(w), Some(r)) = (self.window.as_ref(), self.renderer.as_mut()) {
                    let sz = w.inner_size();
                    r.resize(sz.width, sz.height);
                }
                self.sync_monitor_color_profile(true);
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
            }
            WindowEvent::DroppedFile(path) => {
                self.open_path(path);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if self.bookmarks_panel.open {
                    if event.state == ElementState::Pressed
                        && matches!(
                            event.logical_key,
                            Key::Named(NamedKey::Escape | NamedKey::F3)
                        )
                    {
                        self.bookmarks_panel.open = false;
                        self.request_redraw();
                    }
                } else if self.mode == AppMode::Viewer && self.image_list.open {
                    self.handle_image_list_key_event(&event);
                } else if self.mode == AppMode::Browser {
                    self.handle_browser_key_event(&event, event_loop);
                } else if let Some(action) = map_key_event(&event, self.modifiers) {
                    self.handle_action(action, event_loop);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = (position.x as f32, position.y as f32);
                self.cursor_physical = Some(pos);

                if self.mode == AppMode::Viewer && self.is_dragging {
                    if let Some((lx, ly)) = self.last_drag_pos {
                        let dx = pos.0 - lx;
                        let dy = pos.1 - ly;
                        if self.view_state.layout_mode.is_webtoon() {
                            self.scroll_webtoon(-dy);
                        } else {
                            let (dw, dh) = self.active_display_dims();
                            let (vw, vh) = self.viewport_physical();
                            self.view_state.pan_by(dx, dy, dw, dh, vw, vh);
                        }
                    }
                    self.last_drag_pos = Some(pos);
                }
                self.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_physical = None;
                self.is_dragging = false;
                self.last_drag_pos = None;
                self.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.mode == AppMode::Browser
                    || self.image_list.open
                    || self.bookmarks_panel.open
                    || egui_consumed
                {
                    return;
                }
                match button {
                    MouseButton::Left => match state {
                        ElementState::Pressed => {
                            let now = Instant::now();
                            let is_double_click = self
                                .last_left_click
                                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(320));
                            self.last_left_click = Some(now);

                            if is_double_click && self.active_decoded.is_some() {
                                let target_mode = if self.view_state.fit_mode == FitMode::Original100
                                {
                                    FitMode::FitWindow
                                } else {
                                    FitMode::Original100
                                };
                                self.handle_action(AppAction::SetFitMode(target_mode), event_loop);
                                self.is_dragging = false;
                                self.last_drag_pos = None;
                            } else {
                                self.is_dragging = true;
                                self.last_drag_pos = self.cursor_physical;
                            }
                        }
                        ElementState::Released => {
                            self.is_dragging = false;
                            self.last_drag_pos = None;
                        }
                    },
                    MouseButton::Middle if state == ElementState::Pressed => {
                        self.handle_action(AppAction::ToggleFullscreen, event_loop);
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.mode == AppMode::Browser
                    || self.image_list.open
                    || self.bookmarks_panel.open
                    || egui_consumed
                {
                    return;
                }
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 60.0,
                    MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
                };
                if dy.abs() < 0.01 {
                    return;
                }

                let should_zoom = self.modifiers.super_key()
                    || self.modifiers.control_key()
                    || (!self.view_state.layout_mode.is_webtoon()
                        && self.config.wheel_behavior == WheelBehavior::Zoom);

                if should_zoom {
                    if self.view_state.layout_mode.is_webtoon() {
                        let factor = (1.0 + dy * 0.003).clamp(0.7, 1.4);
                        self.webtoon_width_ratio =
                            (self.webtoon_width_ratio * factor).clamp(0.25, 1.8);
                        self.request_redraw();
                    } else {
                        let (dw, dh) = self.active_display_dims();
                        let (vw, vh) = self.viewport_physical();
                        let (cx, cy) = self
                            .cursor_physical
                            .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                        let factor = (1.0 + dy * 0.004).clamp(0.5, 2.0);
                        self.view_state.zoom_at(factor, cx, cy, dw, dh, vw, vh);
                        self.update_window_title();
                        self.request_redraw();
                    }
                } else if self.view_state.layout_mode.is_webtoon() {
                    let scale = self
                        .window
                        .as_ref()
                        .map(|w| w.scale_factor() as f32)
                        .unwrap_or(2.0);
                    self.scroll_webtoon(-dy * scale * 0.85);
                } else {
                    self.wheel_accum += dy;
                    let threshold = 36.0;
                    if self.wheel_accum <= -threshold {
                        self.wheel_accum = 0.0;
                        self.navigate_next();
                    } else if self.wheel_accum >= threshold {
                        self.wheel_accum = 0.0;
                        self.navigate_prev();
                    }
                }
            }
            WindowEvent::PinchGesture { delta, .. } => {
                if self.mode == AppMode::Browser
                    || self.image_list.open
                    || self.bookmarks_panel.open
                    || egui_consumed
                {
                    return;
                }
                let factor = (1.0 + delta as f32).clamp(0.5, 2.0);
                if self.view_state.layout_mode.is_webtoon() {
                    self.webtoon_width_ratio =
                        (self.webtoon_width_ratio * factor).clamp(0.25, 1.8);
                    self.request_redraw();
                } else {
                    let (dw, dh) = self.active_display_dims();
                    let (vw, vh) = self.viewport_physical();
                    let (cx, cy) = self
                        .cursor_physical
                        .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                    self.view_state.zoom_at(factor, cx, cy, dw, dh, vw, vh);
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw(event_loop);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();

        // Advance active animation frame when due
        if self.mode == AppMode::Viewer
            && self.anim_playing
            && let Some(next_at) = self.anim_next_frame_at
            && now >= next_at
        {
            self.step_animation_frame(1, false);
        }

        // Clear expired toast
        if let Some(ref toast) = self.toast
            && now >= toast.expires_at
        {
            self.toast = None;
            self.request_redraw();
        }

        let is_loading = self.mode == AppMode::Viewer
            && self.container.is_some()
            && self.active_decoded.is_none()
            && self.active_error.is_none();

        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Instant| {
            earliest = Some(match earliest {
                Some(prev) => prev.min(t),
                None => t,
            });
        };

        if let Some(ref toast) = self.toast {
            consider(toast.expires_at);
        }
        if is_loading {
            consider(now + Duration::from_millis(16));
        }
        if self.mode == AppMode::Viewer
            && self.anim_playing
            && let Some(next_at) = self.anim_next_frame_at
        {
            consider(next_at);
        }

        match earliest {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.persist_state_on_exit();
    }
}
