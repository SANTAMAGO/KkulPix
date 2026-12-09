pub mod action;
pub mod bookmarks;
pub mod config;
pub mod types;
pub mod view_state;

pub use action::AppAction;
pub use bookmarks::{BookmarkEntry, BookmarkStore};
pub use config::{
    AppConfig, ArchiveFilenameEncoding, CjkFontPreference, PdfDisplayMode, PdfFitMode,
    PdfViewerConfig, TextEncodingPreference, TextFontFamily, TextReadingMode, TextTheme,
    TextViewerConfig, WheelBehavior,
};
pub use types::{
    AiGenerationInfo, AnimationFrame, ContainerKind, DecodedImage, ExifOrientation, ExifSummary,
    ImageEntry, TransformMatrix2D,
};
pub use view_state::{FilterMode, FitMode, ImageTransform, PageLayoutMode, ViewState};

/// Atomically writes `contents` to `path` via an exclusively created unique sibling temp file
/// (`O_CREAT | O_EXCL` with PID + monotonic counter) followed by atomic `rename`.
///
/// Safe under concurrent saves: each writer owns its own temp file, and on any write/rename
/// error only that writer's temp file is removed while the last committed target remains intact.
pub(crate) fn atomic_write_file(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("kkulpix");
    let pid = std::process::id();

    let (mut file, tmp_path) = {
        let mut attempt = 0u32;
        loop {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => break (f, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 256 => {
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    };

    let write_res = file.write_all(contents).and_then(|()| file.flush());
    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn concurrent_config_and_bookmark_saves_leave_valid_toml_and_no_temp_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_atomic_save_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg_path = dir.join("config.toml");
        let bm_path = dir.join("bookmarks.toml");

        std::thread::scope(|scope| {
            for t in 0..4u32 {
                let cfg_p = cfg_path.clone();
                let bm_p = bm_path.clone();
                scope.spawn(move || {
                    for iter in 0..25u32 {
                        let cfg = AppConfig {
                            window_width: 1200 + t * 100 + iter,
                            window_height: 800 + iter,
                            default_layout_mode: if (t + iter).is_multiple_of(2) {
                                PageLayoutMode::DoubleLeftToRight
                            } else {
                                PageLayoutMode::Single
                            },
                            ..AppConfig::default()
                        };
                        cfg.save_to(&cfg_p).unwrap();

                        let mut store = BookmarkStore::default();
                        store.record_last_position(BookmarkEntry {
                            container_path: std::path::PathBuf::from(format!("/tmp/book_{t}.cbz")),
                            container_kind: ContainerKind::Archive,
                            display_name: format!("book_{t}.cbz"),
                            entry_name: format!("{iter:03}.png"),
                            page_index: iter as usize,
                            total_pages: 50,
                            layout_mode: PageLayoutMode::DoubleRightToLeft,
                            saved_at_unix: (t * 1000 + iter) as u64,
                            is_text: false,
                            text_byte_offset: 0,
                            text_row_offset: 0,
                            text_char_offset: 0,
                            entry_id: None,
                            is_pdf: false,
                            has_pdf_dest: false,
                            pdf_dest_x_tenth: 0,
                            pdf_dest_y_tenth: 0,
                        });
                        store.save_to(&bm_p).unwrap();
                    }
                });
            }
        });

        // Both final files must parse cleanly as valid complete TOML
        let cfg_raw = std::fs::read_to_string(&cfg_path).unwrap();
        let parsed_cfg: AppConfig = toml::from_str(&cfg_raw).expect("valid config TOML");
        assert!(parsed_cfg.window_width >= 1200);

        let bm_raw = std::fs::read_to_string(&bm_path).unwrap();
        let parsed_bm: BookmarkStore = toml::from_str(&bm_raw).expect("valid bookmarks TOML");
        assert_eq!(parsed_bm.last_positions.len(), 1);

        // Zero leftover `.tmp` files
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_cleans_up_temp_file_on_rename_failure() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_atomic_err_test_{nanos}"));
        let blocking_dir = dir.join("config.toml");
        std::fs::create_dir_all(&blocking_dir).unwrap();

        // Attempting to atomically replace a directory with a regular file must fail AND clean up its tmp
        let err = atomic_write_file(&blocking_dir, b"window_width = 1280\n");
        assert!(err.is_err());

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file leaked on rename error: {leftovers:?}");
        assert!(blocking_dir.is_dir());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
