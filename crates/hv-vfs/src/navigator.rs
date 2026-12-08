use crate::archive::ArchiveContainer;
use crate::container::ImageContainer;
use crate::folder::{FolderContainer, directory_has_images};
use crate::supported::is_supported_archive;
use hv_core::ArchiveFilenameEncoding;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerDirection {
    Previous,
    Next,
}

/// Finds the previous or next sibling container (directory with images OR supported archive)
/// in natural sort order within the same parent directory. Powers Honeyview's `[` and `]` keys.
pub fn find_adjacent_container(
    current_root: &Path,
    direction: ContainerDirection,
) -> Option<Arc<dyn ImageContainer>> {
    find_adjacent_container_with_encoding(current_root, direction, ArchiveFilenameEncoding::Auto)
}

/// Same as `find_adjacent_container`, using the specified legacy ZIP filename encoding override.
pub fn find_adjacent_container_with_encoding(
    current_root: &Path,
    direction: ContainerDirection,
    filename_encoding: ArchiveFilenameEncoding,
) -> Option<Arc<dyn ImageContainer>> {
    let canonical =
        std::fs::canonicalize(current_root).unwrap_or_else(|_| current_root.to_path_buf());
    let parent = canonical.parent()?;

    let mut siblings: Vec<(String, PathBuf, bool)> = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if meta.is_dir() {
                let canon = std::fs::canonicalize(&path).unwrap_or(path);
                Some((name, canon, true))
            } else if meta.is_file() && is_supported_archive(&path) {
                let canon = std::fs::canonicalize(&path).unwrap_or(path);
                Some((name, canon, false))
            } else {
                None
            }
        })
        .collect();

    siblings.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

    let current_pos = siblings.iter().position(|(_, p, _)| p == &canonical)?;

    let try_open = |candidate: &Path, is_dir: bool| -> Option<Arc<dyn ImageContainer>> {
        if is_dir {
            if directory_has_images(candidate)
                && let Ok((folder, _)) = FolderContainer::open_from_path(candidate)
            {
                return Some(Arc::new(folder));
            }
        } else if let Ok(archive) =
            ArchiveContainer::open_with_filename_encoding(candidate, filename_encoding)
        {
            return Some(Arc::new(archive));
        }
        None
    };

    match direction {
        ContainerDirection::Next => {
            for (_, candidate, is_dir) in siblings.iter().skip(current_pos + 1) {
                if let Some(c) = try_open(candidate, *is_dir) {
                    return Some(c);
                }
            }
        }
        ContainerDirection::Previous => {
            for (_, candidate, is_dir) in siblings[..current_pos].iter().rev() {
                if let Some(c) = try_open(candidate, *is_dir) {
                    return Some(c);
                }
            }
        }
    }

    None
}

/// Finds the previous or next sibling directory (in natural sort order)
/// that contains at least one supported image. Powers Honeyview's `[` and `]` keys.
pub fn find_adjacent_folder(
    current_dir: &Path,
    direction: ContainerDirection,
) -> Option<FolderContainer> {
    let canonical = std::fs::canonicalize(current_dir).unwrap_or_else(|_| current_dir.to_path_buf());
    let parent = canonical.parent()?;

    let mut siblings: Vec<(String, PathBuf)> = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = entry.path();
            if entry.metadata().ok()?.is_dir() {
                let canon = std::fs::canonicalize(&path).unwrap_or(path);
                Some((name, canon))
            } else {
                None
            }
        })
        .collect();

    siblings.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

    let current_pos = siblings.iter().position(|(_, p)| p == &canonical)?;

    match direction {
        ContainerDirection::Next => {
            for (_, candidate) in siblings.iter().skip(current_pos + 1) {
                if directory_has_images(candidate)
                    && let Ok((container, _)) = FolderContainer::open_from_path(candidate)
                {
                    return Some(container);
                }
            }
        }
        ContainerDirection::Previous => {
            for (_, candidate) in siblings[..current_pos].iter().rev() {
                if directory_has_images(candidate)
                    && let Ok((container, _)) = FolderContainer::open_from_path(candidate)
                {
                    return Some(container);
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ImageContainer;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn adjacent_folder_skips_empty_folders_in_natural_order() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hv_nav_test_{nanos}"));
        let ch1 = root.join("ch1");
        let ch2_empty = root.join("ch2");
        let ch10 = root.join("ch10");

        std::fs::create_dir_all(&ch1).unwrap();
        std::fs::create_dir_all(&ch2_empty).unwrap();
        std::fs::create_dir_all(&ch10).unwrap();

        std::fs::write(ch1.join("a.jpg"), b"x").unwrap();
        std::fs::write(ch10.join("b.jpg"), b"x").unwrap();

        let next = find_adjacent_folder(&ch1, ContainerDirection::Next).unwrap();
        assert_eq!(next.display_name(), "ch10");

        let prev = find_adjacent_folder(&ch10, ContainerDirection::Previous).unwrap();
        assert_eq!(prev.display_name(), "ch1");

        assert!(find_adjacent_folder(&ch1, ContainerDirection::Previous).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
