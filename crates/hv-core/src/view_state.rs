use crate::types::{ExifOrientation, TransformMatrix2D};
use serde::{Deserialize, Serialize};

/// Page layout mode matching Honeyview/BandiView single, smart two-page, and webtoon modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageLayoutMode {
    /// Single page view.
    #[default]
    Single,
    /// Two pages side-by-side: Left = N, Right = N+1 (`7`).
    DoubleLeftToRight,
    /// Two pages side-by-side (manga): Right = N, Left = N+1 (`6`).
    DoubleRightToLeft,
    /// Continuous vertical scroll strip for webtoons (`3`).
    Webtoon,
}

impl PageLayoutMode {
    pub fn is_double(self) -> bool {
        matches!(self, Self::DoubleLeftToRight | Self::DoubleRightToLeft)
    }

    pub fn is_webtoon(self) -> bool {
        matches!(self, Self::Webtoon)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "1P",
            Self::DoubleLeftToRight => "2P L→R",
            Self::DoubleRightToLeft => "2P R→L",
            Self::Webtoon => "Webtoon",
        }
    }
}

/// Image sizing / fitting strategy matching Honeyview modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FitMode {
    /// Fit to window (shrink large images, enlarge small images).
    #[default]
    FitWindow,
    /// Shrink large images to fit window; keep small images at 100%.
    FitWindowShrinkOnly,
    /// Fit image width to viewport width (useful for comics/webtoons).
    FitWidth,
    /// Fit image height to viewport height.
    FitHeight,
    /// 1:1 original size (100%).
    Original100,
    /// User manually zoomed to a custom scale.
    Custom,
}

impl FitMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::FitWindow => "Fit",
            Self::FitWindowShrinkOnly => "Fit (Shrink)",
            Self::FitWidth => "Fit Width",
            Self::FitHeight => "Fit Height",
            Self::Original100 => "100%",
            Self::Custom => "Manual",
        }
    }
}

/// GPU resampling filter mode selectable in WGSL shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FilterMode {
    Nearest = 0,
    Bilinear = 1,
    #[default]
    Bicubic = 2,
    Lanczos3 = 3,
}

impl FilterMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nearest => "Nearest",
            Self::Bilinear => "Bilinear",
            Self::Bicubic => "Bicubic",
            Self::Lanczos3 => "Lanczos3",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Nearest => Self::Bilinear,
            Self::Bilinear => Self::Bicubic,
            Self::Bicubic => Self::Lanczos3,
            Self::Lanczos3 => Self::Nearest,
        }
    }
}

/// User-applied real-time image transforms (evaluated on GPU).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageTransform {
    /// Accumulated user dihedral transform (rotations & flips).
    pub user_matrix: TransformMatrix2D,
    pub invert_colors: bool,
    pub gamma: f32,
}

impl Default for ImageTransform {
    fn default() -> Self {
        Self {
            user_matrix: TransformMatrix2D::IDENTITY,
            invert_colors: false,
            gamma: 1.0,
        }
    }
}

impl ImageTransform {
    pub fn rotate_cw(&mut self) {
        self.user_matrix = self.user_matrix.mul(TransformMatrix2D::ROT_90_CW);
    }

    pub fn rotate_ccw(&mut self) {
        self.user_matrix = self.user_matrix.mul(TransformMatrix2D::ROT_270_CW);
    }

    pub fn flip_horizontal(&mut self) {
        self.user_matrix = self.user_matrix.mul(TransformMatrix2D::FLIP_H);
    }

