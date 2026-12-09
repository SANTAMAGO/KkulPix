use egui::{Align, Align2, Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Vec2};
use hv_core::{BookmarkEntry, BookmarkStore, ContainerKind, ImageEntry};

#[derive(Debug, Clone)]
pub enum ImageListAction {
    JumpTo(usize),
    Close,
}

#[derive(Debug, Clone, Default)]
pub struct ImageListState {
    pub open: bool,
    pub selected_index: usize,
    pub filter: String,
    pub filter_focused: bool,
    pub needs_scroll: bool,
}

impl ImageListState {
    pub fn open_at(&mut self, current_index: usize) {
        self.open = true;
        self.selected_index = current_index;
        self.filter.clear();
        self.filter_focused = false;
        self.needs_scroll = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.filter_focused = false;
    }

    pub fn filtered_indices(&self, entries: &[ImageEntry]) -> Vec<usize> {
        if self.filter.trim().is_empty() {
            (0..entries.len()).collect()
        } else {
            let needle = self.filter.to_lowercase();
            entries
                .iter()
                .enumerate()
                .filter(|(i, e)| {
                    e.name.to_lowercase().contains(&needle)
                        || format!("{}", i + 1).contains(&needle)
                })
                .map(|(i, _)| i)
                .collect()
        }
    }

    pub fn move_selection(&mut self, entries: &[ImageEntry], delta: isize) {
        let filtered = self.filtered_indices(entries);
        if filtered.is_empty() {
            return;
        }
        let pos = filtered
            .iter()
            .position(|&i| i == self.selected_index)
            .unwrap_or(0);
        let next = (pos as isize + delta).clamp(0, (filtered.len() - 1) as isize) as usize;
        self.selected_index = filtered[next];
        self.needs_scroll = true;
    }

    pub fn select_edge(&mut self, entries: &[ImageEntry], end: bool) {
        let filtered = self.filtered_indices(entries);
        if let Some(&idx) = if end { filtered.last() } else { filtered.first() } {
            self.selected_index = idx;
            self.needs_scroll = true;
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        container_name: &str,
        container_kind: ContainerKind,
        entries: &[ImageEntry],
        current_index: usize,
    ) -> Option<ImageListAction> {
        if !self.open {
            return None;
        }

        let mut action: Option<ImageListAction> = None;
        let kind_title = match container_kind {
            ContainerKind::Archive => "Archive Image List",
            ContainerKind::Folder => "Folder Image List",
        };

        egui::Area::new(egui::Id::unique("archive_image_list_modal"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 25, 31, 248))
                    .stroke(Stroke::new(1.2, Color32::from_rgb(76, 82, 102)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(540.0);
                        ui.set_max_height(520.0);

                        // Header
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(kind_title)
                                    .size(15.0)
                                    .strong()
                                    .color(Color32::from_rgb(252, 216, 102)),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "— {} ({} images)",
                                    container_name,
                                    entries.len()
                                ))
                                .size(13.0)
                                .color(Color32::from_rgb(198, 205, 220)),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("✕ Close").clicked() {
                                        action = Some(ImageListAction::Close);
                                    }
                                },
                            );
                        });

                        ui.add_space(8.0);

                        // Filter bar
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.filter)
                                    .hint_text("Filter by filename or page number...")
                                    .desired_width(ui.available_width()),
                            );
                            self.filter_focused = resp.has_focus();
                        });

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);

                        let filtered = self.filtered_indices(entries);
                        let scroll_now = self.needs_scroll;
                        self.needs_scroll = false;

                        egui::ScrollArea::vertical()
                            .id_salt("archive_image_list_scroll")
                            .max_height(380.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if filtered.is_empty() {
                                    ui.label(
                                        RichText::new("No matching images.")
                                            .color(Color32::from_rgb(150, 158, 174)),
                                    );
                                    return;
                                }

                                for &idx in &filtered {
                                    let entry = &entries[idx];
                                    let is_selected = idx == self.selected_index;
                                    let is_current = idx == current_index;

                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(ui.available_width(), 30.0),
                                        Sense::click(),
                                    );

                                    if scroll_now && is_selected {
                                        response.scroll_to_me(Some(Align::Center));
                                    }

                                    let painter = ui.painter();
                                    if is_selected {
                                        painter.rect(
                                            rect,
                                            CornerRadius::same(6),
                                            Color32::from_rgb(56, 48, 26),
                                            Stroke::new(1.0, Color32::from_rgb(236, 194, 78)),
                                            egui::StrokeKind::Inside,
                                        );
                                    } else if response.hovered() {
                                        painter.rect_filled(
                                            rect,
                                            CornerRadius::same(6),
                                            Color32::from_rgb(38, 41, 52),
                                        );
                                    }

                                    let num_text = if is_current {
                                        format!("● {:>4}", idx + 1)
                                    } else {
                                        format!("  {:>4}", idx + 1)
                                    };
                                    painter.text(
                                        egui::pos2(rect.min.x + 8.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        num_text,
                                        egui::FontId::monospace(12.0),
                                        if is_current || is_selected {
                                            Color32::from_rgb(252, 216, 102)
                                        } else {
                                            Color32::from_rgb(148, 156, 174)
                                        },
                                    );

                                    painter.text(
                                        egui::pos2(rect.min.x + 68.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        &entry.name,
                                        egui::FontId::proportional(13.0),
                                        if is_selected {
                                            Color32::WHITE
                                        } else {
                                            Color32::from_rgb(228, 232, 240)
                                        },
                                    );

                                    painter.text(
                                        egui::pos2(rect.max.x - 10.0, rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        format_bytes(entry.file_size),
                                        egui::FontId::proportional(11.5),
                                        Color32::from_rgb(152, 160, 178),
                                    );

                                    if response.clicked() {
                                        self.selected_index = idx;
                                        action = Some(ImageListAction::JumpTo(idx));
                                    }
                                }
                            });

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "↑↓ / PgUp·PgDn: Select  •  Enter or Click: Jump to Page  •  Esc: Close",
                            )
                            .size(11.5)
                            .color(Color32::from_rgb(152, 160, 178)),
                        );
                    });
            });

        action
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BookmarkTab {
    #[default]
    AutoSaved,
    Manual,
}

