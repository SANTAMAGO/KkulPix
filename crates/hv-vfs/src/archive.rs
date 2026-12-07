use crate::container::{
    DEFAULT_MAX_COVER_BYTES, DEFAULT_MAX_ENTRY_BYTES, ImageBytes, ImageContainer, VfsError,
    read_bounded,
};
use crate::supported::is_archive_image_entry;
use hv_core::{ContainerKind, ImageEntry};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Maximum uncompressed bytes to buffer in RAM for solid/sequential archives (RAR, solid 7z).
pub const DEFAULT_MAX_SOLID_BUFFER_BYTES: usize = 384 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Rar,
    SevenZ,
    Tar,
}

impl ArchiveFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "zip" | "cbz" => Some(Self::Zip),
            "rar" | "cbr" => Some(Self::Rar),
            "7z" | "cb7" => Some(Self::SevenZ),
            "tar" | "cbt" => Some(Self::Tar),
            _ => None,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Rar => "RAR",
            Self::SevenZ => "7Z",
            Self::Tar => "TAR",
        }
    }
}

enum ArchiveBackend {
    Zip {
        archive: Mutex<zip::ZipArchive<File>>,
        zip_indices: Vec<usize>,
    },
    Rar {
        archive_path: PathBuf,
        inner_names: Vec<String>,
        /// Sequential stream buffer so solid/multi-page RAR archives don't re-decompress from page 1.
        buffered: Mutex<SolidBuffer>,
    },
    SevenZ {
        reader: Box<Mutex<sevenz_rust2::ArchiveReader<File>>>,
        inner_names: Vec<String>,
        is_solid: bool,
        buffered: Mutex<SolidBuffer>,
    },
    Tar {
        file: Mutex<File>,
        /// `(byte_offset, byte_size)` for O(1) seek reads.
        ranges: Vec<(u64, u64)>,
    },
}

#[derive(Default)]
struct SolidBuffer {
    map: HashMap<String, Vec<u8>>,
    total_bytes: usize,
}

impl SolidBuffer {
    fn insert_if_room(&mut self, key: String, data: Vec<u8>, max_solid_bytes: usize) {
        if self.total_bytes.saturating_add(data.len()) <= max_solid_bytes {
            self.total_bytes += data.len();
            self.map.insert(key, data);
        }
    }
}

/// Virtual container reading images directly from ZIP/CBZ, RAR/CBR, 7Z/CB7, or TAR archives
/// without extracting files to disk, enforcing strict per-entry and solid-cache byte limits.
pub struct ArchiveContainer {
    archive_path: PathBuf,
    entries: Vec<ImageEntry>,
    backend: ArchiveBackend,
    max_entry_bytes: usize,
    max_solid_bytes: usize,
}

impl ArchiveContainer {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, VfsError> {
        Self::open_with_limits(path, DEFAULT_MAX_ENTRY_BYTES, DEFAULT_MAX_SOLID_BUFFER_BYTES)
    }

    pub fn open_with_limits(
        path: impl AsRef<Path>,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(VfsError::NotFound(path.display().to_string()));
        }
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let format = ArchiveFormat::from_path(&canonical).ok_or_else(|| {
            VfsError::Archive(format!("Unsupported archive format: {}", canonical.display()))
        })?;

