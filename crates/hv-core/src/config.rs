use crate::view_state::{FilterMode, FitMode, PageLayoutMode};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Behavior of the mouse scroll wheel without modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WheelBehavior {
    /// Honeyview default: scroll wheel switches prev/next image.
    #[default]
    NavigateImage,
    /// macOS Preview style: scroll wheel zooms in/out.
    Zoom,
}

/// Reading layout mode for the built-in Korean web-novel text viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextReadingMode {
    /// Page-turning mode (clean line-aligned viewport pagination).
    #[default]
    Paged,
    /// Continuous vertical scroll mode.
    ContinuousScroll,
}

impl TextReadingMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Paged => "Paged",
            Self::ContinuousScroll => "Scroll",
        }
    }

    pub fn label_ko(self) -> &'static str {
        match self {
            Self::Paged => "페이지 넘김",
            Self::ContinuousScroll => "연속 스크롤",
        }
    }
}

/// Font family presets backed by native macOS Korean system fonts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextFontFamily {
    /// Apple SD Gothic Neo / AppleGothic (clean modern Sans-serif).
    #[default]
    SansSerif,
    /// AppleMyungjo (book-style Korean Serif, popular for web novels).
    Serif,
    /// SF Mono / Menlo with Korean fallback (monospace).
    Monospace,
}

impl TextFontFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::SansSerif => "Gothic (Apple SD)",
            Self::Serif => "Myungjo (Serif)",
            Self::Monospace => "Monospace",
        }
    }
}

/// Reading color theme for the text viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextTheme {
    #[default]
    Dark,
    Sepia,
    Light,
    OledBlack,
}

impl TextTheme {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Sepia => "Sepia",
            Self::Light => "Light",
            Self::OledBlack => "OLED",
        }
    }
}

/// Encoding preference for text files (`Auto` detects UTF-8 / CP949 / EUC-KR / UTF-16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextEncodingPreference {
    #[default]
    Auto,
    Utf8,
    Cp949,
    EucKr,
    Utf16Le,
    Utf16Be,
}

impl TextEncodingPreference {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Utf8 => "UTF-8",
            Self::Cp949 => "CP949",
            Self::EucKr => "EUC-KR",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
        }
    }
}

/// Filename encoding mode for legacy non-UTF-8 ZIP archive entries (independent of TXT body encoding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ArchiveFilenameEncoding {
    /// Prefer verified 0x7075 Unicode Extra -> valid UTF-8 -> validated CP949 -> CP437 fallback.
    #[default]
    Auto,
    /// Force legacy non-UTF-8 ZIP entry names to decode as CP949 (Korean Windows).
    Cp949,
    /// Force legacy non-UTF-8 ZIP entry names to decode as CP437 (DOS / Western European).
    Cp437,
}

impl ArchiveFilenameEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Cp949 => "CP949",
            Self::Cp437 => "CP437",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Cp949,
            Self::Cp949 => Self::Cp437,
            Self::Cp437 => Self::Auto,
        }
    }
}

/// Preferred CJK regional font priority for app UI (filenames, TOC, search, bookmarks) and TXT viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CjkFontPreference {
    /// Korean primary (`ko` -> `ja` -> `zh-Hans` / `zh-Hant`).
    #[default]
    Korean,
    /// Japanese primary (`ja` -> `ko` -> `zh-Hans` / `zh-Hant`).
    Japanese,
    /// Simplified Chinese primary (`zh-Hans` -> `zh-Hant` -> `ja` -> `ko`).
    SimplifiedChinese,
    /// Traditional Chinese primary (`zh-Hant` -> `zh-Hans` -> `ja` -> `ko`).
    TraditionalChinese,
}

impl CjkFontPreference {
    pub fn bcp47(self) -> &'static str {
        match self {
            Self::Korean => "ko",
            Self::Japanese => "ja",
            Self::SimplifiedChinese => "zh-Hans",
            Self::TraditionalChinese => "zh-Hant",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Korean => "한국어 (ko)",
            Self::Japanese => "日本語 (ja)",
            Self::SimplifiedChinese => "简体中文 (zh-Hans)",
            Self::TraditionalChinese => "繁體中文 (zh-Hant)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Korean => "KO",
            Self::Japanese => "JA",
            Self::SimplifiedChinese => "ZH-S",
            Self::TraditionalChinese => "ZH-T",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Korean => Self::Japanese,
            Self::Japanese => Self::SimplifiedChinese,
            Self::SimplifiedChinese => Self::TraditionalChinese,
            Self::TraditionalChinese => Self::Korean,
        }
    }
}