#[derive(Debug, Clone)]
pub enum BookmarkPanelAction {
    Open(BookmarkEntry),
    DeleteAuto(usize),
    DeleteManual(usize),
    Close,
}

#[derive(Debug, Clone, Default)]
pub struct BookmarksPanelState {
    pub open: bool,
    pub tab: BookmarkTab,
}

impl BookmarksPanelState {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        store: &BookmarkStore,
    ) -> Option<BookmarkPanelAction> {
        if !self.open {
            return None;
        }

        let mut action: Option<BookmarkPanelAction> = None;

        egui::Area::new(egui::Id::unique("bookmarks_modal"))
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24, 25, 31, 248))
                    .stroke(Stroke::new(1.2, Color32::from_rgb(76, 82, 102)))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(640.0);
                        ui.set_max_height(520.0);

                        // Header + Tabs
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Bookmarks & Last Read")
                                    .size(15.0)
                                    .strong()
                                    .color(Color32::from_rgb(252, 216, 102)),
                            );
                            ui.add_space(10.0);

                            if ui
                                .selectable_label(
                                    self.tab == BookmarkTab::AutoSaved,
                                    format!("Auto-Saved ({})", store.last_positions.len()),
                                )
                                .clicked()
                            {
                                self.tab = BookmarkTab::AutoSaved;
                            }
                            if ui
                                .selectable_label(
                                    self.tab == BookmarkTab::Manual,
                                    format!("Pinned ({})", store.bookmarks.len()),
                                )
                                .clicked()
                            {
                                self.tab = BookmarkTab::Manual;
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("✕ Close").clicked() {
                                        action = Some(BookmarkPanelAction::Close);
                                    }
                                },
                            );
                        });

                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(8.0);

                        let list = match self.tab {
                            BookmarkTab::AutoSaved => &store.last_positions,
                            BookmarkTab::Manual => &store.bookmarks,
                        };

                        egui::ScrollArea::vertical()
                            .id_salt("bookmarks_scroll")
                            .max_height(390.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if list.is_empty() {
                                    let empty_msg = match self.tab {
                                        BookmarkTab::AutoSaved => {
                                            "No auto-saved reading positions yet. Your last position is automatically saved when closing KkulPix."
                                        }
                                        BookmarkTab::Manual => {
                                            "No pinned bookmarks yet. Press B while viewing an image to bookmark the current page."
                                        }
                                    };
                                    ui.add_space(24.0);
                                    ui.label(
                                        RichText::new(empty_msg)
                                            .size(13.0)
                                            .color(Color32::from_rgb(160, 168, 184)),
                                    );
                                    return;
                                }

                                for (idx, item) in list.iter().enumerate() {
                                    let exists = item.container_path.exists();
                                    Frame::new()
                                        .fill(Color32::from_rgb(31, 33, 41))
                                        .stroke(Stroke::new(1.0, Color32::from_rgb(52, 56, 70)))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::symmetric(12, 8))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                let kind_badge = if item.is_pdf {
                                                    "PDF"
                                                } else if item.is_text {
                                                    match item.container_kind {
                                                        ContainerKind::Archive => "TXT·ARC",
                                                        ContainerKind::Folder => "TXT",
                                                    }
                                                } else {
                                                    match item.container_kind {
                                                        ContainerKind::Archive => "ARC",
                                                        ContainerKind::Folder => "DIR",
                                                    }
                                                };
                                                let badge_bg = if item.is_pdf {
                                                    Color32::from_rgb(182, 52, 58)
                                                } else {
                                                    match item.container_kind {
                                                        ContainerKind::Archive => {
                                                            Color32::from_rgb(52, 102, 190)
                                                        }
                                                        ContainerKind::Folder => {
                                                            Color32::from_rgb(184, 144, 44)
                                                        }
                                                    }
                                                };
                                                Frame::new()
                                                    .fill(badge_bg)
                                                    .corner_radius(CornerRadius::same(4))
                                                    .inner_margin(Margin::symmetric(6, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(kind_badge)
                                                                .size(10.5)
                                                                .strong()
                                                                .color(Color32::WHITE),
                                                        );
                                                    });

                                                ui.vertical(|ui| {
                                                    ui.horizontal(|ui| {
                                                        let name_color = if exists {
                                                            Color32::WHITE
                                                        } else {
                                                            Color32::from_rgb(150, 110, 110)
                                                        };
                                                        ui.label(
                                                            RichText::new(&item.display_name)
                                                                .size(13.5)
                                                                .strong()
                                                                .color(name_color),
                                                        );
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "[{}/{}] {}",
                                                                item.page_index + 1,
                                                                item.total_pages,
                                                                item.entry_name
                                                            ))
                                                            .size(12.5)
                                                            .color(Color32::from_rgb(
                                                                252, 216, 102,
                                                            )),
                                                        );
                                                        if item.layout_mode.is_double() {
                                                            ui.label(
                                                                RichText::new(
                                                                    item.layout_mode.label(),
                                                                )
                                                                .size(11.0)
                                                                .color(Color32::from_rgb(
                                                                    145, 205, 255,
                                                                )),
                                                            );
                                                        }
                                                    });
                                                    ui.label(
                                                        RichText::new(
                                                            item.container_path
                                                                .display()
                                                                .to_string(),
                                                        )
                                                        .size(11.0)
                                                        .color(Color32::from_rgb(142, 150, 168)),
                                                    );
                                                });

                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if ui
                                                            .button("✕")
                                                            .on_hover_text("Remove")
                                                            .clicked()
                                                        {
                                                            action = Some(match self.tab {
                                                                BookmarkTab::AutoSaved => {
                                                                    BookmarkPanelAction::DeleteAuto(
                                                                        idx,
                                                                    )
                                                                }
                                                                BookmarkTab::Manual => {
                                                                    BookmarkPanelAction::DeleteManual(
                                                                        idx,
                                                                    )
                                                                }
                                                            });
                                                        }
                                                        if ui
                                                            .add_enabled(
                                                                exists,
                                                                egui::Button::new(
                                                                    RichText::new("Resume")
                                                                        .strong()
                                                                        .color(Color32::from_rgb(
                                                                            255, 226, 128,
                                                                        )),
                                                                ),
                                                            )
                                                            .clicked()
                                                        {
                                                            action = Some(
                                                                BookmarkPanelAction::Open(
                                                                    item.clone(),
                                                                ),
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(6.0);
                                }
                            });

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "B: Pin Bookmark  •  F3: Toggle Bookmarks  •  Last reading position is auto-saved on exit",
                            )
                            .size(11.5)
                            .color(Color32::from_rgb(152, 160, 178)),
                        );
                    });
            });

        action
    }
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
