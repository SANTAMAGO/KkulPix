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
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(self).unwrap_or_default();
        // Atomic write via sibling temp file + rename so crashes never truncate config.toml
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, serialized)?;
        std::fs::rename(&tmp, &path)
    }
}