        match format {
            ArchiveFormat::Zip => Self::open_zip(canonical, max_entry_bytes, max_solid_bytes),
            ArchiveFormat::Rar => Self::open_rar(canonical, max_entry_bytes, max_solid_bytes),
            ArchiveFormat::SevenZ => Self::open_sevenz(canonical, max_entry_bytes, max_solid_bytes),
            ArchiveFormat::Tar => Self::open_tar(canonical, max_entry_bytes, max_solid_bytes),
        }
    }

    fn open_zip(
        path: PathBuf,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let file = File::open(&path)?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| VfsError::Archive(format!("ZIP open error: {e}")))?;

        let mut items: Vec<(String, usize, u64)> = Vec::new();
        for idx in 0..archive.len() {
            let Ok(entry) = archive.by_index_raw(idx) else {
                continue;
            };
            let name = entry
                .name()
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| String::from_utf8_lossy(entry.name_raw()).into_owned());
            if is_archive_image_entry(&name) {
                items.push((name, idx, entry.size()));
            }
        }

        if items.is_empty() {
            return Err(VfsError::EmptyContainer(path.display().to_string()));
        }

        items.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

        let mut entries = Vec::with_capacity(items.len());
        let mut zip_indices = Vec::with_capacity(items.len());
        for (name, zidx, size) in items {
            entries.push(ImageEntry {
                path: path.join(&name),
                name,
                file_size: size,
                modified: None,
            });
            zip_indices.push(zidx);
        }

        Ok(Self {
            archive_path: path,
            entries,
            backend: ArchiveBackend::Zip {
                archive: Mutex::new(archive),
                zip_indices,
            },
            max_entry_bytes,
            max_solid_bytes,
        })
    }

    fn open_rar(
        path: PathBuf,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let mut open_archive = unrar::Archive::new(&path)
            .open_for_listing()
            .map_err(|e| VfsError::Archive(format!("RAR open error: {e}")))?;

        let mut items: Vec<(String, u64)> = Vec::new();
        loop {
            match open_archive.read_header() {
                Ok(Some(header)) => {
                    let entry = header.entry();
                    let name = entry.filename.to_string_lossy().into_owned();
                    let size = entry.unpacked_size;
                    if !entry.is_directory() && is_archive_image_entry(&name) {
                        items.push((name, size));
                    }
                    open_archive = header
                        .skip()
                        .map_err(|e| VfsError::Archive(format!("RAR skip error: {e}")))?;
                }
                Ok(None) => break,
                Err(e) => return Err(VfsError::Archive(format!("RAR header error: {e}"))),
            }
        }

        if items.is_empty() {
            return Err(VfsError::EmptyContainer(path.display().to_string()));
        }

        items.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

        let mut entries = Vec::with_capacity(items.len());
        let mut inner_names = Vec::with_capacity(items.len());
        for (name, size) in items {
            entries.push(ImageEntry {
                path: path.join(&name),
                name: name.clone(),
                file_size: size,
                modified: None,
            });
            inner_names.push(name);
        }

        Ok(Self {
            archive_path: path.clone(),
            entries,
            backend: ArchiveBackend::Rar {
                archive_path: path,
                inner_names,
                buffered: Mutex::new(SolidBuffer::default()),
            },
            max_entry_bytes,
            max_solid_bytes,
        })
    }

    fn open_sevenz(
        path: PathBuf,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let reader = sevenz_rust2::ArchiveReader::open(&path, sevenz_rust2::Password::empty())
            .map_err(|e| VfsError::Archive(format!("7Z open error: {e}")))?;

        let is_solid = reader.archive().is_solid;
        let mut items: Vec<(String, u64)> = reader
            .archive()
            .files
            .iter()
            .filter(|f| !f.is_directory && is_archive_image_entry(&f.name))
            .map(|f| (f.name.clone(), f.size))
            .collect();

        if items.is_empty() {
            return Err(VfsError::EmptyContainer(path.display().to_string()));
        }

        items.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

        let mut entries = Vec::with_capacity(items.len());
        let mut inner_names = Vec::with_capacity(items.len());
        for (name, size) in items {
            entries.push(ImageEntry {
                path: path.join(&name),
                name: name.clone(),
                file_size: size,
                modified: None,
            });
            inner_names.push(name);
        }

        Ok(Self {
            archive_path: path,
            entries,
            backend: ArchiveBackend::SevenZ {
                reader: Box::new(Mutex::new(reader)),
                inner_names,
                is_solid,
                buffered: Mutex::new(SolidBuffer::default()),
            },
            max_entry_bytes,
            max_solid_bytes,
        })
    }

    fn open_tar(
        path: PathBuf,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let file = File::open(&path)?;
        let mut archive = tar::Archive::new(file);
        let mut items: Vec<(String, u64, u64)> = Vec::new();

        for entry_res in archive
            .entries()
            .map_err(|e| VfsError::Archive(format!("TAR read error: {e}")))?
        {
            let Ok(entry) = entry_res else { continue };
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let Ok(path_cow) = entry.path() else { continue };
            let name = path_cow.to_string_lossy().into_owned();
            if is_archive_image_entry(&name) {
                items.push((name, entry.raw_file_position(), entry.size()));
            }
        }

        if items.is_empty() {
            return Err(VfsError::EmptyContainer(path.display().to_string()));
        }

        items.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

        let mut entries = Vec::with_capacity(items.len());
        let mut ranges = Vec::with_capacity(items.len());
        for (name, offset, size) in items {
            entries.push(ImageEntry {
                path: path.join(&name),
                name,
                file_size: size,
                modified: None,
            });
            ranges.push((offset, size));
        }

        let seek_file = File::open(&path)?;
        Ok(Self {
            archive_path: path,
            entries,
            backend: ArchiveBackend::Tar {
                file: Mutex::new(seek_file),
                ranges,
            },
            max_entry_bytes,
            max_solid_bytes,
        })
    }
}