    pub fn flip_vertical(&mut self) {
        self.user_matrix = self.user_matrix.mul(TransformMatrix2D::FLIP_V);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Combines EXIF orientation (applied first to raw image) with user transform.
    pub fn combined_matrix(self, exif_orientation: ExifOrientation, auto_rotate: bool) -> TransformMatrix2D {
        let base = if auto_rotate {
            exif_orientation.to_uv_matrix()
        } else {
            TransformMatrix2D::IDENTITY
        };
        base.mul(self.user_matrix)
    }
}

/// Current viewport / camera state for image rendering.
#[derive(Debug, Clone)]
pub struct ViewState {
    pub layout_mode: PageLayoutMode,
    /// Remembers the last used two-page reading direction for the `2` toggle key.
    pub last_double_direction: PageLayoutMode,
    /// Automatically display wide landscape images (spreads) alone in two-page mode.
    pub smart_wide_single: bool,
    /// Display the first page (index 0, cover) alone in two-page mode.
    pub cover_single: bool,
    pub fit_mode: FitMode,
    pub filter_mode: FilterMode,
    /// Zoom factor relative to 1:1 physical pixels (1.0 = 100%).
    pub zoom: f32,
    /// Pan offset in physical pixels from viewport center.
    pub pan_x: f32,
    pub pan_y: f32,
    /// When true (`Cmd+K`), changing images keeps current zoom & pan.
    pub lock_zoom: bool,
    /// Apply EXIF orientation automatically.
    pub auto_rotate_exif: bool,
    /// Apply per-monitor ICC/ICM color profile management (`C`).
    pub use_monitor_icc: bool,
    pub transform: ImageTransform,
    /// When true (`Enter`), hides all overlay bars even on mouse hover.
    pub ui_hidden: bool,
    /// When true (`Tab`), displays the EXIF info overlay.
    pub show_exif_overlay: bool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            layout_mode: PageLayoutMode::Single,
            last_double_direction: PageLayoutMode::DoubleLeftToRight,
            smart_wide_single: true,
            cover_single: true,
            fit_mode: FitMode::FitWindow,
            filter_mode: FilterMode::Bicubic,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            lock_zoom: false,
            auto_rotate_exif: true,
            use_monitor_icc: true,
            transform: ImageTransform::default(),
            ui_hidden: false,
            show_exif_overlay: false,
        }
    }
}

pub const MIN_ZOOM: f32 = 0.02;
pub const MAX_ZOOM: f32 = 32.0;

impl ViewState {
    /// Computes the effective scale factor (in physical pixels per source image texel)
    /// given the displayed image dimensions and physical viewport dimensions.
    pub fn effective_zoom(&self, img_w: u32, img_h: u32, view_w: u32, view_h: u32) -> f32 {
        if img_w == 0 || img_h == 0 || view_w == 0 || view_h == 0 {
            return 1.0;
        }
        let iw = img_w as f32;
        let ih = img_h as f32;
        let vw = view_w as f32;
        let vh = view_h as f32;

        match self.fit_mode {
            FitMode::FitWindow => (vw / iw).min(vh / ih),
            FitMode::FitWindowShrinkOnly => (vw / iw).min(vh / ih).min(1.0),
            FitMode::FitWidth => vw / iw,
            FitMode::FitHeight => vh / ih,
            FitMode::Original100 => 1.0,
            FitMode::Custom => self.zoom,
        }
        .clamp(MIN_ZOOM, MAX_ZOOM)
    }

    /// Sets a fit mode and resets pan accordingly (aligning to top when FitWidth overflows height).
    pub fn set_fit_mode(
        &mut self,
        mode: FitMode,
        img_w: u32,
        img_h: u32,
        view_w: u32,
        view_h: u32,
    ) {
        self.fit_mode = mode;
        self.zoom = self.effective_zoom(img_w, img_h, view_w, view_h);
        self.pan_x = 0.0;
        if mode == FitMode::FitWidth && img_h > 0 && view_h > 0 {
            let scaled_h = img_h as f32 * self.zoom;
            let vh = view_h as f32;
            if scaled_h > vh {
                // Start reading from top of tall image (comic/webtoon friendly).
                self.pan_y = (scaled_h - vh) * 0.5;
            } else {
                self.pan_y = 0.0;
            }
        } else {
            self.pan_y = 0.0;
        }
    }