/// Page display layout for the built-in PDF viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PdfDisplayMode {
    /// Continuous vertical scrolling across PDF pages.
    #[default]
    ContinuousScroll,
    /// Single-page paged mode.
    Paged,
}

impl PdfDisplayMode {
    pub fn label_ko(self) -> &'static str {
        match self {
            Self::Paged => "페이지 넘김",
            Self::ContinuousScroll => "연속 스크롤",
        }
    }
}

/// Zoom/fit mode for the built-in PDF viewer (independent of TXT viewer font size).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PdfFitMode {
    #[default]
    FitPage,
    FitWidth,
    CustomZoom,
}

impl PdfFitMode {
    pub fn label_ko(self) -> &'static str {
        match self {
            Self::FitPage => "페이지 맞춤",
            Self::FitWidth => "너비 맞춤",
            Self::CustomZoom => "사용자 확대",
        }
    }
}

/// Persisted PDF viewer preferences (independent of TXT viewer settings).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PdfViewerConfig {
    pub display_mode: PdfDisplayMode,
    pub fit_mode: PdfFitMode,
    pub zoom_scale: f32,
    pub show_toc: bool,
}

impl Default for PdfViewerConfig {
    fn default() -> Self {
        Self {
            display_mode: PdfDisplayMode::ContinuousScroll,
            fit_mode: PdfFitMode::FitPage,
            zoom_scale: 1.0,
            show_toc: false,
        }
    }
}

/// Persisted typography, layout, theme, and reading preferences for the text viewer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TextViewerConfig {
    pub reading_mode: TextReadingMode,
    pub font_family: TextFontFamily,
    pub font_size: f32,
    pub letter_spacing: f32,
    pub line_height_multiplier: f32,
    pub margin_horizontal: f32,
    pub margin_vertical: f32,
    pub max_column_width: f32,
    pub theme: TextTheme,
    pub encoding: TextEncodingPreference,
}