impl ImageContainer for ArchiveContainer {
    fn kind(&self) -> ContainerKind {
        ContainerKind::Archive
    }

    fn root_path(&self) -> &Path {
        &self.archive_path
    }

    fn display_name(&self) -> String {
        self.archive_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.archive_path.display().to_string())
    }

    fn entries(&self) -> &[ImageEntry] {
        &self.entries
    }

    fn read_bytes(&self, index: usize) -> Result<ImageBytes, VfsError> {
        if index >= self.entries.len() {
            return Err(VfsError::IndexOutOfBounds(index));
        }

        let max_entry = self.max_entry_bytes;
        let max_solid = self.max_solid_bytes;

        match &self.backend {
            ArchiveBackend::Zip {
                archive,
                zip_indices,
            } => {
                let zidx = zip_indices[index];
                let entry_label = &self.entries[index].name;
                let mut guard = archive
                    .lock()
                    .map_err(|_| VfsError::Archive("ZIP lock poisoned".to_string()))?;
                let mut file = guard
                    .by_index(zidx)
                    .map_err(|e| VfsError::Archive(format!("ZIP read error: {e}")))?;
                let hint = file.size();
                let buf = read_bounded(&mut file, max_entry, Some(hint), entry_label)?;
                Ok(ImageBytes::Owned(buf))
            }
            ArchiveBackend::Rar {
                archive_path,
                inner_names,
                buffered,
            } => {
                let target_name = &inner_names[index];
                if let Ok(guard) = buffered.lock()
                    && let Some(cached) = guard.map.get(target_name)
                {
                    if cached.len() > max_entry {
                        return Err(VfsError::LimitExceeded {
                            label: target_name.clone(),
                            limit: max_entry,
                        });
                    }
                    return Ok(ImageBytes::Owned(cached.clone()));
                }

                // Stream through RAR while checking declared unpacked_size BEFORE reading
                // and enforcing both per-entry and solid-buffer budgets.
                let mut open_archive = unrar::Archive::new(archive_path)
                    .open_for_processing()
                    .map_err(|e| VfsError::Archive(format!("RAR process error: {e}")))?;

                let mut found: Option<Vec<u8>> = None;
                let mut new_entries: Vec<(String, Vec<u8>)> = Vec::new();
                let mut batch_bytes = 0usize;

                loop {
                    match open_archive.read_header() {
                        Ok(Some(header)) => {
                            let name = header.entry().filename.to_string_lossy().into_owned();
                            let unpacked = header.entry().unpacked_size;
                            let is_target = name == *target_name;
                            let is_dir = header.entry().is_directory();
                            let is_img = !is_dir && is_archive_image_entry(&name);

                            if is_target && unpacked > max_entry as u64 {
                                return Err(VfsError::LimitExceeded {
                                    label: name,
                                    limit: max_entry,
                                });
                            }

                            let can_buffer = is_img
                                && unpacked <= max_entry as u64
                                && (batch_bytes as u64).saturating_add(unpacked) <= max_solid as u64;

                            if is_target || can_buffer {
                                let (data, next) = header
                                    .read()
                                    .map_err(|e| VfsError::Archive(format!("RAR read error: {e}")))?;
                                open_archive = next;
                                if data.len() > max_entry {
                                    if is_target {
                                        return Err(VfsError::LimitExceeded {
                                            label: name,
                                            limit: max_entry,
                                        });
                                    }
                                    continue;
                                }
                                if is_target {
                                    found = Some(data.clone());
                                }
                                if batch_bytes.saturating_add(data.len()) <= max_solid {
                                    batch_bytes += data.len();
                                    new_entries.push((name, data));
                                }
                                if is_target {
                                    break;
                                }
                            } else {
                                open_archive = header
                                    .skip()
                                    .map_err(|e| VfsError::Archive(format!("RAR skip error: {e}")))?;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return Err(VfsError::Archive(format!("RAR stream error: {e}"))),
                    }
                }

                if let Ok(mut guard) = buffered.lock() {
                    for (k, v) in new_entries {
                        guard.insert_if_room(k, v, max_solid);
                    }
                }

                found
                    .map(ImageBytes::Owned)
                    .ok_or_else(|| VfsError::Archive(format!("Entry not found in RAR: {target_name}")))
            }
            ArchiveBackend::SevenZ {
                reader,
                inner_names,
                is_solid,
                buffered,
            } => {
                let target_name = &inner_names[index];
                if let Ok(guard) = buffered.lock()
                    && let Some(cached) = guard.map.get(target_name)
                {
                    if cached.len() > max_entry {
                        return Err(VfsError::LimitExceeded {
                            label: target_name.clone(),
                            limit: max_entry,
                        });
                    }
                    return Ok(ImageBytes::Owned(cached.clone()));
                }

                let mut guard = reader
                    .lock()
                    .map_err(|_| VfsError::Archive("7Z lock poisoned".to_string()))?;

                // Check declared uncompressed size before decompressing.
                if let Some(meta) = guard.archive().files.iter().find(|f| f.name == *target_name)
                    && meta.size > max_entry as u64
                {
                    return Err(VfsError::LimitExceeded {
                        label: target_name.clone(),
                        limit: max_entry,
                    });
                }

                // Stream entries through `read_bounded` so decompression aborts immediately
                // if actual decompressed size exceeds `max_entry`.
                let mut found: Option<Vec<u8>> = None;
                let mut limit_err: Option<VfsError> = None;
                let mut collected: Vec<(String, Vec<u8>)> = Vec::new();
                let mut batch_bytes = 0usize;
                let buffer_siblings = *is_solid;

                let iter_res = guard.for_each_entries(|entry, r| {
                    if entry.is_directory {
                        return Ok(true);
                    }
                    let is_target = entry.name == *target_name;
                    let is_img = is_archive_image_entry(&entry.name);
                    let can_buffer = buffer_siblings
                        && is_img
                        && entry.size <= max_entry as u64
                        && (batch_bytes as u64).saturating_add(entry.size) <= max_solid as u64;

                    if is_target || can_buffer {
                        match read_bounded(r, max_entry, Some(entry.size), &entry.name) {
                            Ok(data) => {
                                if is_target {
                                    found = Some(data.clone());
                                }
                                if buffer_siblings
                                    && batch_bytes.saturating_add(data.len()) <= max_solid
                                {
                                    batch_bytes += data.len();
                                    collected.push((entry.name.clone(), data));
                                }
                                if is_target && !buffer_siblings {
                                    return Ok(false);
                                }
                            }
                            Err(err) => {
                                if is_target {
                                    limit_err = Some(err);
                                    return Ok(false);
                                }
                            }
                        }
                    }
                    Ok(true)
                });

                if let Some(err) = limit_err {
                    return Err(err);
                }
                iter_res.map_err(|e| VfsError::Archive(format!("7Z read error: {e}")))?;

                if buffer_siblings && let Ok(mut bguard) = buffered.lock() {
                    for (k, v) in collected {
                        bguard.insert_if_room(k, v, max_solid);
                    }
                }

                found
                    .map(ImageBytes::Owned)
                    .ok_or_else(|| VfsError::Archive(format!("Entry not found in 7Z: {target_name}")))
            }
            ArchiveBackend::Tar { file, ranges } => {
                let (offset, size) = ranges[index];
                let entry_label = &self.entries[index].name;
                if size > max_entry as u64 {
                    return Err(VfsError::LimitExceeded {
                        label: entry_label.clone(),
                        limit: max_entry,
                    });
                }
                let mut guard = file
                    .lock()
                    .map_err(|_| VfsError::Archive("TAR lock poisoned".to_string()))?;
                guard.seek(SeekFrom::Start(offset))?;
                let mut limited = std::io::Read::take(&mut *guard, size);
                let buf = read_bounded(&mut limited, max_entry, Some(size), entry_label)?;
                Ok(ImageBytes::Owned(buf))
            }
        }
    }
}

/// Fast first-image cover probe for ZIP archives (used for File Manager thumbnail previews),
/// enforcing `DEFAULT_MAX_COVER_BYTES` during decompression.
pub fn read_zip_first_image_bytes(path: &Path) -> Option<Vec<u8>> {
    read_zip_first_image_bytes_with_limit(path, DEFAULT_MAX_COVER_BYTES)
        .ok()
        .flatten()
}

/// First-image cover probe for ZIP archives with an explicit maximum decompressed byte limit.
pub fn read_zip_first_image_bytes_with_limit(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, VfsError> {
    if ArchiveFormat::from_path(path) != Some(ArchiveFormat::Zip) {
        return Ok(None);
    }
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| VfsError::Archive(format!("ZIP cover open error: {e}")))?;
    let mut best: Option<(String, usize)> = None;
    for idx in 0..archive.len() {
        let Ok(raw) = archive.by_index_raw(idx) else {
            continue;
        };
        let name = raw
            .name()
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(raw.name_raw()).into_owned());
        if is_archive_image_entry(&name) {
            let replace = match &best {
                None => true,
                Some((prev_name, _)) => {
                    alphanumeric_sort::compare_str(&name, prev_name) == std::cmp::Ordering::Less
                }
            };
            if replace {
                best = Some((name, idx));
            }
        }
    }
    let Some((name, idx)) = best else {
        return Ok(None);
    };
    let mut entry = archive
        .by_index(idx)
        .map_err(|e| VfsError::Archive(format!("ZIP cover read error: {e}")))?;
    let hint = entry.size();
    let buf = read_bounded(&mut entry, max_bytes, Some(hint), &name)?;
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn opens_zip_and_reads_images_in_natural_order() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("hv_zip_test_{nanos}.cbz"));

        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();

            zw.start_file("10.jpg", opts).unwrap();
            zw.write_all(b"img10").unwrap();
            zw.start_file("2.jpg", opts).unwrap();
            zw.write_all(b"img2").unwrap();
            zw.start_file("1.png", opts).unwrap();
            zw.write_all(b"img1").unwrap();
            zw.start_file("__MACOSX/._1.png", opts).unwrap();
            zw.write_all(b"junk").unwrap();
            zw.start_file("notes.txt", opts).unwrap();
            zw.write_all(b"ignore").unwrap();
            zw.finish().unwrap();
        }

        let container = ArchiveContainer::open(&zip_path).unwrap();
        let names: Vec<&str> = container.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["1.png", "2.jpg", "10.jpg"]);
        assert_eq!(container.read_bytes(0).unwrap().as_ref(), b"img1");
        assert_eq!(container.read_bytes(1).unwrap().as_ref(), b"img2");
        assert_eq!(container.read_bytes(2).unwrap().as_ref(), b"img10");

        let _ = std::fs::remove_file(&zip_path);
    }

    #[test]
    fn enforces_decompression_budget_on_zip_entries_and_cover_thumbnails() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("hv_zip_limit_test_{nanos}.cbz"));

        let small_payload = vec![0x42u8; 64];
        let large_payload = vec![0x99u8; 4096];
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            zw.start_file("1.png", opts).unwrap();
            zw.write_all(&large_payload).unwrap();
            zw.start_file("2.png", opts).unwrap();
            zw.write_all(&small_payload).unwrap();
            zw.finish().unwrap();
        }

        let limited = ArchiveContainer::open_with_limits(&zip_path, 512, 1024).unwrap();
        // Entry 0 (4096 bytes) exceeds 512-byte budget -> LimitExceeded
        assert!(matches!(
            limited.read_bytes(0),
            Err(VfsError::LimitExceeded { .. })
        ));
        // Entry 1 (64 bytes) is within budget -> succeeds even after previous error
        assert_eq!(limited.read_bytes(1).unwrap().as_ref(), small_payload.as_slice());

        // Cover thumbnail probe also enforces the byte budget
        assert!(matches!(
            read_zip_first_image_bytes_with_limit(&zip_path, 512),
            Err(VfsError::LimitExceeded { .. })
        ));
        let cover_ok = read_zip_first_image_bytes_with_limit(&zip_path, 8192)
            .unwrap()
            .unwrap();
        assert_eq!(cover_ok, large_payload);

        let _ = std::fs::remove_file(&zip_path);
    }
}
