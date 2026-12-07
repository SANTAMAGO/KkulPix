use egui::{Align2, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use hv_core::{AppAction, DecodedImage, FitMode, ImageEntry, PageLayoutMode, ViewState};
use std::time::Instant;

pub struct ToastMessage {
    pub text: String,
    pub expires_at: Instant,
}

pub struct OverlayContext<'a> {
    pub container_name: Option<&'a str>,
    pub entry: Option<&'a ImageEntry>,
    pub secondary_entry: Option<&'a ImageEntry>,
    pub current_index: usize,
    pub total_images: usize,
    pub decoded: Option<&'a DecodedImage>,
    pub load_error: Option<&'a str>,
    pub is_loading: bool,
    pub view_state: &'a ViewState,
    pub effective_zoom: f32,
    pub cursor_logical: Option<(f32, f32)>,
    pub viewport_logical: (f32, f32),
    pub toast: Option<&'a ToastMessage>,
    pub cache_mb: f32,
}

/// Builds the Honeyview-inspired auto-hide overlay UI and returns any button-triggered action.
pub fn build_overlay_ui(root_ui: &mut egui::Ui, info: &OverlayContext<'_>) -> Option<AppAction> {
    let ctx = root_ui.ctx().clone();
    let mut action: Option<AppAction> = None;

    // Empty / Welcome screen when no image is open
    if info.entry.is_none() {
        egui::Area::new(egui::Id::unique("welcome_panel"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 24, 28, 235))
                    .stroke(Stroke::new(1.0, Color32::from_gray(55)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(28))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("HoneyView for macOS")
                                    .size(24.0)
                                    .strong()
                                    .color(Color32::from_rgb(245, 210, 90)),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Drop an image or folder here, or open a file to start")
                                    .size(13.5)
                                    .color(Color32::from_gray(190)),
                            );
                            ui.add_space(18.0);
                            if ui
                                .add_sized(
                                    [160.0, 34.0],
                                    egui::Button::new(
                                        RichText::new("Open Image (Cmd+O)").size(13.5),
                                    ),
                                )
                                .clicked()
                            {
                                action = Some(AppAction::OpenFileDialog);
                            }
                            ui.add_space(16.0);
                            ui.label(
                                RichText::new(
                                    "Space / Arrows: Navigate   •   [ / ]: Prev/Next Folder   •   0 / 1 / 8: 100% / Fit / Width\n\
                                     Cmd+R / L: Rotate   •   Cmd+K: Lock Zoom   •   Tab: EXIF   •   Enter: Hide UI",
                                )
                                .size(11.0)
                                .color(Color32::from_gray(130)),
                            );
                        });
                    });
            });
        return action;
    }

    // Loading or error banner centered on screen
    if let Some(err) = info.load_error {
        egui::Area::new(egui::Id::unique("error_banner"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(60, 20, 22, 230))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(180, 70, 70)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Failed to decode image:\n{err}"))
                                .color(Color32::from_rgb(255, 190, 190))
                                .size(13.0),
                        );
                    });
            });
    } else if info.is_loading {
        egui::Area::new(egui::Id::unique("loading_badge"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(18, 18, 22, 210))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Decoding...").color(Color32::WHITE));
                        });
                    });
            });
    }

    // Determine whether auto-hide bars should be visible
    let (_, vh) = info.viewport_logical;
    let show_top_bar = !info.view_state.ui_hidden
        && info
            .cursor_logical
            .is_some_and(|(_, y)| y <= 68.0);
    let show_bottom_bar = !info.view_state.ui_hidden
        && info
            .cursor_logical
            .is_some_and(|(_, y)| y >= (vh - 76.0).max(0.0));

    // Top Auto-Hide Info Bar
    if show_top_bar && let Some(entry) = info.entry {
        egui::Panel::top("hv_top_bar")
            .default_size(38.0)
            .min_size(38.0)
            .max_size(38.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(22, 23, 29, 236))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(48, 52, 64)))
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let index_text = if info.secondary_entry.is_some() {
                        format!(
                            "[{}-{}/{}]",
                            info.current_index + 1,
                            info.current_index + 2,
                            info.total_images
                        )
                    } else {
                        format!("[{}/{}]", info.current_index + 1, info.total_images)
                    };
                    ui.label(
                        RichText::new(index_text)
                            .strong()
                            .color(Color32::from_rgb(245, 210, 90)),
                    );

                    if let Some(folder) = info.container_name {
                        ui.label(
                            RichText::new(format!("{folder} /"))
                                .color(Color32::from_gray(155)),
                        );
                    }

                    // Show filenames matching visual left | right order when in two-page spread
                    let display_names = match (info.secondary_entry, info.view_state.layout_mode) {
                        (Some(sec), PageLayoutMode::DoubleRightToLeft) => {
                            format!("{}  |  {}", sec.name, entry.name)
                        }
                        (Some(sec), PageLayoutMode::DoubleLeftToRight) => {
                            format!("{}  |  {}", entry.name, sec.name)
                        }
                        _ => entry.name.clone(),
                    };
                    ui.label(RichText::new(display_names).color(Color32::WHITE).strong());

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if info.view_state.lock_zoom {
                            ui.label(
                                RichText::new("LOCK")
                                    .size(11.0)
                                    .strong()
                                    .color(Color32::from_rgb(255, 195, 70)),
                            );
                            ui.separator();
                        }

                        if info.view_state.layout_mode.is_double() {
                            ui.label(
                                RichText::new(info.view_state.layout_mode.label())
                                    .size(11.5)
                                    .strong()
                                    .color(Color32::from_rgb(245, 210, 90)),
                            );
                            ui.separator();
                        }

                        ui.label(
                            RichText::new(format!(
                                "{}  •  {:.0}%",
                                info.view_state.fit_mode.label(),
                                info.effective_zoom * 100.0
                            ))
                            .color(Color32::from_gray(225)),
                        );
                        ui.separator();

                        ui.label(
                            RichText::new(info.view_state.filter_mode.label())
                                .color(Color32::from_rgb(145, 205, 255)),
                        );

                        if let Some(dec) = info.decoded {
                            ui.separator();
                            ui.label(
                                RichText::new(format!(
                                    "{}×{}  •  {}  •  {}  •  {:.1}ms",
                                    dec.width,
                                    dec.height,
                                    dec.format_name,
                                    format_bytes(dec.file_size),
                                    dec.decode_ms
                                ))
                                .color(Color32::from_gray(180)),
                            );
                        }
                    });
                });
            });
    }

    // Bottom Auto-Hide Control Bar
    if show_bottom_bar {
        egui::Panel::bottom("hv_bottom_bar")
            .default_size(46.0)
            .min_size(46.0)
            .max_size(46.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(22, 23, 29, 236))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(48, 52, 64)))
                    .inner_margin(Margin::symmetric(14, 7)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if ui.button("◀ Prev").clicked() {
                        action = Some(AppAction::PrevImage);
                    }
                    if ui.button("Next ▶").clicked() {
                        action = Some(AppAction::NextImage);
                    }
                    ui.separator();

                    // Single / Two-Page L→R / Two-Page R→L selector
                    if ui
                        .selectable_label(
                            info.view_state.layout_mode == PageLayoutMode::Single,
                            "1P",
                        )
                        .on_hover_text("Single Page (2)")
                        .clicked()
                    {
                        action = Some(AppAction::SetLayoutMode(PageLayoutMode::Single));
                    }
                    if ui
                        .selectable_label(
                            info.view_state.layout_mode == PageLayoutMode::DoubleLeftToRight,
                            "2P L→R",
                        )
                        .on_hover_text("Two Pages Left → Right (7)")
                        .clicked()
                    {
                        action = Some(AppAction::SetLayoutMode(PageLayoutMode::DoubleLeftToRight));
                    }
                    if ui
                        .selectable_label(
                            info.view_state.layout_mode == PageLayoutMode::DoubleRightToLeft,
                            "2P R→L",
                        )
                        .on_hover_text("Two Pages Right → Left / Manga (6)")
                        .clicked()
                    {
                        action = Some(AppAction::SetLayoutMode(PageLayoutMode::DoubleRightToLeft));
                    }
                    if info.view_state.layout_mode.is_double() {
                        if ui
                            .button("±1")
                            .on_hover_text("Shift page pairing by +1 (Shift+← / Shift+→)")
                            .clicked()
                        {
                            action = Some(AppAction::ShiftPageForward);
                        }
                        if ui
                            .selectable_label(info.view_state.cover_single, "Cover")
                            .on_hover_text("Show first page (cover) alone")
                            .clicked()
                        {
                            action = Some(AppAction::ToggleCoverSingle);
                        }
                    }
                    ui.separator();

                    if ui
                        .selectable_label(info.view_state.fit_mode == FitMode::FitWindow, "Fit")
                        .on_hover_text("Fit to Window (1 / 9)")
                        .clicked()
                    {
                        action = Some(AppAction::SetFitMode(FitMode::FitWindow));
                    }
                    if ui
                        .selectable_label(info.view_state.fit_mode == FitMode::FitWidth, "Width")
                        .on_hover_text("Fit to Width (8)")
                        .clicked()
                    {
                        action = Some(AppAction::SetFitMode(FitMode::FitWidth));
                    }
                    if ui
                        .selectable_label(info.view_state.fit_mode == FitMode::Original100, "100%")
                        .on_hover_text("Original Size 100% (0)")
                        .clicked()
                    {
                        action = Some(AppAction::SetFitMode(FitMode::Original100));
                    }
                    ui.separator();

                    if ui.button("−").on_hover_text("Zoom Out (-)").clicked() {
                        action = Some(AppAction::ZoomOut);
                    }
                    if ui.button("+").on_hover_text("Zoom In (+)").clicked() {
                        action = Some(AppAction::ZoomIn);
                    }
                    if ui
                        .selectable_label(info.view_state.lock_zoom, "Lock")
                        .on_hover_text("Lock Zoom (Cmd+K)")
                        .clicked()
                    {
                        action = Some(AppAction::ToggleLockZoom);
                    }
                    ui.separator();

                    if ui.button("⟲").on_hover_text("Rotate CCW (Cmd+L)").clicked() {
                        action = Some(AppAction::RotateCCW);
                    }
                    if ui.button("⟳").on_hover_text("Rotate CW (Cmd+R)").clicked() {
                        action = Some(AppAction::RotateCW);
                    }
                    if ui
                        .button(info.view_state.filter_mode.label())
                        .on_hover_text("Cycle Filter (S)")
                        .clicked()
                    {
                        action = Some(AppAction::CycleFilterMode);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Open").on_hover_text("Open Image or Archive (Cmd+O)").clicked() {
                            action = Some(AppAction::OpenFileDialog);
                        }
                        if ui
                            .button("Folder (F)")
                            .on_hover_text("File Manager / Folder Browser (F)")
                            .clicked()
                        {
                            action = Some(AppAction::ToggleBrowser);
                        }
                        if ui
                            .button("List")
                            .on_hover_text("Image List (Enter in archive)")
                            .clicked()
                        {
                            action = Some(AppAction::ToggleImageList);
                        }
                        if ui
                            .button("★")
                            .on_hover_text("Bookmarks & Last Read (F3) / Pin (B)")
                            .clicked()
                        {
                            action = Some(AppAction::ToggleBookmarksPanel);
                        }
                        if ui
                            .button("Finder")
                            .on_hover_text("Reveal in Finder (Shift+Cmd+R)")
                            .clicked()
                        {
                            action = Some(AppAction::RevealInFinder);
                        }
                        if ui
                            .selectable_label(info.view_state.show_exif_overlay, "EXIF")
                            .on_hover_text("Toggle EXIF Info (Tab)")
                            .clicked()
                        {
                            action = Some(AppAction::ToggleExifOverlay);
                        }
                        ui.label(
                            RichText::new(format!("RAM {:.0}MB", info.cache_mb))
                                .size(11.0)
                                .color(Color32::from_gray(135)),
                        );
                    });
                });
            });
    }

    // EXIF Info Overlay (`Tab`)
    if info.view_state.show_exif_overlay
        && !info.view_state.ui_hidden
        && let Some(entry) = info.entry
    {
        egui::Area::new(egui::Id::unique("exif_overlay"))
            .anchor(Align2::LEFT_TOP, Vec2::new(14.0, 48.0))
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(16, 16, 20, 220))
                    .stroke(Stroke::new(1.0, Color32::from_gray(58)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(240.0);
                        ui.label(
                            RichText::new("Image & EXIF Info")
                                .strong()
                                .color(Color32::from_rgb(245, 210, 90)),
                        );
                        ui.separator();

                        exif_row(ui, "File", &entry.name);
                        exif_row(ui, "Size", &format_bytes(entry.file_size));

                        if let Some(dec) = info.decoded {
                            exif_row(
                                ui,
                                "Dimensions",
                                &format!("{} × {} ({})", dec.width, dec.height, dec.format_name),
                            );
                            exif_row(ui, "Orientation", &format!("{:?}", dec.orientation));
                            exif_row(ui, "Decode", &format!("{:.2} ms", dec.decode_ms));

                            let ex = &dec.exif;
                            if !ex.is_empty() {
                                ui.separator();
                                if let Some(ref model) = ex.camera_model {
                                    let cam = match &ex.camera_make {
                                        Some(make) if !model.starts_with(make.as_str()) => {
                                            format!("{make} {model}")
                                        }
                                        _ => model.clone(),
                                    };
                                    exif_row(ui, "Camera", &cam);
                                }
                                if let Some(ref lens) = ex.lens_model {
                                    exif_row(ui, "Lens", lens);
                                }
                                if let Some(ref fl) = ex.focal_length {
                                    exif_row(ui, "Focal", fl);
                                }
                                if let Some(ref ap) = ex.f_number {
                                    exif_row(ui, "Aperture", ap);
                                }
                                if let Some(ref exp) = ex.exposure_time {
                                    exif_row(ui, "Shutter", exp);
                                }
                                if let Some(ref iso) = ex.iso {
                                    exif_row(ui, "ISO", iso);
                                }
                                if let Some(ref dt) = ex.date_time {
                                    exif_row(ui, "Date", dt);
                                }
                                if let Some((lat, lon)) = ex.gps_lat_lon {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("GPS:")
                                                .size(11.5)
                                                .color(Color32::from_gray(150)),
                                        );
                                        if ui
                                            .link(format!("{lat:.5}, {lon:.5} (Maps)"))
                                            .clicked()
                                        {
                                            hv_platform_macos::open_gps_in_maps(lat, lon);
                                        }
                                    });
                                }
                            }
                        }
                    });
            });
    }

    // Transient Toast Notification
    if let Some(toast) = info.toast
        && Instant::now() < toast.expires_at
    {
        egui::Area::new(egui::Id::unique("toast_overlay"))
            .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -64.0))
            .interactable(false)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(18, 18, 22, 225))
                    .stroke(Stroke::new(1.0, Color32::from_gray(70)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 7))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&toast.text).color(Color32::WHITE).size(12.5));
                    });
            });
    }

    action
}

fn exif_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{label}:"))
                .size(11.5)
                .color(Color32::from_gray(150)),
        );
        ui.label(
            RichText::new(value)
                .size(11.5)
                .color(Color32::from_gray(235)),
        );
    });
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
