use crate::types::ContainerKind;
use crate::view_state::PageLayoutMode;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LAST_POSITIONS: usize = 200;
const MAX_MANUAL_BOOKMARKS: usize = 200;

/// Saved reading position for a folder or archive container (images or text chapters).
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
    /// True when this bookmark belongs to the text viewer (folder or archive of TXT chapters).
    #[serde(default)]
    pub is_text: bool,
    /// Exact byte offset inside the active text file for pinpoint position restore.
    #[serde(default)]
    pub text_byte_offset: u64,
    /// Visual wrapped row offset within the line at `text_byte_offset` (mid-paragraph Paged restore).
    #[serde(default)]
    pub text_row_offset: usize,
    /// Character offset within the line at `text_byte_offset` (layout-resilient mid-paragraph restore).
    #[serde(default)]
    pub text_char_offset: usize,
    /// Stable container-internal entry identity (e.g. ZIP index + raw-name/body CRC32 + size) so
    /// changing ZIP filename encoding still resolves the exact same chapter/image even after re-sorting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    /// True when this bookmark belongs to a local PDF document (independent of image/text positions).
    #[serde(default)]
    pub is_pdf: bool,
    /// True when `pdf_dest_x_tenth` / `pdf_dest_y_tenth` hold a saved PDFDestination page point.
    #[serde(default)]
    pub has_pdf_dest: bool,
    /// Saved PDFDestination X coordinate in tenths of a PDF point (`x * 10.0`).
    #[serde(default)]
    pub pdf_dest_x_tenth: i32,
    /// Saved PDFDestination Y coordinate in tenths of a PDF point (`y * 10.0`).
    #[serde(default)]
    pub pdf_dest_y_tenth: i32,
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
        let serialized = toml::to_string_pretty(self).unwrap_or_default();
        crate::atomic_write_file(path, serialized.as_bytes())
    }

    /// Records/updates the automatic last-read position for a `(container_path, is_text, is_pdf)`
    /// tuple (moved to front), keeping image, text, and PDF positions strictly independent.
    pub fn record_last_position(&mut self, entry: BookmarkEntry) {
        self.last_positions.retain(|e| {
            !(e.container_path == entry.container_path
                && e.is_text == entry.is_text
                && e.is_pdf == entry.is_pdf)
        });
        self.last_positions.insert(0, entry);
        self.last_positions.truncate(MAX_LAST_POSITIONS);
    }

    /// Looks up the last-read position for a container path and viewer kind (`is_text`, non-PDF).
    pub fn find_last_position_for(
        &self,
        container_path: &Path,
        is_text: bool,
    ) -> Option<&BookmarkEntry> {
        self.last_positions.iter().find(|e| {
            e.container_path == container_path && !e.is_pdf && e.is_text == is_text
        })
    }

    /// Looks up the last-read position for a PDF document path (independent of image/TXT positions).
    pub fn find_last_pdf_position(&self, pdf_path: &Path) -> Option<&BookmarkEntry> {
        self.last_positions
            .iter()
            .find(|e| e.container_path == pdf_path && e.is_pdf)
    }

    /// Looks up the last-read image position for a container path (legacy helper).
    pub fn find_last_position(&self, container_path: &Path) -> Option<&BookmarkEntry> {
        self.find_last_position_for(container_path, false)
    }

    /// Adds or updates a manual bookmark.
    ///
    /// Deduplication rules within the same `(container_path, is_text, is_pdf)`:
    /// - Both entries carry a stable `entry_id` -> deduplicate strictly by `entry_id`.
    /// - Only one entry carries a stable `entry_id` (legacy bookmark vs new ZIP bookmark) ->
    ///   NEVER overwrite solely by `page_index` because sort order can flip across ZIP filename
    ///   encodings; preserve the legacy bookmark when identity is ambiguous.
    /// - Neither carries a stable `entry_id` (folders / PDFs / legacy / non-ZIP archives) ->
    ///   deduplicate by `page_index`.
    pub fn add_manual_bookmark(&mut self, entry: BookmarkEntry) {
        self.bookmarks.retain(|e| {
            if e.container_path != entry.container_path
                || e.is_text != entry.is_text
                || e.is_pdf != entry.is_pdf
            {
                return true;
            }
            match (&e.entry_id, &entry.entry_id) {
                (Some(a), Some(b)) => a != b,
                (None, Some(_)) | (Some(_), None) => true,
                (None, None) => e.page_index != entry.page_index,
            }
        });
        self.bookmarks.insert(0, entry);
        self.bookmarks.truncate(MAX_MANUAL_BOOKMARKS);
    }

    /// Upgrades legacy ZIP bookmarks (`entry_id == None`) matching `(container_path, is_text, entry_name)`
    /// by recording the resolved stable `new_entry_id` without altering unrelated bookmarks.
    pub fn upgrade_legacy_entry_id(
        &mut self,
        container_path: &Path,
        is_text: bool,
        entry_name: &str,
        new_entry_id: &str,
    ) -> bool {
        let mut changed = false;
        for list in [&mut self.bookmarks, &mut self.last_positions] {
            for entry in list.iter_mut() {
                if entry.container_path == container_path
                    && entry.is_text == is_text
                    && entry.entry_id.is_none()
                    && entry.entry_name == entry_name
                {
                    entry.entry_id = Some(new_entry_id.to_owned());
                    changed = true;
                }
            }
        }
        changed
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
        store.record_last_position(BookmarkEntry {
            container_path: PathBuf::from("/tmp/vol01.cbz"),
            container_kind: ContainerKind::Archive,
            display_name: "vol01.cbz".to_string(),
            entry_name: "025.jpg".to_string(),
            page_index: 24,
            total_pages: 100,
            layout_mode: PageLayoutMode::DoubleRightToLeft,
            saved_at_unix: 2000,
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
        store.add_manual_bookmark(BookmarkEntry {
            container_path: PathBuf::from("/tmp/vol01.cbz"),
            container_kind: ContainerKind::Archive,
            display_name: "vol01.cbz".to_string(),
            entry_name: "025.jpg".to_string(),
            page_index: 24,
            total_pages: 100,
            layout_mode: PageLayoutMode::DoubleRightToLeft,
            saved_at_unix: 2000,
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

    #[test]
    fn text_bookmark_roundtrips_byte_offset_and_loads_legacy_toml_without_text_fields() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hv_text_bookmarks_test_{nanos}.toml"));

        let mut store = BookmarkStore::default();
        store.record_last_position(BookmarkEntry {
            container_path: PathBuf::from("/tmp/novel.zip"),
            container_kind: ContainerKind::Archive,
            display_name: "novel.zip".to_string(),
            entry_name: "10화.txt".to_string(),
            page_index: 9,
            total_pages: 120,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 3000,
            is_text: true,
            text_byte_offset: 1_234_567,
            text_row_offset: 9,
            text_char_offset: 420,
            entry_id: Some("zip:9:aabbccdd:11223344:2000000".to_string()),
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        });
        store.save_to(&path).unwrap();

        let loaded = BookmarkStore::load_from(&path);
        let found = loaded
            .find_last_position_for(Path::new("/tmp/novel.zip"), true)
            .unwrap();
        assert!(found.is_text);
        assert_eq!(found.entry_name, "10화.txt");
        assert_eq!(found.page_index, 9);
        assert_eq!(found.text_byte_offset, 1_234_567);
        assert_eq!(found.text_row_offset, 9);
        assert_eq!(found.text_char_offset, 420);
        assert_eq!(
            found.entry_id.as_deref(),
            Some("zip:9:aabbccdd:11223344:2000000")
        );

        // Saving image and text positions & manual bookmarks for the EXACT SAME folder/page 0
        // must keep both independently without overwriting each other!
        let shared_dir = PathBuf::from("/tmp/shared_folder");
        let img_bm = BookmarkEntry {
            container_path: shared_dir.clone(),
            container_kind: ContainerKind::Folder,
            display_name: "shared_folder".to_string(),
            entry_name: "cover.png".to_string(),
            page_index: 0,
            total_pages: 3,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 4000,
            is_text: false,
            text_byte_offset: 0,
            text_row_offset: 0,
            text_char_offset: 0,
            entry_id: None,
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        };
        let txt_bm = BookmarkEntry {
            container_path: shared_dir.clone(),
            container_kind: ContainerKind::Folder,
            display_name: "shared_folder".to_string(),
            entry_name: "1화.txt".to_string(),
            page_index: 0,
            total_pages: 10,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 4001,
            is_text: true,
            text_byte_offset: 8192,
            text_row_offset: 7,
            text_char_offset: 315,
            entry_id: None,
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        };
        store.record_last_position(img_bm.clone());
        store.record_last_position(txt_bm.clone());
        store.add_manual_bookmark(img_bm);
        store.add_manual_bookmark(txt_bm);
        store.save_to(&path).unwrap();

        let reloaded = BookmarkStore::load_from(&path);
        let img_last = reloaded.find_last_position_for(&shared_dir, false).unwrap();
        let txt_last = reloaded.find_last_position_for(&shared_dir, true).unwrap();
        assert_eq!(img_last.entry_name, "cover.png");
        assert!(!img_last.is_text);
        assert_eq!(txt_last.entry_name, "1화.txt");
        assert!(txt_last.is_text);
        assert_eq!(txt_last.text_byte_offset, 8192);
        assert_eq!(txt_last.text_row_offset, 7);
        assert_eq!(txt_last.text_char_offset, 315);
        assert_eq!(reloaded.bookmarks.len(), 2);
        assert!(reloaded.bookmarks.iter().any(|b| !b.is_text && b.entry_name == "cover.png"));
        assert!(reloaded.bookmarks.iter().any(|b| b.is_text
            && b.entry_name == "1화.txt"
            && b.text_row_offset == 7
            && b.text_char_offset == 315));

        // Legacy TOML without `is_text` / `text_byte_offset` / `text_row_offset` / `text_char_offset` / `entry_id`
        // must still deserialize cleanly with zero/None defaults
        let legacy_toml = r#"
[[last_positions]]
container_path = "/tmp/old.cbz"
container_kind = "Archive"
display_name = "old.cbz"
entry_name = "005.jpg"
page_index = 4
total_pages = 30
layout_mode = "Single"
saved_at_unix = 1000
"#;
        let legacy: BookmarkStore = toml::from_str(legacy_toml).unwrap();
        assert_eq!(legacy.last_positions.len(), 1);
        assert!(!legacy.last_positions[0].is_text);
        assert_eq!(legacy.last_positions[0].text_byte_offset, 0);
        assert_eq!(legacy.last_positions[0].text_row_offset, 0);
        assert_eq!(legacy.last_positions[0].text_char_offset, 0);
        assert_eq!(legacy.last_positions[0].entry_id, None);
        assert!(!legacy.last_positions[0].is_pdf);
        assert!(!legacy.last_positions[0].has_pdf_dest);

        // PDF bookmark round-trips destination coordinates independently from image & text entries
        let pdf_path = PathBuf::from("/tmp/korean_novel.pdf");
        store.record_last_position(BookmarkEntry {
            container_path: pdf_path.clone(),
            container_kind: ContainerKind::Folder,
            display_name: "korean_novel.pdf".to_string(),
            entry_name: "Page 12".to_string(),
            page_index: 11,
            total_pages: 80,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 5000,
            is_text: false,
            text_byte_offset: 0,
            text_row_offset: 0,
            text_char_offset: 0,
            entry_id: None,
            is_pdf: true,
            has_pdf_dest: true,
            pdf_dest_x_tenth: 725,
            pdf_dest_y_tenth: 6420,
        });
        store.save_to(&path).unwrap();
        let with_pdf = BookmarkStore::load_from(&path);
        let pdf_bm = with_pdf.find_last_pdf_position(&pdf_path).unwrap();
        assert!(pdf_bm.is_pdf);
        assert!(pdf_bm.has_pdf_dest);
        assert_eq!(pdf_bm.page_index, 11);
        assert_eq!(pdf_bm.pdf_dest_x_tenth, 725);
        assert_eq!(pdf_bm.pdf_dest_y_tenth, 6420);
        assert!(with_pdf.find_last_position_for(&pdf_path, false).is_none());
        assert!(with_pdf.find_last_position_for(&pdf_path, true).is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_zip_manual_bookmark_without_entry_id_is_preserved_when_new_bookmark_shares_page_index()
    {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hv_legacy_bm_preserve_{nanos}.toml"));

        // Legacy `bookmarks.toml` containing CP949-sorted `가.txt` at page_index 0 WITHOUT `entry_id`
        let legacy_toml = r#"
[[bookmarks]]
container_path = "/tmp/mixed_novel.zip"
container_kind = "Archive"
display_name = "mixed_novel.zip"
entry_name = "가.txt"
page_index = 0
total_pages = 2
layout_mode = "Single"
saved_at_unix = 1000
is_text = true
text_byte_offset = 0
text_row_offset = 4
text_char_offset = 160
"#;
        std::fs::write(&path, legacy_toml).unwrap();
        let mut store = BookmarkStore::load_from(&path);
        assert_eq!(store.bookmarks.len(), 1);
        assert_eq!(store.bookmarks[0].entry_id, None);

        // User switches ZIP filename encoding to CP437: another chapter (`똠.txt` -> `îc.txt`)
        // moves into page_index 0 and gets bookmarked with a stable `entry_id`.
        let cp437_other = BookmarkEntry {
            container_path: PathBuf::from("/tmp/mixed_novel.zip"),
            container_kind: ContainerKind::Archive,
            display_name: "mixed_novel.zip".to_string(),
            entry_name: "îc.txt".to_string(),
            page_index: 0,
            total_pages: 2,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 2000,
            is_text: true,
            text_byte_offset: 0,
            text_row_offset: 2,
            text_char_offset: 88,
            entry_id: Some("zip:1:deadbeef:cafebabe:4096".to_string()),
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        };
        store.add_manual_bookmark(cp437_other.clone());
        store.save_to(&path).unwrap();

        // Reloading TOML MUST keep BOTH bookmarks (legacy `가.txt` was NOT overwritten!)
        let mut reloaded = BookmarkStore::load_from(&path);
        assert_eq!(reloaded.bookmarks.len(), 2);
        assert!(
            reloaded
                .bookmarks
                .iter()
                .any(|b| b.entry_id.is_none() && b.entry_name == "가.txt")
        );
        assert!(
            reloaded
                .bookmarks
                .iter()
                .any(|b| b.entry_id.as_deref() == Some("zip:1:deadbeef:cafebabe:4096"))
        );

        // Re-bookmarking the SAME `entry_id` updates its position in place instead of duplicating
        let mut updated_same = cp437_other;
        updated_same.text_row_offset = 8;
        updated_same.text_char_offset = 320;
        updated_same.saved_at_unix = 3000;
        reloaded.add_manual_bookmark(updated_same);
        assert_eq!(reloaded.bookmarks.len(), 2);
        let updated = reloaded
            .bookmarks
            .iter()
            .find(|b| b.entry_id.as_deref() == Some("zip:1:deadbeef:cafebabe:4096"))
            .unwrap();
        assert_eq!(updated.text_row_offset, 8);
        assert_eq!(updated.text_char_offset, 320);

        // Adding an image bookmark for the same ZIP (same entry_id / page_index, is_text=false)
        // stays completely separate from text bookmarks
        reloaded.add_manual_bookmark(BookmarkEntry {
            container_path: PathBuf::from("/tmp/mixed_novel.zip"),
            container_kind: ContainerKind::Archive,
            display_name: "mixed_novel.zip".to_string(),
            entry_name: "가.png".to_string(),
            page_index: 0,
            total_pages: 2,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 3001,
            is_text: false,
            text_byte_offset: 0,
            text_row_offset: 0,
            text_char_offset: 0,
            entry_id: Some("zip:2:11112222:33334444:1024".to_string()),
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        });
        assert_eq!(reloaded.bookmarks.len(), 3);

        let _ = std::fs::remove_file(&path);
    }
}
