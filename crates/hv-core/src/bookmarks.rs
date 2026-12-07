use crate::types::ContainerKind;
use crate::view_state::PageLayoutMode;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LAST_POSITIONS: usize = 200;
const MAX_MANUAL_BOOKMARKS: usize = 200;

/// Saved reading position for a folder or archive container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkEntry {
    pub container_path: PathBuf,
    pub container_kind: ContainerKind,
    pub display_name: String,
    pub entry_name: String,
    pub page_index: usize,
    pub total_pages: usize,
    pub layout_mode: PageLayoutMode,
    pub saved_at_unix: u64,
}

impl BookmarkEntry {
    pub fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// Persistent store for automatic last-read positions (auto-bookmarks) and manual bookmarks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BookmarkStore {
    /// Most recent reading positions per container (newest first), automatically saved on exit/switch.
    pub last_positions: Vec<BookmarkEntry>,
    /// User-pinned manual bookmarks (`B` key, newest first).
    pub bookmarks: Vec<BookmarkEntry>,
}

impl BookmarkStore {
    pub fn store_path() -> Option<PathBuf> {
        ProjectDirs::from("io", "kkulpix", "KkulPix")
            .map(|dirs| dirs.data_local_dir().join("bookmarks.toml"))
    }

    fn legacy_store_path() -> Option<PathBuf> {
        ProjectDirs::from("io", "honeyview", "HoneyviewMac")
            .map(|dirs| dirs.data_local_dir().join("bookmarks.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::store_path() else {
            return Self::default();
        };
        if path.exists() {
            return Self::load_from(&path);
        }
        if let Some(legacy) = Self::legacy_store_path()
            && legacy.exists()
        {
            return Self::load_from(&legacy);
        }
        Self::default()
    }

    pub fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(content) => toml::from_str(&content).unwrap_or_else(|err| {
                tracing::warn!("Failed to parse bookmarks at {}: {err}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::store_path() else {
            return Ok(());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let serialized = toml::to_string_pretty(self).unwrap_or_default();
        // Atomic write via sibling temp file + rename so crashes never truncate bookmarks.toml
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, serialized)?;
        std::fs::rename(&tmp, path)
    }

    /// Records/updates the automatic last-read position for a container (moved to front).
    pub fn record_last_position(&mut self, entry: BookmarkEntry) {
        self.last_positions
            .retain(|e| e.container_path != entry.container_path);
        self.last_positions.insert(0, entry);
        self.last_positions.truncate(MAX_LAST_POSITIONS);
    }

    /// Looks up the last-read position for a container path.
    pub fn find_last_position(&self, container_path: &Path) -> Option<&BookmarkEntry> {
        self.last_positions
            .iter()
            .find(|e| e.container_path == container_path)
    }

    /// Adds or updates a manual bookmark (deduplicated by container_path + page_index).
    pub fn add_manual_bookmark(&mut self, entry: BookmarkEntry) {
        self.bookmarks.retain(|e| {
            !(e.container_path == entry.container_path && e.page_index == entry.page_index)
        });
        self.bookmarks.insert(0, entry);
        self.bookmarks.truncate(MAX_MANUAL_BOOKMARKS);
    }

    /// Removes a manual bookmark by index.
    pub fn remove_manual_bookmark(&mut self, idx: usize) {
        if idx < self.bookmarks.len() {
            self.bookmarks.remove(idx);
        }
    }

    /// Removes a last-position entry by index.
    pub fn remove_last_position(&mut self, idx: usize) {
        if idx < self.last_positions.len() {
            self.last_positions.remove(idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmark_store_roundtrips_and_deduplicates() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hv_bookmarks_test_{nanos}.toml"));

        let mut store = BookmarkStore::default();
        store.record_last_position(BookmarkEntry {
            container_path: PathBuf::from("/tmp/vol01.cbz"),
            container_kind: ContainerKind::Archive,
            display_name: "vol01.cbz".to_string(),
            entry_name: "010.jpg".to_string(),
            page_index: 9,
            total_pages: 100,
            layout_mode: PageLayoutMode::DoubleRightToLeft,
            saved_at_unix: 1000,
        });
        store.record_last_position(BookmarkEntry {
            container_path: PathBuf::from("/tmp/vol01.cbz"),
            container_kind: ContainerKind::Archive,
            display_name: "vol01.cbz".to_string(),
            entry_name: "025.jpg".to_string(),
            page_index: 24,
            total_pages: 100,
            layout_mode: PageLayoutMode::DoubleRightToLeft,
            saved_at_unix: 2000,
        });
        store.add_manual_bookmark(BookmarkEntry {
            container_path: PathBuf::from("/tmp/vol01.cbz"),
            container_kind: ContainerKind::Archive,
            display_name: "vol01.cbz".to_string(),
            entry_name: "025.jpg".to_string(),
            page_index: 24,
            total_pages: 100,
            layout_mode: PageLayoutMode::DoubleRightToLeft,
            saved_at_unix: 2000,
        });

        store.save_to(&path).unwrap();
        let loaded = BookmarkStore::load_from(&path);
        assert_eq!(loaded.last_positions.len(), 1);
        assert_eq!(loaded.last_positions[0].page_index, 24);
        assert_eq!(loaded.bookmarks.len(), 1);
        assert_eq!(
            loaded.find_last_position(Path::new("/tmp/vol01.cbz")).unwrap().entry_name,
            "025.jpg"
        );

        let _ = std::fs::remove_file(&path);
    }
}
