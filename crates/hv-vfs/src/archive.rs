use crate::container::{
    DEFAULT_MAX_COVER_BYTES, DEFAULT_MAX_ENTRY_BYTES, ImageBytes, ImageContainer, VfsError,
    read_bounded,
};
use crate::supported::{is_archive_image_entry, is_archive_text_entry};
use hv_core::{ArchiveFilenameEncoding, ContainerKind, ImageEntry};
use hv_text::{DetectedEncoding, decode_bytes};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Maximum uncompressed bytes to buffer in RAM for solid/sequential archives (RAR, solid 7z).
pub const DEFAULT_MAX_SOLID_BUFFER_BYTES: usize = 384 * 1024 * 1024;
/// Default finite internal memory limit (in KiB) for `sevenz-rust2` header & block decoders (256 MiB).
pub const DEFAULT_MAX_7Z_MEMORY_LIMIT_KB: usize = 256 * 1024;
/// Maximum number of entries scanned per archive to guard against entry-count bombs.
pub const MAX_ARCHIVE_ENTRIES: usize = 100_000;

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
        /// Stable per-entry identity (`zip:<idx>:<name_crc>:<body_crc>:<size>`) surviving encoding re-sorts.
        stable_ids: Vec<String>,
        /// Deduplicated names for each entry decoded under `Auto`, `CP949`, and `CP437` so legacy
        /// bookmarks lacking `entry_id` can unambiguously resolve their original ZIP entry.
        alt_names: Vec<Vec<String>>,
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
        #[cfg(test)]
        last_visited: std::sync::atomic::AtomicUsize,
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
        let prev_len = self.map.get(&key).map(|v| v.len()).unwrap_or(0);
        let projected = self
            .total_bytes
            .saturating_sub(prev_len)
            .saturating_add(data.len());
        if projected <= max_solid_bytes {
            self.total_bytes = projected;
            self.map.insert(key, data);
        }
    }
}

/// Entry filter mode for `ArchiveContainer`: image archives vs text/web-novel archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveContentKind {
    Images,
    Texts,
}

impl ArchiveContentKind {
    #[inline]
    pub fn matches(self, entry_name: &str) -> bool {
        match self {
            Self::Images => is_archive_image_entry(entry_name),
            Self::Texts => is_archive_text_entry(entry_name),
        }
    }
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Extracts a verified UTF-8 filename from Info-ZIP Unicode Path Extra Field (`0x7075`) if present.
fn extract_zip_unicode_path_extra(extra: &[u8], name_raw: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
        let data_size = u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]) as usize;
        let data_start = pos + 4;
        let data_end = data_start.checked_add(data_size)?;
        if data_end > extra.len() {
            break;
        }
        if header_id == 0x7075 && data_size >= 5 && extra[data_start] == 1 {
            let expected_crc = u32::from_le_bytes([
                extra[data_start + 1],
                extra[data_start + 2],
                extra[data_start + 3],
                extra[data_start + 4],
            ]);
            if expected_crc == crc32_ieee(name_raw)
                && let Ok(s) = std::str::from_utf8(&extra[data_start + 5..data_end])
                && !s.is_empty()
            {
                return Some(s.to_owned());
            }
        }
        pos = data_end;
    }
    None
}

