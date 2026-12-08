use crate::container::{DEFAULT_MAX_ENTRY_BYTES, ImageBytes, ImageContainer, VfsError, read_bounded};
use crate::supported::{is_supported_image, is_supported_text};
use hv_core::{ContainerKind, ImageEntry};
use std::fs::File;
use std::path::{Path, PathBuf};

/// Local directory container with natural-sorted image entries and safe bounded file reads.
#[derive(Debug, Clone)]
pub struct FolderContainer {
    root_dir: PathBuf,
    entries: Vec<ImageEntry>,
    max_entry_bytes: usize,
}

impl FolderContainer {
    /// Opens a folder directly or opens the parent folder of a target image file.
    /// Returns `(FolderContainer, initial_index)`.
    pub fn open_from_path(path: impl AsRef<Path>) -> Result<(Self, usize), VfsError> {
        Self::open_from_path_with_limit(path, DEFAULT_MAX_ENTRY_BYTES)
    }

    /// Opens a folder of natural-sorted text chapters (e.g. `1화.txt`, `2화.txt`, `10화.txt`),
    /// returning `(FolderContainer, initial_index)`.
    pub fn open_texts_from_path(path: impl AsRef<Path>) -> Result<(Self, usize), VfsError> {
        Self::open_filtered(path, DEFAULT_MAX_ENTRY_BYTES, is_supported_text)
    }

    /// Opens a folder with a custom maximum per-file read byte limit.
    pub fn open_from_path_with_limit(
        path: impl AsRef<Path>,
        max_entry_bytes: usize,
    ) -> Result<(Self, usize), VfsError> {
        Self::open_filtered(path, max_entry_bytes, is_supported_image)
    }

    fn open_filtered(
        path: impl AsRef<Path>,
        max_entry_bytes: usize,
        predicate: fn(&Path) -> bool,
    ) -> Result<(Self, usize), VfsError> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(VfsError::NotFound(path.display().to_string()));
        }

        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let (root_dir, target_file) = if canonical.is_dir() {
            (canonical, None)
        } else {
            let parent = canonical
                .parent()
                .ok_or_else(|| VfsError::NotFound(canonical.display().to_string()))?
                .to_path_buf();
            (parent, Some(canonical))
        };

        let mut entries = scan_directory_filtered(&root_dir, predicate)?;
        if entries.is_empty() {
            return Err(VfsError::EmptyContainer(root_dir.display().to_string()));
        }

        // Natural sort: 1화.txt < 2화.txt < 10화.txt and 1.jpg < 2.jpg < 10.jpg
        entries.sort_by(|a, b| alphanumeric_sort::compare_str(&a.name, &b.name));

        let initial_index = target_file
            .and_then(|target| {
                entries.iter().position(|e| {
                    e.path == target
                        || e.path.file_name() == target.file_name()
                })
            })
            .unwrap_or(0);

        Ok((
            Self {
                root_dir,
                entries,
                max_entry_bytes,
            },
            initial_index,
        ))
    }

    /// Removes an entry at `index` (e.g. after moving a file to Trash) and returns
    /// the new valid index if any entries remain.
    pub fn remove_entry(&mut self, index: usize) -> Option<usize> {
        if index >= self.entries.len() {
            return None;
        }
        self.entries.remove(index);
        if self.entries.is_empty() {
            None
        } else {
            Some(index.min(self.entries.len() - 1))
        }
    }
}

impl ImageContainer for FolderContainer {
    fn kind(&self) -> ContainerKind {
        ContainerKind::Folder
    }

    fn root_path(&self) -> &Path {
        &self.root_dir
    }

    fn display_name(&self) -> String {
        self.root_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.root_dir.display().to_string())
    }

    fn entries(&self) -> &[ImageEntry] {
        &self.entries
    }

    fn read_bytes(&self, index: usize) -> Result<ImageBytes, VfsError> {
        let entry = self
            .entries
            .get(index)
            .ok_or(VfsError::IndexOutOfBounds(index))?;

        let mut file = File::open(&entry.path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            return Ok(ImageBytes::Owned(Vec::new()));
        }

        // Safe bounded regular file read from the open file handle (avoids mmap UB/SIGBUS
        // if another process concurrently modifies or truncates the file).
        let buf = read_bounded(&mut file, self.max_entry_bytes, Some(len), &entry.name)?;
        Ok(ImageBytes::Owned(buf))
    }
}

fn scan_directory_filtered(
    dir: &Path,
    predicate: fn(&Path) -> bool,
) -> Result<Vec<ImageEntry>, VfsError> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let Ok(dir_entry) = item else { continue };
        let path = dir_entry.path();
        if !predicate(&path) {
            continue;
        }
        let Ok(metadata) = dir_entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        // Skip hidden dotfiles (like macOS ._AppleDouble metadata files)
        let name = dir_entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }

        entries.push(ImageEntry {
            name,
            path,
            file_size: metadata.len(),
            modified: metadata.modified().ok(),
        });
    }
    Ok(entries)
}

/// Quickly checks whether a directory contains at least one supported visible image.
pub(crate) fn directory_has_images(dir: &Path) -> bool {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return false;
    };
    for item in read_dir.flatten() {
        let name = item.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = item.path();
        if is_supported_image(&path) && item.metadata().is_ok_and(|m| m.is_file()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn natural_sorting_orders_numbers_correctly() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hv_vfs_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        for name in ["10.jpg", "2.jpg", "1.jpg", "20.png", ".hidden.jpg", "notes.txt"] {
            std::fs::write(dir.join(name), b"dummy").unwrap();
        }

        let (container, idx) = FolderContainer::open_from_path(dir.join("2.jpg")).unwrap();
        let names: Vec<&str> = container.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["1.jpg", "2.jpg", "10.jpg", "20.png"]);
        assert_eq!(idx, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_folder_read_enforces_size_limit_without_mmap() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hv_folder_limit_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(dir.join("1.png"), vec![1u8; 32]).unwrap();
        std::fs::write(dir.join("2.png"), vec![2u8; 2048]).unwrap();

        let (container, _) = FolderContainer::open_from_path_with_limit(&dir, 256).unwrap();
        assert_eq!(container.read_bytes(0).unwrap().as_ref(), &[1u8; 32]);
        assert!(matches!(
            container.read_bytes(1),
            Err(VfsError::LimitExceeded { .. })
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_folder_sorts_korean_web_novel_chapters_naturally() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hv_vfs_text_chapters_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        for name in ["10화.txt", "2화.txt", "1화.txt", "100화.txt", "표지.jpg", ".hidden.txt"] {
            std::fs::write(dir.join(name), b"chapter body").unwrap();
        }

        let (container, idx) = FolderContainer::open_texts_from_path(dir.join("2화.txt")).unwrap();
        let names: Vec<&str> = container.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["1화.txt", "2화.txt", "10화.txt", "100화.txt"]);
        assert_eq!(idx, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
