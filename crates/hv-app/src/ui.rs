use egui::{Align2, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use hv_core::{
    AppAction, ArchiveFilenameEncoding, DecodedImage, FitMode, ImageEntry, PageLayoutMode,
    ViewState,
};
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
    pub anim_frame_index: usize,
    pub anim_playing: bool,
    pub load_error: Option<&'a str>,
    pub is_loading: bool,
    pub view_state: &'a ViewState,
    pub monitor_profile_name: Option<&'a str>,
    pub effective_zoom: f32,
    pub cursor_logical: Option<(f32, f32)>,
    pub viewport_logical: (f32, f32),
    pub toast: Option<&'a ToastMessage>,
    pub cache_mb: f32,
    /// When the open archive also contains text chapters, shows a 1-click switch button (`V`).
    pub counterpart_text_count: usize,
    /// True when viewing an archive container (enables ZIP filename encoding toggle).
    pub is_archive: bool,
    /// Current legacy ZIP archive filename encoding override (`Auto` / `CP949` / `CP437`).
    pub archive_filename_encoding: ArchiveFilenameEncoding,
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
                                RichText::new("KkulPix (꿀픽스)")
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
                                    "Space / Arrows: Navigate   •   2 / 6 / 7 / 3: 2-Page & Webtoon   •   [ / ]: Prev/Next Folder\n\
                                     Tab: EXIF & AI Prompt   •   C: Display ICC   •   F: File Manager   •   Enter: Image List",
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

                        if info.view_state.layout_mode != PageLayoutMode::Single {
                            ui.label(
                                RichText::new(info.view_state.layout_mode.label())
                                    .size(11.5)
                                    .strong()
                                    .color(Color32::from_rgb(245, 210, 90)),
                            );
                            ui.separator();
                        }

                        if let Some(dec) = info.decoded
                            && dec.is_animated()
                        {
                            let anim_label = if info.anim_playing {
                                format!("▶ {}/{}", info.anim_frame_index + 1, dec.frame_count())
                            } else {
                                format!("⏸ {}/{}", info.anim_frame_index + 1, dec.frame_count())
                            };
                            ui.label(
                                RichText::new(anim_label)
                                    .size(11.5)
                                    .strong()
                                    .color(Color32::from_rgb(132, 232, 178)),
                            );
                            ui.separator();
                        }

                        if info.is_archive {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!(
                                            "ZIP: {}",
                                            info.archive_filename_encoding.label()
                                        ))
                                        .size(11.0)
                                        .color(Color32::from_rgb(245, 210, 90)),
                                    )
                                    .fill(Color32::from_rgb(38, 41, 52))
                                    .stroke(Stroke::new(1.0, Color32::from_rgb(76, 82, 102))),
                                )
                                .on_hover_text(
                                    "ZIP 파일명 인코딩 전환 (Auto / CP949 / CP437 — 클릭하여 변경)",
                                )
                                .clicked()
                            {
                                action = Some(AppAction::CycleArchiveFilenameEncoding);
                            }
                            ui.separator();
                        }

                        if info.counterpart_text_count > 0 {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!(
                                            "📖 텍스트 ({})",
                                            info.counterpart_text_count
                                        ))
                                        .size(11.5)
                                        .strong()
                                        .color(Color32::from_rgb(188, 245, 224)),
                                    )
                                    .fill(Color32::from_rgb(28, 72, 68))
                                    .stroke(Stroke::new(1.0, Color32::from_rgb(76, 172, 160))),
                                )
                                .on_hover_text("압축파일 내 텍스트 본문으로 전환 (V)")
                                .clicked()
                            {
                                action = Some(AppAction::SwitchMixedArchiveMode);
                            }
                            ui.separator();
                        }

                        if info.decoded.and_then(|d| d.ai_info.as_ref()).is_some() {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("AI Prompt")
                                            .size(11.0)
                                            .strong()
                                            .color(Color32::from_rgb(220, 188, 255)),
                                    )
                                    .fill(Color32::from_rgb(62, 42, 92))
                                    .stroke(Stroke::new(1.0, Color32::from_rgb(154, 112, 224))),
                                )
                                .on_hover_text("View Stable Diffusion / ComfyUI / NovelAI Prompt (Tab)")
                                .clicked()
                            {
                                action = Some(AppAction::ToggleExifOverlay);
                            }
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

                    if info.decoded.is_some_and(|d| d.is_animated()) {
                        ui.separator();
                        if ui
                            .button("⏮")
                            .on_hover_text("Previous Frame (,)")
                            .clicked()
                        {
                            action = Some(AppAction::AnimPrevFrame);
                        }
                        let pp_label = if info.anim_playing { "⏸" } else { "▶" };
                        if ui
                            .button(pp_label)
                            .on_hover_text("Play / Pause Animation (P)")
                            .clicked()
                        {
                            action = Some(AppAction::ToggleAnimPlayPause);
                        }
                        if ui
                            .button("⏭")
                            .on_hover_text("Next Frame (.)")
                            .clicked()
                        {
                            action = Some(AppAction::AnimNextFrame);
                        }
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
                    if ui
                        .selectable_label(
                            info.view_state.layout_mode == PageLayoutMode::Webtoon,
                            "Webtoon",
                        )
                        .on_hover_text("Vertical Continuous Webtoon Scroll (3)")
                        .clicked()
                    {
                        action = Some(AppAction::SetLayoutMode(PageLayoutMode::Webtoon));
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
                    if ui
                        .selectable_label(info.view_state.use_monitor_icc, "ICC")
                        .on_hover_text(match info.monitor_profile_name {
                            Some(name) => format!("Per-Monitor ICC Color Management (C) — {name}"),
                            None => "Per-Monitor ICC Color Management (C)".to_string(),
                        })
                        .clicked()
                    {
                        action = Some(AppAction::ToggleColorManagement);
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

    // EXIF & AI Prompt Info Overlay (`Tab`)
    if info.view_state.show_exif_overlay
        && !info.view_state.ui_hidden
        && let Some(entry) = info.entry
    {
        let has_ai = info.decoded.and_then(|d| d.ai_info.as_ref()).is_some();
        egui::Area::new(egui::Id::unique("exif_overlay"))
            .anchor(Align2::LEFT_TOP, Vec2::new(14.0, 48.0))
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(20, 21, 27, 238))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(70, 76, 94)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        let panel_w = if has_ai { 420.0 } else { 260.0 };
                        ui.set_width(panel_w);
                        ui.label(
                            RichText::new(if has_ai {
                                "Image, EXIF & AI Prompt Info"
                            } else {
                                "Image & EXIF Info"
                            })
                            .size(13.5)
                            .strong()
                            .color(Color32::from_rgb(245, 210, 90)),
                        );
                        ui.separator();

                        egui::ScrollArea::vertical()
                            .id_salt("exif_ai_scroll")
                            .max_height((info.viewport_logical.1 - 140.0).max(240.0))
                            .show(ui, |ui| {
                                exif_row(ui, "File", &entry.name);
                                exif_row(ui, "Size", &format_bytes(entry.file_size));

                                if let Some(dec) = info.decoded {
                                    exif_row(
                                        ui,
                                        "Dimensions",
                                        &format!(
                                            "{} × {} ({})",
                                            dec.width, dec.height, dec.format_name
                                        ),
                                    );
                                    exif_row(ui, "Orientation", &format!("{:?}", dec.orientation));
                                    exif_row(ui, "Decode", &format!("{:.2} ms", dec.decode_ms));
                                    exif_row(
                                        ui,
                                        "Image ICC",
                                        dec.color_profile_name
                                            .as_deref()
                                            .unwrap_or("Untagged (sRGB)"),
                                    );
                                    let mon_label = if info.view_state.use_monitor_icc {
                                        info.monitor_profile_name.unwrap_or("System Default")
                                    } else {
                                        "OFF (Unmanaged)"
                                    };
                                    exif_row(ui, "Display ICC", mon_label);

                                    let ex = &dec.exif;
                                    if !ex.is_empty() {
                                        ui.separator();
                                        if let Some(ref model) = ex.camera_model {
                                            let cam = match &ex.camera_make {
                                                Some(make)
                                                    if !model.starts_with(make.as_str()) =>
                                                {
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

                                    // Stable Diffusion / ComfyUI / NovelAI Prompt Section
                                    if let Some(ref ai) = dec.ai_info {
                                        ui.add_space(6.0);
                                        ui.separator();
                                        ui.add_space(4.0);

                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&ai.generator)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(Color32::from_rgb(212, 174, 255)),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui.small_button("Copy All").clicked() {
                                                        ctx.copy_text(ai.raw_text.clone());
                                                    }
                                                },
                                            );
                                        });

                                        if let Some(ref pos) = ai.positive_prompt {
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Prompt")
                                                        .size(11.5)
                                                        .strong()
                                                        .color(Color32::from_rgb(148, 224, 170)),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if ui.small_button("Copy").clicked() {
                                                            ctx.copy_text(pos.clone());
                                                        }
                                                    },
                                                );
                                            });
                                            Frame::new()
                                                .fill(Color32::from_rgb(14, 15, 20))
                                                .stroke(Stroke::new(
                                                    1.0,
                                                    Color32::from_rgb(46, 50, 64),
                                                ))
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::same(8))
                                                .show(ui, |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(pos)
                                                                .size(11.5)
                                                                .color(Color32::from_rgb(
                                                                    232, 236, 244,
                                                                )),
                                                        )
                                                        .wrap()
                                                        .selectable(true),
                                                    );
                                                });
                                        }

                                        if let Some(ref neg) = ai.negative_prompt {
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("Negative Prompt")
                                                        .size(11.5)
                                                        .strong()
                                                        .color(Color32::from_rgb(248, 156, 156)),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if ui.small_button("Copy").clicked() {
                                                            ctx.copy_text(neg.clone());
                                                        }
                                                    },
                                                );
                                            });
                                            Frame::new()
                                                .fill(Color32::from_rgb(14, 15, 20))
                                                .stroke(Stroke::new(
                                                    1.0,
                                                    Color32::from_rgb(46, 50, 64),
                                                ))
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::same(8))
                                                .show(ui, |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(neg)
                                                                .size(11.5)
                                                                .color(Color32::from_rgb(
                                                                    220, 212, 214,
                                                                )),
                                                        )
                                                        .wrap()
                                                        .selectable(true),
                                                    );
                                                });
                                        }

                                        if !ai.parameters.is_empty() {
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new("Parameters")
                                                    .size(11.5)
                                                    .strong()
                                                    .color(Color32::from_rgb(160, 204, 250)),
                                            );
                                            for (k, v) in &ai.parameters {
                                                exif_row(ui, k, v);
                                            }
                                        }
                                    }
                                }
                            });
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