/// Decodes a legacy non-UTF-8 ZIP filename as CP949 ONLY when the raw bytes strictly form valid
/// CP949/EUC-KR Korean sequences, preserving genuine CP437 European names (e.g. `café.txt`, `über.txt`).
fn try_decode_cp949_filename(raw: &[u8]) -> Option<String> {
    let mut i = 0usize;
    let mut euckr_pairs = 0usize;
    let mut cp949_high_trail_pairs = 0usize;
    let mut cp949_ascii_trail_pairs = 0usize;

    while i < raw.len() {
        let b = raw[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        if i + 1 >= raw.len() {
            // Stray trailing high byte -> not valid CP949
            return None;
        }
        let next = raw[i + 1];
        if (0xA1..=0xFE).contains(&b) && (0xA1..=0xFE).contains(&next) {
            euckr_pairs += 1;
            i += 2;
        } else if (0x81..=0xA0).contains(&b) && matches!(next, 0x81..=0xFE)
            || (0xA1..=0xC6).contains(&b) && matches!(next, 0x81..=0xA0)
        {
            cp949_high_trail_pairs += 1;
            i += 2;
        } else if (0x81..=0xC6).contains(&b) && matches!(next, 0x41..=0x5A | 0x61..=0x7A) {
            cp949_ascii_trail_pairs += 1;
            i += 2;
        } else {
            return None;
        }
    }

    let total_pairs = euckr_pairs + cp949_high_trail_pairs + cp949_ascii_trail_pairs;
    if total_pairs == 0 {
        return None;
    }
    // Avoid misclassifying single-byte CP437 accented Latin words like `über.txt` (`0x81 'b'`)
    // as a lone obscure CP949 ASCII-trail UHC syllable.
    if euckr_pairs == 0 && cp949_high_trail_pairs == 0 && cp949_ascii_trail_pairs < 2 {
        return None;
    }

    let decoded = decode_bytes(raw, DetectedEncoding::Cp949);
    if decoded.contains('\u{FFFD}') {
        return None;
    }
    let has_cjk_or_hangul = decoded.chars().any(|c| {
        matches!(
            c,
            '\u{AC00}'..='\u{D7A3}' | '\u{3131}'..='\u{318E}' | '\u{4E00}'..='\u{9FFF}'
        )
    });
    has_cjk_or_hangul.then_some(decoded)
}

/// Resolves a ZIP entry filename with explicit precedence:
/// 1. Verified Info-ZIP Unicode Path Extra Field (`0x7075`) — always highest priority
/// 2. Pure ASCII or valid UTF-8 in `name_raw()` — always preserved
/// 3. Legacy non-UTF-8 bytes in `name_raw()` decoded per `filename_encoding`:
///    - `Auto`: validated CP949/EUC-KR Korean bytes, falling back to CP437
///    - `Cp949`: force CP949 decoding (for edge-case short Korean names like `똠.txt`)
///    - `Cp437`: force CP437 decoding (for edge-case European names like `créé.txt`)
fn resolve_zip_entry_name_from_parts(
    name_raw: &[u8],
    extra_data: Option<&[u8]>,
    cp437_fallback: Option<String>,
    filename_encoding: ArchiveFilenameEncoding,
) -> String {
    if let Some(extra) = extra_data
        && let Some(unicode_name) = extract_zip_unicode_path_extra(extra, name_raw)
    {
        return unicode_name;
    }
    if let Ok(utf8) = std::str::from_utf8(name_raw) {
        return utf8.to_owned();
    }
    match filename_encoding {
        ArchiveFilenameEncoding::Auto => {
            if let Some(cp949_name) = try_decode_cp949_filename(name_raw) {
                return cp949_name;
            }
            cp437_fallback.unwrap_or_else(|| String::from_utf8_lossy(name_raw).into_owned())
        }
        ArchiveFilenameEncoding::Cp949 => decode_bytes(name_raw, DetectedEncoding::Cp949),
        ArchiveFilenameEncoding::Cp437 => {
            cp437_fallback.unwrap_or_else(|| String::from_utf8_lossy(name_raw).into_owned())
        }
    }
}

/// Decodes a ZIP entry's display filename while preserving the raw ZIP index for extraction.
fn decode_zip_entry_name(
    entry: &zip::read::ZipFile<'_, File>,
    filename_encoding: ArchiveFilenameEncoding,
) -> String {
    let extra = entry.extra_data();
    let fallback = entry.name().ok().map(|c| c.into_owned());
    resolve_zip_entry_name_from_parts(
        entry.name_raw(),
        extra.as_deref(),
        fallback,
        filename_encoding,
    )
}

/// Virtual container reading images or text chapters directly from ZIP/CBZ, RAR/CBR, 7Z/CB7, or TAR
/// archives without extracting files to disk, enforcing strict per-entry, streaming, and decoder memory limits.
pub struct ArchiveContainer {
    archive_path: PathBuf,
    entries: Vec<ImageEntry>,
    backend: ArchiveBackend,
    content_kind: ArchiveContentKind,
    max_entry_bytes: usize,
    max_solid_bytes: usize,
}

impl ArchiveContainer {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, VfsError> {
        Self::open_with_filename_encoding(path, ArchiveFilenameEncoding::Auto)
    }

    pub fn open_with_filename_encoding(
        path: impl AsRef<Path>,
        filename_encoding: ArchiveFilenameEncoding,
    ) -> Result<Self, VfsError> {
        Self::open_kind_with_full_limits_and_encoding(
            path,
            ArchiveContentKind::Images,
            DEFAULT_MAX_ENTRY_BYTES,
            DEFAULT_MAX_SOLID_BUFFER_BYTES,
            DEFAULT_MAX_7Z_MEMORY_LIMIT_KB,
            filename_encoding,
        )
    }

    /// Opens an archive in Text Viewer mode, indexing natural-sorted text entries (e.g. `1화.txt`, `2화.txt`, `10화.txt`).
    pub fn open_texts(path: impl AsRef<Path>) -> Result<Self, VfsError> {
        Self::open_texts_with_filename_encoding(path, ArchiveFilenameEncoding::Auto)
    }

    /// Opens an archive in Text Viewer mode with an explicit legacy ZIP filename encoding mode.
    pub fn open_texts_with_filename_encoding(
        path: impl AsRef<Path>,
        filename_encoding: ArchiveFilenameEncoding,
    ) -> Result<Self, VfsError> {
        Self::open_kind_with_full_limits_and_encoding(
            path,
            ArchiveContentKind::Texts,
            DEFAULT_MAX_ENTRY_BYTES,
            DEFAULT_MAX_SOLID_BUFFER_BYTES,
            DEFAULT_MAX_7Z_MEMORY_LIMIT_KB,
            filename_encoding,
        )
    }

    pub fn open_with_limits(
        path: impl AsRef<Path>,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        Self::open_with_full_limits(
            path,
            max_entry_bytes,
            max_solid_bytes,
            DEFAULT_MAX_7Z_MEMORY_LIMIT_KB,
        )
    }

    pub fn open_with_full_limits(
        path: impl AsRef<Path>,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
        max_7z_mem_limit_kb: usize,
    ) -> Result<Self, VfsError> {
        Self::open_kind_with_full_limits(
            path,
            ArchiveContentKind::Images,
            max_entry_bytes,
            max_solid_bytes,
            max_7z_mem_limit_kb,
        )
    }

    pub fn open_kind_with_full_limits(
        path: impl AsRef<Path>,
        content_kind: ArchiveContentKind,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
        max_7z_mem_limit_kb: usize,
    ) -> Result<Self, VfsError> {
        Self::open_kind_with_full_limits_and_encoding(
            path,
            content_kind,
            max_entry_bytes,
            max_solid_bytes,
            max_7z_mem_limit_kb,
            ArchiveFilenameEncoding::Auto,
        )
    }

    pub fn open_kind_with_full_limits_and_encoding(
        path: impl AsRef<Path>,
        content_kind: ArchiveContentKind,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
        max_7z_mem_limit_kb: usize,
        filename_encoding: ArchiveFilenameEncoding,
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
            ArchiveFormat::Zip => Self::open_zip(
                canonical,
                content_kind,
                max_entry_bytes,
                max_solid_bytes,
                filename_encoding,
            ),
            ArchiveFormat::Rar => {
                Self::open_rar(canonical, content_kind, max_entry_bytes, max_solid_bytes)
            }
            ArchiveFormat::SevenZ => Self::open_sevenz(
                canonical,
                content_kind,
                max_entry_bytes,
                max_solid_bytes,
                max_7z_mem_limit_kb,
            ),
            ArchiveFormat::Tar => {
                Self::open_tar(canonical, content_kind, max_entry_bytes, max_solid_bytes)
            }
        }
    }

    fn open_zip(
        path: PathBuf,
        content_kind: ArchiveContentKind,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
        filename_encoding: ArchiveFilenameEncoding,
    ) -> Result<Self, VfsError> {
        let file = File::open(&path)?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| VfsError::Archive(format!("ZIP open error: {e}")))?;

        let scan_count = archive.len().min(MAX_ARCHIVE_ENTRIES);
        let mut items: Vec<(String, usize, u64, String, Vec<String>)> = Vec::new();
        for idx in 0..scan_count {
            let Ok(entry) = archive.by_index_raw(idx) else {
                continue;
            };
            let extra = entry.extra_data();
            let fallback = entry.name().ok().map(|c| c.into_owned());
            let name_raw = entry.name_raw();
            let name = resolve_zip_entry_name_from_parts(
                name_raw,
                extra.as_deref(),
                fallback.clone(),
                filename_encoding,
            );
            if content_kind.matches(&name) {
                let name_crc = crc32_ieee(name_raw);
                let body_crc = entry.crc32();
                let size = entry.size();
                let stable_id = format!("zip:{idx}:{name_crc:08x}:{body_crc:08x}:{size}");
                let mut alts = Vec::with_capacity(3);
                for enc in [
                    ArchiveFilenameEncoding::Auto,
                    ArchiveFilenameEncoding::Cp949,
                    ArchiveFilenameEncoding::Cp437,
                ] {
                    let cand = resolve_zip_entry_name_from_parts(
                        name_raw,
                        extra.as_deref(),
                        fallback.clone(),
                        enc,
                    );
                    if !alts.contains(&cand) {
                        alts.push(cand);
                    }
                }
                items.push((name, idx, size, stable_id, alts));
            }
        }

        if items.is_empty() {
            return Err(VfsError::EmptyContainer(path.display().to_string()));
        }

        items.sort_by(|a, b| alphanumeric_sort::compare_str(&a.0, &b.0));

        let mut entries = Vec::with_capacity(items.len());
        let mut zip_indices = Vec::with_capacity(items.len());
        let mut stable_ids = Vec::with_capacity(items.len());
        let mut alt_names = Vec::with_capacity(items.len());
        for (name, zidx, size, stable_id, alts) in items {
            entries.push(ImageEntry {
                path: path.join(&name),
                name,
                file_size: size,
                modified: None,
            });
            zip_indices.push(zidx);
            stable_ids.push(stable_id);
            alt_names.push(alts);
        }

        Ok(Self {
            archive_path: path,
            entries,
            backend: ArchiveBackend::Zip {
                archive: Mutex::new(archive),
                zip_indices,
                stable_ids,
                alt_names,
            },
            content_kind,
            max_entry_bytes,
            max_solid_bytes,
        })
    }

    fn open_rar(
        path: PathBuf,
        content_kind: ArchiveContentKind,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let mut open_archive = unrar::Archive::new(&path)
            .open_for_listing()
            .map_err(|e| VfsError::Archive(format!("RAR open error: {e}")))?;

        let mut items: Vec<(String, u64)> = Vec::new();
        let mut scanned = 0usize;
        loop {
            if scanned >= MAX_ARCHIVE_ENTRIES {
                break;
            }
            match open_archive.read_header() {
                Ok(Some(header)) => {
                    scanned += 1;
                    let entry = header.entry();
                    let name = entry.filename.to_string_lossy().into_owned();
                    let size = entry.unpacked_size;
                    if !entry.is_directory() && content_kind.matches(&name) {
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
            content_kind,
            max_entry_bytes,
            max_solid_bytes,
        })
    }

    fn open_sevenz(
        path: PathBuf,
        content_kind: ArchiveContentKind,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
        max_7z_mem_limit_kb: usize,
    ) -> Result<Self, VfsError> {
        let file = File::open(&path)?;
        let reader = sevenz_rust2::ArchiveReader::new_with_memory_limit(
            file,
            sevenz_rust2::Password::empty(),
            max_7z_mem_limit_kb,
        )
        .map_err(|e| match e {
            sevenz_rust2::Error::MaxMemLimited { max_kb, actaul_kb } => VfsError::LimitExceeded {
                label: format!("7Z internal decoder ({actaul_kb} KiB)"),
                limit: max_kb.saturating_mul(1024),
            },
            other => VfsError::Archive(format!("7Z open error: {other}")),
        })?;

        let is_solid = reader.archive().is_solid;
        let mut items: Vec<(String, u64)> = reader
            .archive()
            .files
            .iter()
            .take(MAX_ARCHIVE_ENTRIES)
            .filter(|f| !f.is_directory && content_kind.matches(&f.name))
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
                #[cfg(test)]
                last_visited: std::sync::atomic::AtomicUsize::new(0),
            },
            content_kind,
            max_entry_bytes,
            max_solid_bytes,
        })
    }

    fn open_tar(
        path: PathBuf,
        content_kind: ArchiveContentKind,
        max_entry_bytes: usize,
        max_solid_bytes: usize,
    ) -> Result<Self, VfsError> {
        let file = File::open(&path)?;
        let mut archive = tar::Archive::new(file);
        let mut items: Vec<(String, u64, u64)> = Vec::new();

        for (scanned, entry_res) in archive
            .entries()
            .map_err(|e| VfsError::Archive(format!("TAR read error: {e}")))?
            .enumerate()
        {
            if scanned >= MAX_ARCHIVE_ENTRIES {
                break;
            }
            let Ok(entry) = entry_res else { continue };
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let Ok(path_cow) = entry.path() else { continue };
            let name = path_cow.to_string_lossy().into_owned();
            if content_kind.matches(&name) {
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
            content_kind,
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

    fn stable_entry_id(&self, index: usize) -> Option<&str> {
        match &self.backend {
            ArchiveBackend::Zip { stable_ids, .. } => stable_ids.get(index).map(|s| s.as_str()),
            _ => None,
        }
    }

    fn index_of_stable_entry_id(&self, entry_id: &str) -> Option<usize> {
        match &self.backend {
            ArchiveBackend::Zip { stable_ids, .. } => {
                stable_ids.iter().position(|id| id == entry_id)
            }
            _ => None,
        }
    }

    fn find_legacy_entry_candidates(&self, entry_name: &str) -> Vec<(usize, String)> {
        match &self.backend {
            ArchiveBackend::Zip {
                stable_ids,
                alt_names,
                ..
            } => {
                let mut matches: Vec<(usize, String)> = Vec::new();
                for (idx, stable_id) in stable_ids.iter().enumerate() {
                    let current_matches = self
                        .entries
                        .get(idx)
                        .is_some_and(|e| e.name == entry_name);
                    let alt_matches = alt_names
                        .get(idx)
                        .is_some_and(|alts| alts.iter().any(|n| n == entry_name));
                    if (current_matches || alt_matches)
                        && !matches.iter().any(|(_, id)| id == stable_id)
                    {
                        matches.push((idx, stable_id.clone()));
                    }
                }
                matches
            }
            _ => Vec::new(),
        }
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
                ..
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

                // Stream through RAR using direct `unrar_sys` UCM_PROCESSDATA callback so
                // decompression ABORTS MID-STREAM (returning -1) the instant actual output
                // bytes exceed `max_entry` or remaining `max_solid` budget.
                let batch = rar_stream::read_rar_entry_bounded(
                    archive_path,
                    target_name,
                    self.content_kind,
                    max_entry,
                    max_solid,
                )?;

                if let Ok(mut guard) = buffered.lock() {
                    for (k, v) in batch.buffered {
                        guard.insert_if_room(k, v, max_solid);
                    }
                }

                Ok(ImageBytes::Owned(batch.target))
            }
            ArchiveBackend::SevenZ {
                reader,
                inner_names,
                is_solid,
                buffered,
                #[cfg(test)]
                last_visited,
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
                    #[cfg(test)]
                    last_visited.store(0, std::sync::atomic::Ordering::Relaxed);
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

                // Stream entries through `read_bounded` and ALWAYS return `EntryDecision::Stop`
                // as soon as the target entry finishes (including CRC32 verification inside
                // `Crc32VerifyingReader` at EOF) or hits a limit/integrity error, so solid 7Z
                // never decompresses trailing entries or subsequent blocks past the target.
                let mut found: Option<Vec<u8>> = None;
                let mut callback_err: Option<VfsError> = None;
                let mut collected: Vec<(String, Vec<u8>)> = Vec::new();
                let mut batch_bytes = 0usize;
                let buffer_siblings = *is_solid;
                #[cfg(test)]
                let mut visited_count = 0usize;

                let iter_res = guard.for_each_entries_with_decision(|entry, r| {
                    if entry.is_directory {
                        return Ok(sevenz_rust2::EntryDecision::Continue);
                    }
                    #[cfg(test)]
                    {
                        visited_count += 1;
                    }
                    let is_target = entry.name == *target_name;
                    let is_matching = self.content_kind.matches(&entry.name);
                    let remaining_solid = max_solid.saturating_sub(batch_bytes);
                    let can_buffer = buffer_siblings
                        && is_matching
                        && entry.size <= max_entry as u64
                        && entry.size <= remaining_solid as u64;

                    if is_target {
                        match read_bounded(r, max_entry, Some(entry.size), &entry.name) {
                            Ok(data) => {
                                found = Some(data.clone());
                                if buffer_siblings && data.len() <= remaining_solid {
                                    batch_bytes += data.len();
                                    collected.push((entry.name.clone(), data));
                                }
                                return Ok(sevenz_rust2::EntryDecision::Stop);
                            }
                            Err(err) => {
                                callback_err = Some(err);
                                return Ok(sevenz_rust2::EntryDecision::Stop);
                            }
                        }
                    } else if can_buffer {
                        let cap = max_entry.min(remaining_solid);
                        match read_bounded(r, cap, Some(entry.size), &entry.name) {
                            Ok(data) => {
                                batch_bytes += data.len();
                                collected.push((entry.name.clone(), data));
                            }
                            Err(VfsError::LimitExceeded { .. }) => {
                                // Oversized sibling image is skipped from solid cache.
                            }
                            Err(err) => {
                                callback_err = Some(err);
                                return Ok(sevenz_rust2::EntryDecision::Stop);
                            }
                        }
                    }
                    Ok(sevenz_rust2::EntryDecision::Continue)
                });

                #[cfg(test)]
                last_visited.store(visited_count, std::sync::atomic::Ordering::Relaxed);

                if let Some(err) = callback_err {
                    return Err(err);
                }
                iter_res.map_err(|e| match e {
                    sevenz_rust2::Error::MaxMemLimited { max_kb, actaul_kb } => {
                        VfsError::LimitExceeded {
                            label: format!("7Z internal decoder ({actaul_kb} KiB)"),
                            limit: max_kb.saturating_mul(1024),
                        }
                    }
                    other => VfsError::Archive(format!("7Z read error: {other}")),
                })?;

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

/// Streaming bounded RAR extractor built directly on `unrar_sys` with RAII handle cleanup
/// and a `UCM_PROCESSDATA` callback that returns `-1` to abort UnRAR mid-stream the instant
/// decompressed output exceeds `max_bytes`.
mod rar_stream {
    use super::ArchiveContentKind;
    use crate::container::VfsError;
    use std::ffi::c_int;
    use std::path::Path;

    /// UnRAR callback message fired when an archive requests a dictionary exceeding UnRAR's limit.
    const UCM_LARGEDICT: unrar_sys::UINT = 5;

    struct RarHandle(*const unrar_sys::Handle);

    impl Drop for RarHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    unrar_sys::RARCloseArchive(self.0);
                }
            }
        }
    }

    pub(super) struct CallbackState {
        pub(super) buf: Vec<u8>,
        pub(super) max_bytes: usize,
        pub(super) exceeded: bool,
    }

    pub(super) extern "C" fn bounded_callback(
        msg: unrar_sys::UINT,
        user_data: unrar_sys::LPARAM,
        p1: unrar_sys::LPARAM,
        p2: unrar_sys::LPARAM,
    ) -> c_int {
        if user_data == 0 {
            return 0;
        }
        match msg {
            unrar_sys::UCM_PROCESSDATA => {
                let state = unsafe { &mut *(user_data as *mut CallbackState) };
                if p2 <= 0 {
                    return 0;
                }
                let Ok(chunk_len) = usize::try_from(p2) else {
                    state.exceeded = true;
                    state.buf.clear();
                    return -1;
                };
                if state.buf.len().saturating_add(chunk_len) > state.max_bytes {
                    state.exceeded = true;
                    state.buf.clear();
                    // Returning -1 immediately aborts UnRAR decompression via RARX_USERBREAK.
                    return -1;
                }
                let slice = unsafe { std::slice::from_raw_parts(p1 as *const u8, chunk_len) };
                state.buf.extend_from_slice(slice);
                0
            }
            unrar_sys::UCM_CHANGEVOLUME | unrar_sys::UCM_CHANGEVOLUMEW => {
                if p2 == unrar_sys::RAR_VOL_ASK {
                    -1
                } else {
                    0
                }
            }
            // Reject huge RAR5 dictionaries (> UnRAR safe threshold) instead of permitting allocation.
            UCM_LARGEDICT => 0,
            // Never block waiting for interactive password prompts.
            unrar_sys::UCM_NEEDPASSWORD | unrar_sys::UCM_NEEDPASSWORDW => -1,
            _ => 0,
        }
    }

    fn decode_header_filename(header: &unrar_sys::HeaderDataEx) -> String {
        let nul_pos = header
            .filename_w
            .iter()
            .position(|&w| w == 0)
            .unwrap_or(header.filename_w.len());
        if nul_pos > 0 {
            let s: String = header.filename_w[..nul_pos]
                .iter()
                .filter_map(|&w| char::from_u32(w as u32))
                .collect();
            if !s.is_empty() {
                return s;
            }
        }
        let c_nul = header
            .filename
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(header.filename.len());
        let bytes: Vec<u8> = header.filename[..c_nul].iter().map(|&b| b as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[cfg(not(any(target_os = "linux", target_os = "netbsd")))]
    fn open_extract_handle(path: &Path) -> Result<RarHandle, VfsError> {
        let path_str = path.to_str().ok_or_else(|| {
            VfsError::Archive("RAR path is not valid UTF-8".to_string())
        })?;
        if path_str.contains('\0') {
            return Err(VfsError::Archive("RAR path contains NUL byte".to_string()));
        }
        let mut wide: Vec<unrar_sys::WCHAR> = path_str
            .chars()
            .map(|c| c as unrar_sys::WCHAR)
            .collect();
        wide.push(0);

        let mut open_data =
            unrar_sys::OpenArchiveDataEx::new(wide.as_ptr(), unrar_sys::RAR_OM_EXTRACT);
        let raw = unsafe { unrar_sys::RAROpenArchiveEx(&mut open_data as *mut _) };
        let handle = RarHandle(raw);
        if handle.0.is_null() || open_data.open_result != unrar_sys::ERAR_SUCCESS as u32 {
            return Err(VfsError::Archive(format!(
                "RAR open failed (code {})",
                open_data.open_result
            )));
        }
        Ok(handle)
    }

    #[cfg(any(target_os = "linux", target_os = "netbsd"))]
    fn open_extract_handle(path: &Path) -> Result<RarHandle, VfsError> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| VfsError::Archive("RAR path contains NUL byte".to_string()))?;
        let mut open_data =
            unrar_sys::OpenArchiveDataEx::new(c_path.as_ptr(), unrar_sys::RAR_OM_EXTRACT);
        let raw = unsafe { unrar_sys::RAROpenArchiveEx(&mut open_data as *mut _) };
        let handle = RarHandle(raw);
        if handle.0.is_null() || open_data.open_result != unrar_sys::ERAR_SUCCESS as u32 {
            return Err(VfsError::Archive(format!(
                "RAR open failed (code {})",
                open_data.open_result
            )));
        }
        Ok(handle)
    }

    pub(super) struct RarReadBatch {
        pub(super) target: Vec<u8>,
        pub(super) buffered: Vec<(String, Vec<u8>)>,
    }

    pub(super) fn read_rar_entry_bounded(
        archive_path: &Path,
        target_name: &str,
        content_kind: ArchiveContentKind,
        max_entry: usize,
        max_solid: usize,
    ) -> Result<RarReadBatch, VfsError> {
        let handle = open_extract_handle(archive_path)?;

        let mut found: Option<Vec<u8>> = None;
        let mut new_entries: Vec<(String, Vec<u8>)> = Vec::new();
        let mut batch_bytes = 0usize;

        loop {
            let mut header = unrar_sys::HeaderDataEx::default();
            let rc = unsafe { unrar_sys::RARReadHeaderEx(handle.0, &mut header as *mut _) };
            if rc == unrar_sys::ERAR_END_ARCHIVE {
                break;
            }
            if rc != unrar_sys::ERAR_SUCCESS {
                return Err(VfsError::Archive(format!("RAR header read failed (code {rc})")));
            }

            let name = decode_header_filename(&header);
            let unpacked = ((header.unp_size_high as u64) << 32) | (header.unp_size as u64);
            let is_dir = (header.flags & unrar_sys::RHDF_DIRECTORY) != 0;
            let is_target = name == target_name;
            let is_matching = !is_dir && content_kind.matches(&name);

            if is_target && unpacked > max_entry as u64 {
                return Err(VfsError::LimitExceeded {
                    label: name,
                    limit: max_entry,
                });
            }

            let remaining_solid = max_solid.saturating_sub(batch_bytes);
            let can_buffer = is_matching
                && unpacked <= max_entry as u64
                && unpacked <= remaining_solid as u64;

            if is_target || can_buffer {
                let entry_limit = if is_target {
                    max_entry
                } else {
                    max_entry.min(remaining_solid)
                };
                let prealloc = (unpacked as usize).min(entry_limit).min(8 * 1024 * 1024);
                let mut state = CallbackState {
                    buf: Vec::with_capacity(prealloc),
                    max_bytes: entry_limit,
                    exceeded: false,
                };

                unsafe {
                    unrar_sys::RARSetCallback(
                        handle.0,
                        Some(bounded_callback),
                        &mut state as *mut CallbackState as unrar_sys::LPARAM,
                    );
                }

                let prc = unsafe {
                    unrar_sys::RARProcessFileW(
                        handle.0,
                        unrar_sys::RAR_TEST,
                        std::ptr::null(),
                        std::ptr::null(),
                    )
                };

                // Clear callback pointer before `state` drops at end of iteration.
                unsafe {
                    unrar_sys::RARSetCallback(handle.0, None, 0);
                }

                if state.exceeded {
                    if is_target {
                        return Err(VfsError::LimitExceeded {
                            label: name,
                            limit: max_entry,
                        });
                    }
                    // A non-target entry exceeded its declared size / solid budget mid-stream;
                    // abort cleanly if UnRAR aborted the solid stream.
                    return Err(VfsError::LimitExceeded {
                        label: name,
                        limit: entry_limit,
                    });
                }

                if prc != unrar_sys::ERAR_SUCCESS {
                    return Err(VfsError::Archive(format!("RAR process failed (code {prc})")));
                }

                if state.buf.len() > max_entry {
                    if is_target {
                        return Err(VfsError::LimitExceeded {
                            label: name,
                            limit: max_entry,
                        });
                    }
                    continue;
                }

                if is_target {
                    found = Some(state.buf.clone());
                }
                if batch_bytes.saturating_add(state.buf.len()) <= max_solid {
                    batch_bytes += state.buf.len();
                    new_entries.push((name, state.buf));
                }
                if is_target {
                    break;
                }
            } else {
                unsafe {
                    unrar_sys::RARSetCallback(handle.0, None, 0);
                }
                let prc = unsafe {
                    unrar_sys::RARProcessFileW(
                        handle.0,
                        unrar_sys::RAR_SKIP,
                        std::ptr::null(),
                        std::ptr::null(),
                    )
                };
                if prc != unrar_sys::ERAR_SUCCESS {
                    return Err(VfsError::Archive(format!("RAR skip failed (code {prc})")));
                }
            }
        }

        let data = found
            .ok_or_else(|| VfsError::Archive(format!("Entry not found in RAR: {target_name}")))?;
        Ok(RarReadBatch {
            target: data,
            buffered: new_entries,
        })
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
    let scan_count = archive.len().min(MAX_ARCHIVE_ENTRIES);
    let mut best: Option<(String, usize)> = None;
    for idx in 0..scan_count {
        let Ok(raw) = archive.by_index_raw(idx) else {
            continue;
        };
        let name = decode_zip_entry_name(&raw, ArchiveFilenameEncoding::Auto);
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

    /// Builds a valid minimal RAR 4.x archive containing stored (method 0x30) files.
    fn build_minimal_rar4(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        // RAR 4.x marker block
        out.extend_from_slice(&[0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00]);

        // Main archive header (type 0x73, size 13)
        let mut main_body = Vec::new();
        main_body.push(0x73); // HEAD_TYPE = MAIN_HEAD
        main_body.extend_from_slice(&0x0000u16.to_le_bytes()); // HEAD_FLAGS
        main_body.extend_from_slice(&13u16.to_le_bytes()); // HEAD_SIZE
        main_body.extend_from_slice(&[0u8; 6]); // reserved1 (2) + reserved2 (4)
        let main_crc = (crc32_ieee(&main_body) & 0xFFFF) as u16;
        out.extend_from_slice(&main_crc.to_le_bytes());
        out.extend_from_slice(&main_body);

        // File headers (type 0x74)
        for &(name, data) in files {
            let name_bytes = name.as_bytes();
            let head_size = (32 + name_bytes.len()) as u16;
            let file_crc = crc32_ieee(data);
            let len_u32 = data.len() as u32;

            let mut fh = Vec::new();
            fh.push(0x74); // HEAD_TYPE = FILE_HEAD
            fh.extend_from_slice(&0x8000u16.to_le_bytes()); // FLAGS: LONG_BLOCK
            fh.extend_from_slice(&head_size.to_le_bytes());
            fh.extend_from_slice(&len_u32.to_le_bytes()); // PACK_SIZE
            fh.extend_from_slice(&len_u32.to_le_bytes()); // UNP_SIZE
            fh.push(3); // HOST_OS = Unix
            fh.extend_from_slice(&file_crc.to_le_bytes());
            fh.extend_from_slice(&0u32.to_le_bytes()); // FTIME
            fh.push(29); // UNP_VER = 2.9
            fh.push(0x30); // METHOD = Store
            fh.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            fh.extend_from_slice(&0x0000_81A4u32.to_le_bytes()); // ATTR
            fh.extend_from_slice(name_bytes);

            let head_crc = (crc32_ieee(&fh) & 0xFFFF) as u16;
            out.extend_from_slice(&head_crc.to_le_bytes());
            out.extend_from_slice(&fh);
            out.extend_from_slice(data);
        }

        // End of archive block (type 0x7B, size 7)
        let mut end_body = Vec::new();
        end_body.push(0x7B);
        end_body.extend_from_slice(&0x4000u16.to_le_bytes());
        end_body.extend_from_slice(&7u16.to_le_bytes());
        let end_crc = (crc32_ieee(&end_body) & 0xFFFF) as u16;
        out.extend_from_slice(&end_crc.to_le_bytes());
        out.extend_from_slice(&end_body);
        out
    }

    /// Builds a valid minimal 7z archive with Copy (uncompressed) entries.
    fn build_minimal_7z(files: &[(&str, &[u8])]) -> Vec<u8> {
        fn push_u64_7z(out: &mut Vec<u8>, v: u64) {
            if v < 0x80 {
                out.push(v as u8);
            } else if v < 0x4000 {
                out.push(0x80 | ((v >> 8) as u8));
                out.push((v & 0xFF) as u8);
            } else {
                out.push(0xC0 | ((v >> 16) as u8));
                out.push((v & 0xFF) as u8);
                out.push(((v >> 8) & 0xFF) as u8);
            }
        }

        let mut packed_data = Vec::new();
        for &(_, data) in files {
            packed_data.extend_from_slice(data);
        }

        let mut hdr = Vec::new();
        hdr.push(0x01); // kHeader
        hdr.push(0x04); // kMainStreamsInfo

        // kPackInfo
        hdr.push(0x06);
        push_u64_7z(&mut hdr, 0); // PackPos = 0
        push_u64_7z(&mut hdr, files.len() as u64); // NumPackStreams
        hdr.push(0x09); // kSize
        for &(_, data) in files {
            push_u64_7z(&mut hdr, data.len() as u64);
        }
        hdr.push(0x00); // kEnd PackInfo

        // kUnpackInfo
        hdr.push(0x07);
        hdr.push(0x0B); // kFolder
        push_u64_7z(&mut hdr, files.len() as u64); // NumFolders
        hdr.push(0x00); // External = 0
        for _ in files {
            push_u64_7z(&mut hdr, 1); // NumCoders = 1
            hdr.push(0x01); // CodecIdSize=1, simple Copy coder
            hdr.push(0x00); // Copy codec ID = [0x00]
        }
        hdr.push(0x0C); // kCodersUnpackSize
        for &(_, data) in files {
            push_u64_7z(&mut hdr, data.len() as u64);
        }
        hdr.push(0x00); // kEnd UnpackInfo

        // kSubStreamsInfo
        hdr.push(0x08);
        hdr.push(0x0A); // kCRC
        hdr.push(0x01); // AllAreDefined = 1
        for &(_, data) in files {
            hdr.extend_from_slice(&crc32_ieee(data).to_le_bytes());
        }
        hdr.push(0x00); // kEnd SubStreamsInfo
        hdr.push(0x00); // kEnd MainStreamsInfo

        // kFilesInfo
        hdr.push(0x05);
        push_u64_7z(&mut hdr, files.len() as u64);
        // kName (0x11)
        let mut names_payload = vec![0x00u8]; // External = 0
        for &(name, _) in files {
            for u in name.encode_utf16() {
                names_payload.extend_from_slice(&u.to_le_bytes());
            }
            names_payload.extend_from_slice(&0u16.to_le_bytes());
        }
        hdr.push(0x11);
        push_u64_7z(&mut hdr, names_payload.len() as u64);
        hdr.extend_from_slice(&names_payload);
        hdr.push(0x00); // kEnd FilesInfo
        hdr.push(0x00); // kEnd Header

        let next_header_offset = packed_data.len() as u64;
        let next_header_size = hdr.len() as u64;
        let next_header_crc = crc32_ieee(&hdr);

        let mut start_hdr_body = Vec::new();
        start_hdr_body.extend_from_slice(&next_header_offset.to_le_bytes());
        start_hdr_body.extend_from_slice(&next_header_size.to_le_bytes());
        start_hdr_body.extend_from_slice(&next_header_crc.to_le_bytes());
        let start_hdr_crc = crc32_ieee(&start_hdr_body);

        let mut out = Vec::new();
        out.extend_from_slice(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]); // 7z signature
        out.extend_from_slice(&[0x00, 0x04]); // version 0.4
        out.extend_from_slice(&start_hdr_crc.to_le_bytes());
        out.extend_from_slice(&start_hdr_body);
        out.extend_from_slice(&packed_data);
        out.extend_from_slice(&hdr);
        out
    }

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
        assert!(matches!(
            limited.read_bytes(0),
            Err(VfsError::LimitExceeded { .. })
        ));
        assert_eq!(limited.read_bytes(1).unwrap().as_ref(), small_payload.as_slice());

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

    #[test]
    fn rar_streaming_callback_enforces_budget_and_recovers_for_next_entry() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let rar_path = std::env::temp_dir().join(format!("hv_rar_limit_test_{nanos}.cbr"));

        let big = vec![0xABu8; 4096];
        let small = vec![0xCDu8; 128];
        let rar_bytes = build_minimal_rar4(&[("1.png", &big), ("2.png", &small)]);
        std::fs::write(&rar_path, rar_bytes).unwrap();

        // Within budget: both entries read cleanly
        let ok_arc = ArchiveContainer::open_with_limits(&rar_path, 8192, 16_384).unwrap();
        assert_eq!(ok_arc.read_bytes(0).unwrap().as_ref(), big.as_slice());
        assert_eq!(ok_arc.read_bytes(1).unwrap().as_ref(), small.as_slice());

        // Tight budget: 4096-byte entry fails with LimitExceeded, 128-byte entry still succeeds
        let tight = ArchiveContainer::open_with_limits(&rar_path, 512, 1024).unwrap();
        assert!(matches!(
            tight.read_bytes(0),
            Err(VfsError::LimitExceeded { .. })
        ));
        assert_eq!(tight.read_bytes(1).unwrap().as_ref(), small.as_slice());

        let _ = std::fs::remove_file(&rar_path);
    }

    #[test]
    fn rar_callback_aborts_mid_stream_with_minus_one_when_output_exceeds_limit() {
        let mut state = rar_stream::CallbackState {
            buf: Vec::new(),
            max_bytes: 100,
            exceeded: false,
        };
        let chunk1 = [0xAAu8; 60];
        let chunk2 = [0xBBu8; 60];

        // First 60-byte chunk fits within 100-byte limit -> returns 0 (continue)
        let rc1 = rar_stream::bounded_callback(
            unrar_sys::UCM_PROCESSDATA,
            &mut state as *mut _ as unrar_sys::LPARAM,
            chunk1.as_ptr() as unrar_sys::LPARAM,
            chunk1.len() as unrar_sys::LPARAM,
        );
        assert_eq!(rc1, 0);
        assert!(!state.exceeded);
        assert_eq!(state.buf.len(), 60);

        // Second 60-byte chunk pushes total to 120 > 100 -> immediately aborts with -1!
        let rc2 = rar_stream::bounded_callback(
            unrar_sys::UCM_PROCESSDATA,
            &mut state as *mut _ as unrar_sys::LPARAM,
            chunk2.as_ptr() as unrar_sys::LPARAM,
            chunk2.len() as unrar_sys::LPARAM,
        );
        assert_eq!(rc2, -1);
        assert!(state.exceeded);
        assert!(state.buf.is_empty());
    }

    #[test]
    fn sevenz_enforces_entry_and_internal_memory_limits() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sz_path = std::env::temp_dir().join(format!("hv_7z_limit_test_{nanos}.cb7"));

        let big = vec![0x11u8; 4096];
        let small = vec![0x22u8; 64];
        let sz_bytes = build_minimal_7z(&[("1.png", &big), ("2.png", &small)]);
        std::fs::write(&sz_path, sz_bytes).unwrap();

        // Within budget: reads both entries cleanly
        let ok_arc =
            ArchiveContainer::open_with_full_limits(&sz_path, 8192, 16_384, 64 * 1024).unwrap();
        assert_eq!(ok_arc.read_bytes(0).unwrap().as_ref(), big.as_slice());
        assert_eq!(ok_arc.read_bytes(1).unwrap().as_ref(), small.as_slice());

        // Tight per-entry budget: entry 0 fails with LimitExceeded, entry 1 still succeeds
        let tight =
            ArchiveContainer::open_with_full_limits(&sz_path, 512, 1024, 64 * 1024).unwrap();
        assert!(matches!(
            tight.read_bytes(0),
            Err(VfsError::LimitExceeded { .. })
        ));
        assert_eq!(tight.read_bytes(1).unwrap().as_ref(), small.as_slice());

        // Zero internal memory limit must reject header parsing at open time with LimitExceeded
        let mem_err = ArchiveContainer::open_with_full_limits(&sz_path, 8192, 16_384, 0);
        assert!(matches!(mem_err, Err(VfsError::LimitExceeded { .. })));

        let _ = std::fs::remove_file(&sz_path);
    }

    /// Builds a valid multi-block SOLID 7z archive (each block is a single Folder with multiple
    /// substreams so `archive.is_solid == true`). Optionally corrupts the stored CRC32 of one entry.
    fn build_minimal_solid_7z(
        blocks: &[&[(&str, &[u8])]],
        corrupt_crc_for: Option<&str>,
    ) -> Vec<u8> {
        fn push_u64_7z(out: &mut Vec<u8>, v: u64) {
            if v < 0x80 {
                out.push(v as u8);
            } else if v < 0x4000 {
                out.push(0x80 | ((v >> 8) as u8));
                out.push((v & 0xFF) as u8);
            } else {
                out.push(0xC0 | ((v >> 16) as u8));
                out.push((v & 0xFF) as u8);
                out.push(((v >> 8) & 0xFF) as u8);
            }
        }

        let mut packed_data = Vec::new();
        let mut block_sizes = Vec::with_capacity(blocks.len());
        let mut all_files: Vec<(&str, &[u8])> = Vec::new();
        for &block in blocks {
            let mut bsize = 0u64;
            for &(name, data) in block {
                packed_data.extend_from_slice(data);
                bsize += data.len() as u64;
                all_files.push((name, data));
            }
            block_sizes.push(bsize);
        }

        let mut hdr = Vec::new();
        hdr.push(0x01); // kHeader
        hdr.push(0x04); // kMainStreamsInfo

        // kPackInfo
        hdr.push(0x06);
        push_u64_7z(&mut hdr, 0); // PackPos = 0
        push_u64_7z(&mut hdr, blocks.len() as u64); // NumPackStreams = NumFolders
        hdr.push(0x09); // kSize
        for &sz in &block_sizes {
            push_u64_7z(&mut hdr, sz);
        }
        hdr.push(0x00); // kEnd PackInfo

        // kUnpackInfo
        hdr.push(0x07);
        hdr.push(0x0B); // kFolder
        push_u64_7z(&mut hdr, blocks.len() as u64); // NumFolders
        hdr.push(0x00); // External = 0
        for _ in blocks {
            push_u64_7z(&mut hdr, 1); // NumCoders = 1
            hdr.push(0x01); // CodecIdSize=1, simple Copy coder
            hdr.push(0x00); // Copy codec ID = [0x00]
        }
        hdr.push(0x0C); // kCodersUnpackSize
        for &sz in &block_sizes {
            push_u64_7z(&mut hdr, sz);
        }
        hdr.push(0x00); // kEnd UnpackInfo

        // kSubStreamsInfo (makes archive solid when any folder has > 1 substream)
        hdr.push(0x08);
        hdr.push(0x0D); // kNumUnPackStream
        for &block in blocks {
            push_u64_7z(&mut hdr, block.len() as u64);
        }
        hdr.push(0x09); // kSize (explicit sizes for first N-1 streams per folder)
        for &block in blocks {
            for &(_, data) in &block[..block.len().saturating_sub(1)] {
                push_u64_7z(&mut hdr, data.len() as u64);
            }
        }
        hdr.push(0x0A); // kCRC
        hdr.push(0x01); // AllAreDefined = 1
        for &(name, data) in &all_files {
            let mut crc = crc32_ieee(data);
            if corrupt_crc_for == Some(name) {
                crc ^= 0xFFFF_FFFF;
            }
            hdr.extend_from_slice(&crc.to_le_bytes());
        }
        hdr.push(0x00); // kEnd SubStreamsInfo
        hdr.push(0x00); // kEnd MainStreamsInfo

        // kFilesInfo
        hdr.push(0x05);
        push_u64_7z(&mut hdr, all_files.len() as u64);
        let mut names_payload = vec![0x00u8]; // External = 0
        for &(name, _) in &all_files {
            for u in name.encode_utf16() {
                names_payload.extend_from_slice(&u.to_le_bytes());
            }
            names_payload.extend_from_slice(&0u16.to_le_bytes());
        }
        hdr.push(0x11); // kName
        push_u64_7z(&mut hdr, names_payload.len() as u64);
        hdr.extend_from_slice(&names_payload);
        hdr.push(0x00); // kEnd FilesInfo
        hdr.push(0x00); // kEnd Header

        let next_header_offset = packed_data.len() as u64;
        let next_header_size = hdr.len() as u64;
        let next_header_crc = crc32_ieee(&hdr);

        let mut start_hdr_body = Vec::new();
        start_hdr_body.extend_from_slice(&next_header_offset.to_le_bytes());
        start_hdr_body.extend_from_slice(&next_header_size.to_le_bytes());
        start_hdr_body.extend_from_slice(&next_header_crc.to_le_bytes());
        let start_hdr_crc = crc32_ieee(&start_hdr_body);

        let mut out = Vec::new();
        out.extend_from_slice(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]);
        out.extend_from_slice(&[0x00, 0x04]);
        out.extend_from_slice(&start_hdr_crc.to_le_bytes());
        out.extend_from_slice(&start_hdr_body);
        out.extend_from_slice(&packed_data);
        out.extend_from_slice(&hdr);
        out
    }

    #[test]
    fn solid_sevenz_stops_after_target_entry_without_visiting_trailing_entries_or_blocks() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sz_path = std::env::temp_dir().join(format!("hv_7z_solid_stop_test_{nanos}.cb7"));
        let corrupt_path =
            std::env::temp_dir().join(format!("hv_7z_solid_crc_test_{nanos}.cb7"));

        let b1 = vec![0xA1u8; 64];
        let b2 = vec![0xB2u8; 96];
        let b3 = vec![0xC3u8; 128];
        let b4 = vec![0xD4u8; 160];
        let blocks: &[&[(&str, &[u8])]] = &[
            &[("1.png", b1.as_slice()), ("2.png", b2.as_slice())],
            &[("3.png", b3.as_slice()), ("4.png", b4.as_slice())],
        ];
        std::fs::write(&sz_path, build_minimal_solid_7z(blocks, None)).unwrap();

        let arc =
            ArchiveContainer::open_with_full_limits(&sz_path, 8192, 16_384, 64 * 1024).unwrap();
        let ArchiveBackend::SevenZ {
            is_solid,
            last_visited,
            ..
        } = &arc.backend
        else {
            panic!("expected SevenZ backend");
        };
        assert!(*is_solid, "test fixture must be a real solid 7Z archive");

        // 1. Reading page 0 ("1.png") MUST stop immediately after entry 0 without visiting 2.png or block 2
        assert_eq!(arc.read_bytes(0).unwrap().as_ref(), b1.as_slice());
        assert_eq!(
            last_visited.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "solid 7Z must stop immediately after target entry"
        );

        // 2. Reading page 2 ("3.png", first entry of block 2) stops after 3.png without visiting 4.png
        assert_eq!(arc.read_bytes(2).unwrap().as_ref(), b3.as_slice());
        assert_eq!(
            last_visited.load(std::sync::atomic::Ordering::Relaxed),
            3,
            "solid 7Z must not visit trailing entry 4.png after finding 3.png"
        );

        // 3. Preceding entry "2.png" was buffered on the way to "3.png" (0 visits needed now!)
        assert_eq!(arc.read_bytes(1).unwrap().as_ref(), b2.as_slice());
        assert_eq!(last_visited.load(std::sync::atomic::Ordering::Relaxed), 0);

        // 4. Last entry "4.png" still reads cleanly
        assert_eq!(arc.read_bytes(3).unwrap().as_ref(), b4.as_slice());

        // 5. Corrupt CRC on trailing entry "2.png": reading "1.png" succeeds (2.png not touched),
        //    while reading "2.png" itself MUST fail with an error (CRC32 integrity preserved!).
        std::fs::write(&corrupt_path, build_minimal_solid_7z(blocks, Some("2.png"))).unwrap();
        let corrupt_arc =
            ArchiveContainer::open_with_full_limits(&corrupt_path, 8192, 16_384, 64 * 1024)
                .unwrap();
        assert_eq!(corrupt_arc.read_bytes(0).unwrap().as_ref(), b1.as_slice());
        assert!(
            corrupt_arc.read_bytes(1).is_err(),
            "corrupted target entry CRC must still return an error"
        );

        let _ = std::fs::remove_file(&sz_path);
        let _ = std::fs::remove_file(&corrupt_path);
    }

    #[test]
    fn tar_enforces_entry_byte_budget() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tar_path = std::env::temp_dir().join(format!("hv_tar_limit_test_{nanos}.cbt"));

        let big = vec![0x33u8; 2048];
        let small = vec![0x44u8; 64];
        {
            let f = File::create(&tar_path).unwrap();
            let mut builder = tar::Builder::new(f);
            for (name, data) in [("1.png", big.as_slice()), ("2.png", small.as_slice())] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                builder.append_data(&mut h, name, data).unwrap();
            }
            builder.finish().unwrap();
        }

        let tight = ArchiveContainer::open_with_limits(&tar_path, 512, 1024).unwrap();
        assert!(matches!(
            tight.read_bytes(0),
            Err(VfsError::LimitExceeded { .. })
        ));
        assert_eq!(tight.read_bytes(1).unwrap().as_ref(), small.as_slice());

        let _ = std::fs::remove_file(&tar_path);
    }

    #[test]
    fn opens_text_chapters_directly_from_zip_and_7z_in_korean_natural_order() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("hv_zip_novel_test_{nanos}.zip"));
        let sz_path = std::env::temp_dir().join(format!("hv_7z_novel_test_{nanos}.7z"));

        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();

            zw.start_file("10화.txt", opts).unwrap();
            zw.write_all("열 번째 이야기".as_bytes()).unwrap();
            zw.start_file("2화.txt", opts).unwrap();
            zw.write_all("두 번째 이야기".as_bytes()).unwrap();
            zw.start_file("1화.txt", opts).unwrap();
            zw.write_all("첫 번째 이야기".as_bytes()).unwrap();
            zw.start_file("cover.jpg", opts).unwrap();
            zw.write_all(b"jpeg-bytes").unwrap();
            zw.start_file("__MACOSX/._1화.txt", opts).unwrap();
            zw.write_all(b"junk").unwrap();
            zw.finish().unwrap();
        }

        let zip_texts = ArchiveContainer::open_texts(&zip_path).unwrap();
        let zip_names: Vec<&str> = zip_texts.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(zip_names, vec!["1화.txt", "2화.txt", "10화.txt"]);
        assert_eq!(
            zip_texts.read_bytes(0).unwrap().as_ref(),
            "첫 번째 이야기".as_bytes()
        );
        assert_eq!(
            zip_texts.read_bytes(2).unwrap().as_ref(),
            "열 번째 이야기".as_bytes()
        );

        let sz_bytes = build_minimal_7z(&[
            ("제10화.txt", "십화".as_bytes()),
            ("제2화.txt", "이화".as_bytes()),
            ("제1화.txt", "일화".as_bytes()),
        ]);
        std::fs::write(&sz_path, sz_bytes).unwrap();
        let sz_texts = ArchiveContainer::open_texts(&sz_path).unwrap();
        let sz_names: Vec<&str> = sz_texts.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(sz_names, vec!["제1화.txt", "제2화.txt", "제10화.txt"]);
        assert_eq!(sz_texts.read_bytes(1).unwrap().as_ref(), "이화".as_bytes());

        let _ = std::fs::remove_file(&zip_path);
        let _ = std::fs::remove_file(&sz_path);
    }

    struct RawZipEntry<'a> {
        name_raw: &'a [u8],
        utf8_flag: bool,
        extra: &'a [u8],
        body: &'a [u8],
    }

    /// Builds a raw legacy Stored ZIP archive where each entry can carry arbitrary raw filename bytes
    /// (with UTF-8 flag bit 11 CLEARED unless `utf8_flag == true`) and optional extra fields.
    fn build_raw_zip(entries: &[RawZipEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();

        for entry in entries {
            let RawZipEntry {
                name_raw,
                utf8_flag,
                extra,
                body,
            } = *entry;
            let local_offset = out.len() as u32;
            let flags: u16 = if utf8_flag { 1 << 11 } else { 0 };
            let crc = crc32_ieee(body);
            let len = body.len() as u32;

            // Local file header
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(name_raw.len() as u16).to_le_bytes());
            out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            out.extend_from_slice(name_raw);
            out.extend_from_slice(extra);
            out.extend_from_slice(body);

            // Central directory header
            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&flags.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&(name_raw.len() as u16).to_le_bytes());
            central.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
            central.extend_from_slice(&0u32.to_le_bytes()); // external attr
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name_raw);
            central.extend_from_slice(extra);
        }

        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);

        // End of central directory
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_cp949_zip_filenames_decode_naturally_while_preserving_utf8_and_cp437() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("hv_cp949_zip_test_{nanos}.zip"));

        let ch10_cp949 = hv_text::encode_for_test_cp949("제10화.txt");
        let ch2_cp949 = hv_text::encode_for_test_cp949("제2화.txt");
        let ch1_cp949 = hv_text::encode_for_test_cp949("제1화.txt");
        let utf8_name = "외전.txt".as_bytes();
        // Genuine CP437 filenames (`café.txt` = 0x82, `über.txt` = 0x81)
        let cafe_cp437 = b"caf\x82.txt";
        let uber_cp437 = b"\x81ber.txt";

        // Info-ZIP Unicode Path Extra Field (`0x7075`) overriding legacy ASCII placeholder
        let placeholder_raw = b"fallback.txt";
        let unicode_target = "에필로그.txt".as_bytes();
        let mut extra_7075 = Vec::new();
        extra_7075.extend_from_slice(&0x7075u16.to_le_bytes());
        extra_7075.extend_from_slice(&((5 + unicode_target.len()) as u16).to_le_bytes());
        extra_7075.push(1u8); // version 1
        extra_7075.extend_from_slice(&crc32_ieee(placeholder_raw).to_le_bytes());
        extra_7075.extend_from_slice(unicode_target);

        let zip_bytes = build_raw_zip(&[
            RawZipEntry {
                name_raw: &ch10_cp949,
                utf8_flag: false,
                extra: &[],
                body: b"chapter-10-body",
            },
            RawZipEntry {
                name_raw: &ch2_cp949,
                utf8_flag: false,
                extra: &[],
                body: b"chapter-2-body",
            },
            RawZipEntry {
                name_raw: &ch1_cp949,
                utf8_flag: false,
                extra: &[],
                body: b"chapter-1-body",
            },
            RawZipEntry {
                name_raw: utf8_name,
                utf8_flag: true,
                extra: &[],
                body: b"side-story-body",
            },
            RawZipEntry {
                name_raw: cafe_cp437,
                utf8_flag: false,
                extra: &[],
                body: b"cafe-body",
            },
            RawZipEntry {
                name_raw: uber_cp437,
                utf8_flag: false,
                extra: &[],
                body: b"uber-body",
            },
            RawZipEntry {
                name_raw: placeholder_raw,
                utf8_flag: false,
                extra: &extra_7075,
                body: b"epilogue-body",
            },
        ]);
        std::fs::write(&zip_path, zip_bytes).unwrap();

        let arc = ArchiveContainer::open_texts(&zip_path).unwrap();
        let names: Vec<&str> = arc.entries().iter().map(|e| e.name.as_str()).collect();

        // CP949 entries MUST decode to crisp Korean (`제1화.txt`, NOT `┴ª1╚¡.txt`) and sort naturally!
        let pos_1 = names.iter().position(|&n| n == "제1화.txt").expect("제1화.txt");
        let pos_2 = names.iter().position(|&n| n == "제2화.txt").expect("제2화.txt");
        let pos_10 = names.iter().position(|&n| n == "제10화.txt").expect("제10화.txt");
        assert!(pos_1 < pos_2 && pos_2 < pos_10, "natural order failed: {names:?}");

        // UTF-8, Info-ZIP 0x7075 Unicode extra, and genuine CP437 names must all be preserved!
        let pos_utf8 = names.iter().position(|&n| n == "외전.txt").expect("외전.txt");
        let pos_7075 = names.iter().position(|&n| n == "에필로그.txt").expect("에필로그.txt");
        let pos_cafe = names.iter().position(|&n| n == "café.txt").expect("café.txt");
        let pos_uber = names.iter().position(|&n| n == "über.txt").expect("über.txt");

        // Reading each entry by index must return its exact original body
        assert_eq!(arc.read_bytes(pos_1).unwrap().as_ref(), b"chapter-1-body");
        assert_eq!(arc.read_bytes(pos_2).unwrap().as_ref(), b"chapter-2-body");
        assert_eq!(arc.read_bytes(pos_10).unwrap().as_ref(), b"chapter-10-body");
        assert_eq!(arc.read_bytes(pos_utf8).unwrap().as_ref(), b"side-story-body");
        assert_eq!(arc.read_bytes(pos_7075).unwrap().as_ref(), b"epilogue-body");
        assert_eq!(arc.read_bytes(pos_cafe).unwrap().as_ref(), b"cafe-body");
        assert_eq!(arc.read_bytes(pos_uber).unwrap().as_ref(), b"uber-body");

        let _ = std::fs::remove_file(&zip_path);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zip_filename_encoding_override_handles_ambiguous_cp949_and_cp437_in_mixed_archives() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("hv_zip_enc_override_{nanos}.zip"));

        // Edge-case short CP949 filename (`똠.txt` = 0x8E 0x63 -> ASCII trail byte)
        let ddom_cp949 = hv_text::encode_for_test_cp949("똠.txt");
        let cover_cp949 = hv_text::encode_for_test_cp949("똠표지.png");
        // Edge-case CP437 filename (`créé.txt` = `cr\x82\x82.txt` -> 0x82 0x82 overlaps CP949 UHC)
        let cree_cp437 = b"cr\x82\x82.txt";
        let cree_img_cp437 = b"cr\x82\x82.png";
        // UTF-8 & 0x7075 entries must stay intact across ALL override modes!
        let utf8_name = "외전.txt".as_bytes();
        let placeholder_raw = b"legacy.txt";
        let unicode_target = "후기.txt".as_bytes();
        let mut extra_7075 = Vec::new();
        extra_7075.extend_from_slice(&0x7075u16.to_le_bytes());
        extra_7075.extend_from_slice(&((5 + unicode_target.len()) as u16).to_le_bytes());
        extra_7075.push(1u8);
        extra_7075.extend_from_slice(&crc32_ieee(placeholder_raw).to_le_bytes());
        extra_7075.extend_from_slice(unicode_target);

        let zip_bytes = build_raw_zip(&[
            RawZipEntry {
                name_raw: &ddom_cp949,
                utf8_flag: false,
                extra: &[],
                body: b"ddom-text-body",
            },
            RawZipEntry {
                name_raw: cree_cp437,
                utf8_flag: false,
                extra: &[],
                body: b"cree-text-body",
            },
            RawZipEntry {
                name_raw: utf8_name,
                utf8_flag: true,
                extra: &[],
                body: b"utf8-text-body",
            },
            RawZipEntry {
                name_raw: placeholder_raw,
                utf8_flag: false,
                extra: &extra_7075,
                body: b"afterword-body",
            },
            RawZipEntry {
                name_raw: &cover_cp949,
                utf8_flag: false,
                extra: &[],
                body: b"PNG-DDOM-COVER",
            },
            RawZipEntry {
                name_raw: cree_img_cp437,
                utf8_flag: false,
                extra: &[],
                body: b"PNG-CREE-COVER",
            },
        ]);
        std::fs::write(&zip_path, zip_bytes).unwrap();

        // 1. Force CP949 -> `똠.txt` & `똠표지.png` decode accurately while UTF-8 & 0x7075 remain intact
        let txt_cp949 =
            ArchiveContainer::open_texts_with_filename_encoding(&zip_path, ArchiveFilenameEncoding::Cp949)
                .unwrap();
        let names_cp949: Vec<&str> = txt_cp949.entries().iter().map(|e| e.name.as_str()).collect();
        let pos_ddom = names_cp949
            .iter()
            .position(|&n| n == "똠.txt")
            .expect("CP949 mode must decode 똠.txt");
        assert!(names_cp949.contains(&"외전.txt"));
        assert!(names_cp949.contains(&"후기.txt"));
        assert_eq!(txt_cp949.read_bytes(pos_ddom).unwrap().as_ref(), b"ddom-text-body");

        let img_cp949 =
            ArchiveContainer::open_with_filename_encoding(&zip_path, ArchiveFilenameEncoding::Cp949)
                .unwrap();
        let img_names_cp949: Vec<&str> = img_cp949.entries().iter().map(|e| e.name.as_str()).collect();
        let pos_cover = img_names_cp949
            .iter()
            .position(|&n| n == "똠표지.png")
            .expect("CP949 mode must decode 똠표지.png in Image Viewer too");
        assert_eq!(img_cp949.read_bytes(pos_cover).unwrap().as_ref(), b"PNG-DDOM-COVER");

        // 2. Force CP437 -> `créé.txt` & `créé.png` decode accurately while UTF-8 & 0x7075 remain intact
        let txt_cp437 =
            ArchiveContainer::open_texts_with_filename_encoding(&zip_path, ArchiveFilenameEncoding::Cp437)
                .unwrap();
        let names_cp437: Vec<&str> = txt_cp437.entries().iter().map(|e| e.name.as_str()).collect();
        let pos_cree = names_cp437
            .iter()
            .position(|&n| n == "créé.txt")
            .expect("CP437 mode must decode créé.txt");
        assert!(names_cp437.contains(&"외전.txt"));
        assert!(names_cp437.contains(&"후기.txt"));
        assert_eq!(txt_cp437.read_bytes(pos_cree).unwrap().as_ref(), b"cree-text-body");

        let img_cp437 =
            ArchiveContainer::open_with_filename_encoding(&zip_path, ArchiveFilenameEncoding::Cp437)
                .unwrap();
        let img_names_cp437: Vec<&str> = img_cp437.entries().iter().map(|e| e.name.as_str()).collect();
        let pos_cree_img = img_names_cp437
            .iter()
            .position(|&n| n == "créé.png")
            .expect("CP437 mode must decode créé.png in Image Viewer too");
        assert_eq!(img_cp437.read_bytes(pos_cree_img).unwrap().as_ref(), b"PNG-CREE-COVER");

        let _ = std::fs::remove_file(&zip_path);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stable_zip_entry_id_tracks_same_text_and_image_when_encoding_flips_sort_order() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("hv_zip_sort_flip_{nanos}.zip"));

        // Under CP949: `가.txt` < `똠.txt`, `가.png` < `똠.png`.
        // Under CP437: `가` (0xB0 0xA1 -> `░í`) sorts AFTER `똠` (0x8E 0x63 -> `Äc`) — sort order FLIPS!
        let ga_txt = hv_text::encode_for_test_cp949("가.txt");
        let ddom_txt = hv_text::encode_for_test_cp949("똠.txt");
        let ga_png = hv_text::encode_for_test_cp949("가.png");
        let ddom_png = hv_text::encode_for_test_cp949("똠.png");

        let zip_bytes = build_raw_zip(&[
            RawZipEntry {
                name_raw: &ga_txt,
                utf8_flag: false,
                extra: &[],
                body: b"body-of-ga-txt",
            },
            RawZipEntry {
                name_raw: &ddom_txt,
                utf8_flag: false,
                extra: &[],
                body: b"body-of-ddom-txt",
            },
            RawZipEntry {
                name_raw: &ga_png,
                utf8_flag: false,
                extra: &[],
                body: b"bytes-of-ga-png",
            },
            RawZipEntry {
                name_raw: &ddom_png,
                utf8_flag: false,
                extra: &[],
                body: b"bytes-of-ddom-png",
            },
        ]);
        std::fs::write(&zip_path, zip_bytes).unwrap();

        let txt_cp949 = ArchiveContainer::open_texts_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp949,
        )
        .unwrap();
        let ga_idx_cp949 = txt_cp949
            .entries()
            .iter()
            .position(|e| e.name == "가.txt")
            .unwrap();
        let ga_txt_id = txt_cp949.stable_entry_id(ga_idx_cp949).unwrap().to_owned();

        let img_cp949 = ArchiveContainer::open_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp949,
        )
        .unwrap();
        let ga_img_idx_cp949 = img_cp949
            .entries()
            .iter()
            .position(|e| e.name == "가.png")
            .unwrap();
        let ga_img_id = img_cp949
            .stable_entry_id(ga_img_idx_cp949)
            .unwrap()
            .to_owned();

        // Confirm sort order actually flipped under CP437, yet stable_entry_id finds the EXACT same body!
        let txt_cp437 = ArchiveContainer::open_texts_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp437,
        )
        .unwrap();
        let ga_idx_cp437 = txt_cp437.index_of_stable_entry_id(&ga_txt_id).unwrap();
        assert_ne!(
            ga_idx_cp949, ga_idx_cp437,
            "CP949 vs CP437 must flip sort order of 가.txt and 똠.txt"
        );
        assert_eq!(
            txt_cp437.read_bytes(ga_idx_cp437).unwrap().as_ref(),
            b"body-of-ga-txt"
        );

        let img_cp437 = ArchiveContainer::open_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp437,
        )
        .unwrap();
        let ga_img_idx_cp437 = img_cp437.index_of_stable_entry_id(&ga_img_id).unwrap();
        assert_ne!(ga_img_idx_cp949, ga_img_idx_cp437);
        assert_eq!(
            img_cp437.read_bytes(ga_img_idx_cp437).unwrap().as_ref(),
            b"bytes-of-ga-png"
        );

        // Full cycle Auto -> CP949 -> CP437 -> Auto keeps pointing to the exact same bodies!
        for enc in [
            ArchiveFilenameEncoding::Auto,
            ArchiveFilenameEncoding::Cp949,
            ArchiveFilenameEncoding::Cp437,
            ArchiveFilenameEncoding::Auto,
        ] {
            let t = ArchiveContainer::open_texts_with_filename_encoding(&zip_path, enc).unwrap();
            let ti = t.index_of_stable_entry_id(&ga_txt_id).unwrap();
            assert_eq!(t.read_bytes(ti).unwrap().as_ref(), b"body-of-ga-txt");

            let im = ArchiveContainer::open_with_filename_encoding(&zip_path, enc).unwrap();
            let ii = im.index_of_stable_entry_id(&ga_img_id).unwrap();
            assert_eq!(im.read_bytes(ii).unwrap().as_ref(), b"bytes-of-ga-png");
        }

        let _ = std::fs::remove_file(&zip_path);
    }
}