impl Default for TextViewerConfig {
    fn default() -> Self {
        Self {
            reading_mode: TextReadingMode::Paged,
            font_family: TextFontFamily::SansSerif,
            font_size: 19.0,
            letter_spacing: 0.4,
            line_height_multiplier: 1.75,
            margin_horizontal: 84.0,
            margin_vertical: 44.0,
            max_column_width: 820.0,
            theme: TextTheme::Dark,
            encoding: TextEncodingPreference::Auto,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub default_layout_mode: PageLayoutMode,
    pub last_double_direction: PageLayoutMode,
    pub cover_single: bool,
    pub default_fit_mode: FitMode,
    pub default_filter_mode: FilterMode,
    pub auto_rotate_exif: bool,
    pub use_monitor_icc: bool,
    pub wheel_behavior: WheelBehavior,
    pub prefetch_ahead: usize,
    pub prefetch_behind: usize,
    pub cache_memory_mb: usize,
    pub background_rgb: [f32; 3],
    pub zoom_step_factor: f32,
    pub window_width: u32,
    pub window_height: u32,
    pub archive_filename_encoding: ArchiveFilenameEncoding,
    pub cjk_font_preference: CjkFontPreference,
    pub text_viewer: TextViewerConfig,
    pub pdf_viewer: PdfViewerConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            default_layout_mode: PageLayoutMode::Single,
            last_double_direction: PageLayoutMode::DoubleLeftToRight,
            cover_single: true,
            default_fit_mode: FitMode::FitWindow,
            default_filter_mode: FilterMode::Bicubic,
            auto_rotate_exif: true,
            use_monitor_icc: true,
            wheel_behavior: WheelBehavior::NavigateImage,
            prefetch_ahead: 4,
            prefetch_behind: 2,
            cache_memory_mb: 512,
            background_rgb: [0.078, 0.078, 0.086], // #141416
            zoom_step_factor: 1.25,
            window_width: 1280,
            window_height: 840,
            archive_filename_encoding: ArchiveFilenameEncoding::Auto,
            cjk_font_preference: CjkFontPreference::Korean,
            text_viewer: TextViewerConfig::default(),
            pdf_viewer: PdfViewerConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> Option<PathBuf> {
        ProjectDirs::from("io", "kkulpix", "KkulPix")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    fn legacy_config_path() -> Option<PathBuf> {
        ProjectDirs::from("io", "honeyview", "HoneyviewMac")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        if let Ok(content) = std::fs::read_to_string(&path) {
            return toml::from_str(&content).unwrap_or_else(|err| {
                tracing::warn!("Failed to parse config at {}: {err}", path.display());
                Self::default()
            });
        }
        // Seamless one-time migration from pre-rebrand HoneyviewMac config if present
        if let Some(legacy) = Self::legacy_config_path()
            && let Ok(content) = std::fs::read_to_string(&legacy)
            && let Ok(cfg) = toml::from_str::<Self>(&content)
        {
            return cfg;
        }
        Self::default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::config_path() else {
            return Ok(());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        let serialized = toml::to_string_pretty(self).unwrap_or_default();
        crate::atomic_write_file(path, serialized.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_viewer_config_roundtrips_and_defaults_for_legacy_toml() {
        let mut cfg = AppConfig::default();
        cfg.text_viewer.reading_mode = TextReadingMode::ContinuousScroll;
        cfg.text_viewer.font_family = TextFontFamily::Serif;
        cfg.text_viewer.font_size = 22.0;
        cfg.text_viewer.letter_spacing = 1.6;
        cfg.text_viewer.line_height_multiplier = 2.0;
        cfg.text_viewer.margin_horizontal = 120.0;
        cfg.text_viewer.margin_vertical = 60.0;
        cfg.text_viewer.theme = TextTheme::Sepia;
        cfg.text_viewer.encoding = TextEncodingPreference::Cp949;
        cfg.archive_filename_encoding = ArchiveFilenameEncoding::Cp437;
        cfg.cjk_font_preference = CjkFontPreference::Japanese;
        cfg.pdf_viewer.display_mode = PdfDisplayMode::Paged;
        cfg.pdf_viewer.fit_mode = PdfFitMode::FitWidth;
        cfg.pdf_viewer.zoom_scale = 1.5;
        cfg.pdf_viewer.show_toc = true;

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed.text_viewer.reading_mode, TextReadingMode::ContinuousScroll);
        assert_eq!(parsed.text_viewer.font_family, TextFontFamily::Serif);
        assert!((parsed.text_viewer.font_size - 22.0).abs() < 0.01);
        assert!((parsed.text_viewer.letter_spacing - 1.6).abs() < 0.01);
        assert!((parsed.text_viewer.line_height_multiplier - 2.0).abs() < 0.01);
        assert!((parsed.text_viewer.margin_horizontal - 120.0).abs() < 0.01);
        assert_eq!(parsed.text_viewer.theme, TextTheme::Sepia);
        assert_eq!(parsed.text_viewer.encoding, TextEncodingPreference::Cp949);
        assert_eq!(parsed.archive_filename_encoding, ArchiveFilenameEncoding::Cp437);
        assert_eq!(parsed.cjk_font_preference, CjkFontPreference::Japanese);
        assert_eq!(parsed.pdf_viewer.display_mode, PdfDisplayMode::Paged);
        assert_eq!(parsed.pdf_viewer.fit_mode, PdfFitMode::FitWidth);
        assert!((parsed.pdf_viewer.zoom_scale - 1.5).abs() < 0.01);
        assert!(parsed.pdf_viewer.show_toc);

        // Legacy v0.1.3 config without `[text_viewer]`, `[pdf_viewer]`, `cjk_font_preference`, or
        // `archive_filename_encoding` must deserialize cleanly with defaults
        let legacy: AppConfig = toml::from_str("window_width = 1440\nwindow_height = 900\n").unwrap();
        assert_eq!(legacy.window_width, 1440);
        assert_eq!(legacy.archive_filename_encoding, ArchiveFilenameEncoding::Auto);
        assert_eq!(legacy.cjk_font_preference, CjkFontPreference::Korean);
        assert_eq!(legacy.text_viewer.reading_mode, TextReadingMode::Paged);
        assert_eq!(legacy.text_viewer.encoding, TextEncodingPreference::Auto);
        assert_eq!(legacy.pdf_viewer.display_mode, PdfDisplayMode::ContinuousScroll);
        assert_eq!(legacy.pdf_viewer.fit_mode, PdfFitMode::FitPage);
    }
}
