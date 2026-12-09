use crate::container::VfsError;
use crate::supported::{
    is_supported_archive, is_supported_image, is_supported_pdf, is_supported_text,
};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserEntryKind {
    Directory,
    Archive,
    Image,
    Text,
    Pdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserSort {
    #[default]
    NameAsc,
    NameDesc,
    ModifiedDesc,
    SizeDesc,
}

impl BrowserSort {
    pub fn label(self) -> &'static str {
        match self {
            Self::NameAsc => "Name (A→Z)",
            Self::NameDesc => "Name (Z→A)",
            Self::ModifiedDesc => "Newest",
            Self::SizeDesc => "Largest",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BrowserEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: BrowserEntryKind,
    pub file_size: u64,
    pub modified: Option<SystemTime>,
}

/// Lists subdirectories and supported image files in `dir` for the built-in File Manager.
/// Directories are always placed before images; both sections are sorted according to `sort`.
pub fn list_directory(
    dir: &Path,
    show_hidden: bool,
    sort: BrowserSort,
) -> Result<Vec<BrowserEntry>, VfsError> {
    if !dir.exists() {
        return Err(VfsError::NotFound(dir.display().to_string()));
    }

    let mut dirs = Vec::new();
    let mut archives = Vec::new();
    let mut images = Vec::new();
    let mut texts = Vec::new();
    let mut pdfs = Vec::new();

    for item in std::fs::read_dir(dir)? {
        let Ok(dir_entry) = item else { continue };
        let name = dir_entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = dir_entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };

        if meta.is_dir() {
            dirs.push(BrowserEntry {
                name,
                path,
                kind: BrowserEntryKind::Directory,
                file_size: 0,
                modified: meta.modified().ok(),
            });
        } else if meta.is_file() && is_supported_archive(&path) {
            archives.push(BrowserEntry {
                name,
                path,
                kind: BrowserEntryKind::Archive,
                file_size: meta.len(),
                modified: meta.modified().ok(),
            });
        } else if meta.is_file() && is_supported_image(&path) {
            images.push(BrowserEntry {
                name,
                path,
                kind: BrowserEntryKind::Image,
                file_size: meta.len(),
                modified: meta.modified().ok(),
            });
        } else if meta.is_file() && is_supported_text(&path) {
            texts.push(BrowserEntry {
                name,
                path,
                kind: BrowserEntryKind::Text,
                file_size: meta.len(),
                modified: meta.modified().ok(),
            });
        } else if meta.is_file() && is_supported_pdf(&path) {
            pdfs.push(BrowserEntry {
                name,
                path,
                kind: BrowserEntryKind::Pdf,
                file_size: meta.len(),
                modified: meta.modified().ok(),
            });
        }
    }

    sort_entries(&mut dirs, sort);
    sort_entries(&mut archives, sort);
    sort_entries(&mut images, sort);
    sort_entries(&mut texts, sort);
    sort_entries(&mut pdfs, sort);

    dirs.extend(archives);
    dirs.extend(images);
    dirs.extend(texts);
    dirs.extend(pdfs);
    Ok(dirs)
}

fn sort_entries(entries: &mut [BrowserEntry], sort: BrowserSort) {
    match sort {
        BrowserSort::NameAsc => {
            entries.sort_by(|a, b| alphanumeric_sort::compare_str(&a.name, &b.name));
        }
        BrowserSort::NameDesc => {
            entries.sort_by(|a, b| alphanumeric_sort::compare_str(&b.name, &a.name));
        }
        BrowserSort::ModifiedDesc => {
            entries.sort_by(|a, b| {
                b.modified
                    .cmp(&a.modified)
                    .then_with(|| alphanumeric_sort::compare_str(&a.name, &b.name))
            });
        }
        BrowserSort::SizeDesc => {
            entries.sort_by(|a, b| {
                b.file_size
                    .cmp(&a.file_size)
                    .then_with(|| alphanumeric_sort::compare_str(&a.name, &b.name))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn lists_directories_before_images_in_natural_order() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hv_browser_test_{nanos}"));
        std::fs::create_dir_all(dir.join("sub_10")).unwrap();
        std::fs::create_dir_all(dir.join("sub_2")).unwrap();
        std::fs::write(dir.join("10.jpg"), b"123456").unwrap();
        std::fs::write(dir.join("2.png"), b"12").unwrap();
        std::fs::write(dir.join("10화.txt"), b"chapter 10").unwrap();
        std::fs::write(dir.join("2화.txt"), b"chapter 2").unwrap();
        std::fs::write(dir.join("1화.txt"), b"chapter 1").unwrap();
        std::fs::write(dir.join("guide.PDF"), b"%PDF-1.4").unwrap();
        std::fs::write(dir.join("unknown.bin"), b"ignored").unwrap();

        let entries = list_directory(&dir, false, BrowserSort::NameAsc).unwrap();
        let summary: Vec<(&str, BrowserEntryKind)> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect();

        assert_eq!(
            summary,
            vec![
                ("sub_2", BrowserEntryKind::Directory),
                ("sub_10", BrowserEntryKind::Directory),
                ("2.png", BrowserEntryKind::Image),
                ("10.jpg", BrowserEntryKind::Image),
                ("1화.txt", BrowserEntryKind::Text),
                ("2화.txt", BrowserEntryKind::Text),
                ("10화.txt", BrowserEntryKind::Text),
                ("guide.PDF", BrowserEntryKind::Pdf),
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