    /// Resets view on image navigation unless `lock_zoom` is enabled.
    pub fn on_image_changed(
        &mut self,
        default_fit_mode: FitMode,
        img_w: u32,
        img_h: u32,
        view_w: u32,
        view_h: u32,
    ) {
        self.transform.reset();
        if !self.lock_zoom {
            self.set_fit_mode(default_fit_mode, img_w, img_h, view_w, view_h);
        } else {
            self.clamp_pan(img_w, img_h, view_w, view_h);
        }
    }

    /// Zooms smoothly by `factor` anchored at physical cursor coordinates `(cursor_x, cursor_y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn zoom_at(
        &mut self,
        factor: f32,
        cursor_x: f32,
        cursor_y: f32,
        img_w: u32,
        img_h: u32,
        view_w: u32,
        view_h: u32,
    ) {
        let old_zoom = self.effective_zoom(img_w, img_h, view_w, view_h);
        let new_zoom = (old_zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (new_zoom - old_zoom).abs() < 1e-6 {
            return;
        }

        let cx = view_w as f32 * 0.5;
        let cy = view_h as f32 * 0.5;
        let rel_x = cursor_x - cx;
        let rel_y = cursor_y - cy;

        let ratio = new_zoom / old_zoom;
        self.pan_x = rel_x - (rel_x - self.pan_x) * ratio;
        self.pan_y = rel_y - (rel_y - self.pan_y) * ratio;
        self.zoom = new_zoom;
        self.fit_mode = FitMode::Custom;
        self.clamp_pan(img_w, img_h, view_w, view_h);
    }

    /// Pans by delta in physical pixels and clamps to sensible viewport bounds.
    pub fn pan_by(
        &mut self,
        dx: f32,
        dy: f32,
        img_w: u32,
        img_h: u32,
        view_w: u32,
        view_h: u32,
    ) {
        self.pan_x += dx;
        self.pan_y += dy;
        self.clamp_pan(img_w, img_h, view_w, view_h);
    }

    /// Clamps pan so the image stays centered when smaller than the viewport
    /// and never leaves empty margin beyond its edges when larger.
    pub fn clamp_pan(&mut self, img_w: u32, img_h: u32, view_w: u32, view_h: u32) {
        if img_w == 0 || img_h == 0 || view_w == 0 || view_h == 0 {
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            return;
        }
        let z = self.effective_zoom(img_w, img_h, view_w, view_h);
        let scaled_w = img_w as f32 * z;
        let scaled_h = img_h as f32 * z;
        let vw = view_w as f32;
        let vh = view_h as f32;

        if scaled_w <= vw {
            self.pan_x = 0.0;
        } else {
            let max_pan_x = (scaled_w - vw) * 0.5;
            self.pan_x = self.pan_x.clamp(-max_pan_x, max_pan_x);
        }

        if scaled_h <= vh {
            self.pan_y = 0.0;
        } else {
            let max_pan_y = (scaled_h - vh) * 0.5;
            self.pan_y = self.pan_y.clamp(-max_pan_y, max_pan_y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_at_center_keeps_zero_pan() {
        let mut vs = ViewState::default();
        vs.zoom_at(2.0, 500.0, 400.0, 1000, 800, 1000, 800);
        assert_eq!(vs.fit_mode, FitMode::Custom);
        assert!((vs.zoom - 2.0).abs() < 1e-4);
        assert!(vs.pan_x.abs() < 1e-4);
        assert!(vs.pan_y.abs() < 1e-4);
    }

    #[test]
    fn clamp_pan_centers_small_image() {
        let mut vs = ViewState {
            fit_mode: FitMode::Original100,
            pan_x: 200.0,
            pan_y: -150.0,
            ..ViewState::default()
        };
        vs.clamp_pan(400, 300, 1000, 800);
        assert_eq!(vs.pan_x, 0.0);
        assert_eq!(vs.pan_y, 0.0);
    }
}
