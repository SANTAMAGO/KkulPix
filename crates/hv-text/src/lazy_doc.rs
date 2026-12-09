//! True lazy chunked text document loader for large TXT files (disk seek + LRU decoded cache).
//!
//! Opening a 100 MiB TXT file reads ONLY the initial 64 KiB sample to detect encoding, and decodes
//! ONLY the currently visible newline-aligned 64 KiB window on demand, holding at most
//! `MAX_CACHED_CHUNKS` decoded chunks (~1.5 MiB) in memory at any time.

use crate::encoding::{DetectedEncoding, decode_bytes};
use hv_core::TextEncodingPreference;
use lru::LruCache;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use thiserror::Error;

/// Initial raw byte sample size used for encoding detection (64 KiB).
pub const SAMPLE_BYTES: usize = 64 * 1024;
/// Target raw byte size per lazily decoded chunk (64 KiB).
pub const CHUNK_TARGET_BYTES: usize = 64 * 1024;
/// Maximum raw bytes scanned for a single chunk if a line has no newline (256 KiB).
pub const MAX_CHUNK_BYTES: usize = 256 * 1024;
/// Maximum decoded chunks kept in LRU RAM cache (~1.5 MiB max decoded text).
pub const MAX_CACHED_CHUNKS: usize = 24;

#[derive(Debug, Error)]
pub enum TextError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Outcome reported when refreshing a backing local file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshOutcome {
    pub total_bytes: u64,
    /// True when the file at `path` was atomically replaced (different inode/device) and reopened.
    pub replaced: bool,
}

/// Backing raw data source for a lazy text document.
pub enum TextSource {
    /// Local file opened on demand via `File::seek` (never loads entire file into RAM).
    File {
        path: PathBuf,
        file: Mutex<File>,
        total_bytes: AtomicU64,
        #[cfg(unix)]
        identity: Mutex<(u64, u64)>,
    },
    /// In-memory raw bytes (e.g. extracted bounded entry from ZIP/RAR/7Z/TAR), still decoded lazily
    /// in 64 KiB chunks so huge archive TXT files never allocate a giant UTF-8 string + layout all at once.
    Memory(Arc<Vec<u8>>),
}

impl TextSource {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, TextError> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        let meta = file.metadata()?;
        let total_bytes = meta.len();
        #[cfg(unix)]
        let identity = (meta.dev(), meta.ino());
        Ok(Self::File {
            path,
            file: Mutex::new(file),
            total_bytes: AtomicU64::new(total_bytes),
            #[cfg(unix)]
            identity: Mutex::new(identity),
        })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::Memory(Arc::new(bytes))
    }

    pub fn total_bytes(&self) -> u64 {
        match self {
            Self::File { total_bytes, .. } => total_bytes.load(Ordering::Acquire),
            Self::Memory(buf) => buf.len() as u64,
        }
    }

    /// Checks whether the backing local file was replaced on disk (atomic write+rename) or resized
    /// in place. On transient open/stat errors during an external save, keeps the existing handle
    /// usable so the app continues cleanly and retries on the next refresh.
    pub fn refresh_backing(&self) -> RefreshOutcome {
        match self {
            Self::File {
                path,
                file,
                total_bytes,
                #[cfg(unix)]
                identity,
            } => {
                #[cfg(unix)]
                if let Ok(path_meta) = std::fs::metadata(path) {
                    let path_id = (path_meta.dev(), path_meta.ino());
                    let cur_id = *identity.lock().unwrap_or_else(|e| e.into_inner());
                    if path_id != cur_id {
                        // File at `path` was replaced by rename: try opening the new file.
                        // If opening transiently fails, keep the existing handle and retry later.
                        if let Ok(new_file) = File::open(path)
                            && let Ok(new_meta) = new_file.metadata()
                        {
                            let new_len = new_meta.len();
                            let new_id = (new_meta.dev(), new_meta.ino());
                            let mut guard = file.lock().unwrap_or_else(|e| e.into_inner());
                            let mut id_guard = identity.lock().unwrap_or_else(|e| e.into_inner());
                            *guard = new_file;
                            *id_guard = new_id;
                            total_bytes.store(new_len, Ordering::Release);
                            return RefreshOutcome {
                                total_bytes: new_len,
                                replaced: true,
                            };
                        }
                    }
                }

                let guard = file.lock().unwrap_or_else(|e| e.into_inner());
                let actual = guard
                    .metadata()
                    .map(|m| m.len())
                    .unwrap_or_else(|_| total_bytes.load(Ordering::Acquire));
                total_bytes.store(actual, Ordering::Release);
                RefreshOutcome {
                    total_bytes: actual,
                    replaced: false,
                }
            }
            Self::Memory(buf) => RefreshOutcome {
                total_bytes: buf.len() as u64,
                replaced: false,
            },
        }
    }

    /// Queries the backing file's current metadata length so external truncation/growth/replacement
    /// on disk is reflected immediately instead of relying on stale open-time size.
    pub fn refresh_total_bytes(&self) -> u64 {
        self.refresh_backing().total_bytes
    }

    fn read_range(&self, start: u64, max_len: usize) -> Result<Vec<u8>, TextError> {
        let total = self.total_bytes();
        if start >= total || max_len == 0 {
            return Ok(Vec::new());
        }
        let to_read = ((total - start) as usize).min(max_len);
        match self {
            Self::File {
                file, total_bytes, ..
            } => {
                let mut guard = file.lock().unwrap_or_else(|e| e.into_inner());
                guard.seek(SeekFrom::Start(start))?;
                let mut buf = Vec::with_capacity(to_read.min(MAX_CHUNK_BYTES));
                (&mut *guard).take(to_read as u64).read_to_end(&mut buf)?;
                if buf.len() < to_read {
                    // Short or empty read hit actual EOF: immediately update cached total_bytes!
                    let observed_eof = start.saturating_add(buf.len() as u64);
                    let actual = guard
                        .metadata()
                        .map(|m| m.len())
                        .unwrap_or(observed_eof)
                        .min(observed_eof);
                    total_bytes.store(actual, Ordering::Release);
                }
                Ok(buf)
            }
            Self::Memory(data) => {
                let s = start as usize;
                let e = s.saturating_add(to_read).min(data.len());
                Ok(data[s..e].to_vec())
            }
        }
    }
}

/// Single logical line decoded from a chunk, carrying its exact raw byte span `[start_byte, end_byte)`.
#[derive(Debug, Clone)]
pub struct TextLine {
    pub start_byte: u64,
    pub end_byte: u64,
    pub text: String,
}

/// A newline-aligned lazily decoded chunk covering raw byte range `[start_byte, end_byte)`.
#[derive(Debug, Clone)]
pub struct TextChunk {
    pub start_byte: u64,
    pub end_byte: u64,
    pub lines: Vec<TextLine>,
}

/// Lazily loaded, encoding-aware text document with bounded LRU chunk cache.
pub struct LazyTextDocument {
    source: TextSource,
    encoding_pref: TextEncodingPreference,
    detected_encoding: DetectedEncoding,
    active_encoding: DetectedEncoding,
    bom_len: u64,
    chunk_cache: LruCache<u64, Arc<TextChunk>>,
    /// Total number of raw chunk reads performed from backing storage (for diagnostics & tests).
    chunks_loaded_count: usize,
}

impl LazyTextDocument {
    /// Opens a text source lazily: reads ONLY up to 64 KiB for encoding detection.
    pub fn open(
        source: TextSource,
        encoding_pref: TextEncodingPreference,
    ) -> Result<Self, TextError> {
        let sample = source.read_range(0, SAMPLE_BYTES)?;
        let detected_encoding = crate::encoding::detect_encoding(&sample);
        let active_encoding = DetectedEncoding::from_preference(encoding_pref, &sample);
        let bom_len = active_encoding.bom_len(&sample) as u64;

        Ok(Self {
            source,
            encoding_pref,
            detected_encoding,
            active_encoding,
            bom_len,
            chunk_cache: LruCache::new(NonZeroUsize::new(MAX_CACHED_CHUNKS).unwrap()),
            chunks_loaded_count: 0,
        })
    }

    pub fn total_bytes(&self) -> u64 {
        self.source.total_bytes()
    }

    /// Refreshes the backing file: detects atomic write+rename replacement (clearing all cached chunks
    /// and re-detecting encoding/BOM) as well as in-place truncation (evicting stale chunks past EOF).
    pub fn refresh_backing(&mut self) -> RefreshOutcome {
        let prev = self.source.total_bytes();
        let outcome = self.source.refresh_backing();
        if outcome.replaced {
            self.chunk_cache.clear();
            if let Ok(sample) = self.source.read_range(0, SAMPLE_BYTES) {
                self.detected_encoding = crate::encoding::detect_encoding(&sample);
                self.active_encoding =
                    DetectedEncoding::from_preference(self.encoding_pref, &sample);
                self.bom_len = self.active_encoding.bom_len(&sample) as u64;
            } else {
                self.bom_len = 0;
            }
        } else if outcome.total_bytes < prev {
            self.prune_chunks_past_eof(outcome.total_bytes);
        }
        outcome
    }

    /// Refreshes the backing file's actual byte length and evicts any cached chunks that extend
    /// past the new EOF when an open local file shrinks or is replaced on disk.
    pub fn refresh_total_bytes(&mut self) -> u64 {
        self.refresh_backing().total_bytes
    }

    fn prune_chunks_past_eof(&mut self, actual_total: u64) {
        if actual_total == 0 {
            self.chunk_cache.clear();
            return;
        }
        let stale_keys: Vec<u64> = self
            .chunk_cache
            .iter()
            .filter_map(|(&k, chunk)| {
                (chunk.end_byte > actual_total || chunk.start_byte >= actual_total).then_some(k)
            })
            .collect();
        for key in stale_keys {
            self.chunk_cache.pop(&key);
        }
    }

    pub fn content_start_byte(&self) -> u64 {
        self.bom_len.min(self.total_bytes())
    }

    pub fn detected_encoding(&self) -> DetectedEncoding {
        self.detected_encoding
    }

    pub fn active_encoding(&self) -> DetectedEncoding {
        self.active_encoding
    }

    pub fn cached_chunk_count(&self) -> usize {
        self.chunk_cache.len()
    }

    pub fn chunks_loaded_count(&self) -> usize {
        self.chunks_loaded_count
    }

    /// Switches encoding dynamically (clears cached chunks so visible window re-decodes immediately).
    pub fn set_encoding_preference(
        &mut self,
        pref: TextEncodingPreference,
    ) -> Result<(), TextError> {
        self.encoding_pref = pref;
        let sample = self.source.read_range(0, 16)?;
        let next = match pref {
            TextEncodingPreference::Auto => self.detected_encoding,
            other => DetectedEncoding::from_preference(other, &sample),
        };
        if next != self.active_encoding {
            self.active_encoding = next;
            self.bom_len = next.bom_len(&sample) as u64;
            self.chunk_cache.clear();
        }
        Ok(())
    }

    /// Snaps an arbitrary byte offset (e.g. saved reading position or progress scrubber)
    /// backward to the nearest clean line start byte (`>= bom_len`) without reading the whole file.
    pub fn snap_to_line_start(&self, byte_offset: u64) -> Result<u64, TextError> {
        let total = self.source.refresh_total_bytes();
        let start_min = self.content_start_byte();
        let mut target = byte_offset.clamp(start_min, total);

        if self.active_encoding.is_utf16() && !target.saturating_sub(start_min).is_multiple_of(2) {
            target = target.saturating_sub(1).max(start_min);
        }
        if target <= start_min {
            return Ok(start_min);
        }

        const LOOKBACK: u64 = 16 * 1024;
        let mut scan_start = target.saturating_sub(LOOKBACK).max(start_min);
        if self.active_encoding.is_utf16()
            && !scan_start.saturating_sub(start_min).is_multiple_of(2)
        {
            scan_start = scan_start.saturating_sub(1).max(start_min);
        }
        let raw = self.source.read_range(scan_start, (target - scan_start) as usize)?;
        if raw.is_empty() {
            return Ok(start_min);
        }
        if let Some(after_nl) = find_last_newline_end(&raw, self.active_encoding) {
            Ok(scan_start + after_nl as u64)
        } else if scan_start == start_min {
            Ok(start_min)
        } else {
            // Very long line (> 16 KiB): snap safely to a character boundary (including UTF-16 surrogate pairs)
            let safe_len = snap_end_to_char_boundary(&raw, self.active_encoding);
            Ok((scan_start + safe_len as u64).max(start_min))
        }
    }

    /// Loads (or returns cached) a newline-aligned decoded chunk starting at `start_byte`.
    pub fn load_chunk_starting_at(&mut self, start_byte: u64) -> Result<Arc<TextChunk>, TextError> {
        let total = self.refresh_total_bytes();
        let start = start_byte.max(self.content_start_byte()).min(total);

        if let Some(cached) = self.chunk_cache.get(&start) {
            return Ok(Arc::clone(cached));
        }

        if start >= total {
            let empty = Arc::new(TextChunk {
                start_byte: total,
                end_byte: total,
                lines: Vec::new(),
            });
            return Ok(empty);
        }

        // Read target + small lookahead to align cleanly to a newline boundary
        let first_read_len = (CHUNK_TARGET_BYTES + 4096).min(MAX_CHUNK_BYTES);
        let mut raw = self.source.read_range(start, first_read_len)?;
        let observed_total = self.source.total_bytes();
        if observed_total < total {
            self.prune_chunks_past_eof(observed_total);
        }
        if raw.is_empty() {
            // File shrunk/truncated on disk since open: report actual observed EOF without panicking.
            let eof = self.source.total_bytes().min(start);
            return Ok(Arc::new(TextChunk {
                start_byte: eof,
                end_byte: eof,
                lines: Vec::new(),
            }));
        }
        let total = self.source.total_bytes();
        let at_eof = raw.len() < first_read_len || start.saturating_add(raw.len() as u64) >= total;

        let slice_len = if at_eof {
            raw.len()
        } else {
            let search_window = raw.len().min(CHUNK_TARGET_BYTES);
            if let Some(nl_end) = find_last_newline_end(&raw[..search_window], self.active_encoding)
            {
                nl_end
            } else if let Some(nl_end) = find_first_newline_end(&raw, self.active_encoding) {
                nl_end
            } else {
                // Pathological line > 68 KiB without newline: extend up to MAX_CHUNK_BYTES
                if raw.len() < MAX_CHUNK_BYTES {
                    raw = self.source.read_range(start, MAX_CHUNK_BYTES)?;
                    let ext_total = self.source.total_bytes();
                    if ext_total < total {
                        self.prune_chunks_past_eof(ext_total);
                    }
                    if raw.is_empty() {
                        let eof = self.source.total_bytes().min(start);
                        return Ok(Arc::new(TextChunk {
                            start_byte: eof,
                            end_byte: eof,
                            lines: Vec::new(),
                        }));
                    }
                }
                let total = self.source.total_bytes();
                let ext_eof =
                    raw.len() < MAX_CHUNK_BYTES || start.saturating_add(raw.len() as u64) >= total;
                if ext_eof {
                    raw.len()
                } else if let Some(nl_end) = find_first_newline_end(&raw, self.active_encoding) {
                    nl_end
                } else {
                    let snapped = snap_end_to_char_boundary(&raw, self.active_encoding);
                    if snapped > 0 { snapped } else { raw.len() }
                }
            }
        };

        let slice_len = slice_len.min(raw.len());
        let chunk_bytes = &raw[..slice_len];
        let end_byte = start + slice_len as u64;
        let lines = split_and_decode_lines(chunk_bytes, start, self.active_encoding);

        let chunk = Arc::new(TextChunk {
            start_byte: start,
            end_byte,
            lines,
        });
        self.chunks_loaded_count += 1;
        self.chunk_cache.put(start, Arc::clone(&chunk));
        Ok(chunk)
    }

    /// Loads a newline-aligned decoded chunk ending at `end_byte` (for scrolling/paging backward).
    pub fn load_chunk_ending_at(&mut self, end_byte: u64) -> Result<Option<Arc<TextChunk>>, TextError> {
        let total = self.refresh_total_bytes();
        let start_min = self.content_start_byte();
        let end = end_byte.min(total);
        if end <= start_min {
            return Ok(None);
        }

        let mut raw_start = end.saturating_sub(CHUNK_TARGET_BYTES as u64).max(start_min);
        if self.active_encoding.is_utf16() && !raw_start.saturating_sub(start_min).is_multiple_of(2)
        {
            raw_start = raw_start.saturating_sub(1).max(start_min);
        }

        let raw = self.source.read_range(raw_start, (end - raw_start) as usize)?;
        if raw.is_empty() {
            return Ok(None);
        }
        let actual_end = raw_start + raw.len() as u64;

        let aligned_start = if raw_start == start_min {
            start_min
        } else if let Some(nl_end) = find_first_newline_end(&raw, self.active_encoding) {
            if raw_start + (nl_end as u64) < actual_end {
                raw_start + nl_end as u64
            } else {
                raw_start
            }
        } else {
            // Long line without newline: skip any leading split character / UTF-16 low surrogate
            let skip = snap_start_to_char_boundary(&raw, self.active_encoding);
            if skip < raw.len() {
                raw_start + skip as u64
            } else {
                raw_start
            }
        };

        if let Some(cached) = self.chunk_cache.get(&aligned_start)
            && cached.end_byte == actual_end
        {
            return Ok(Some(Arc::clone(cached)));
        }

        let offset_in_raw = (aligned_start - raw_start) as usize;
        let slice = &raw[offset_in_raw..];
        if slice.is_empty() {
            return Ok(None);
        }
        let lines = split_and_decode_lines(slice, aligned_start, self.active_encoding);
        let chunk = Arc::new(TextChunk {
            start_byte: aligned_start,
            end_byte: actual_end,
            lines,
        });
        self.chunks_loaded_count += 1;
        self.chunk_cache.put(aligned_start, Arc::clone(&chunk));
        Ok(Some(chunk))
    }

    /// Convenience helper returning progress ratio in `0.0..=1.0` for `byte_offset`.
    pub fn progress_ratio(&self, byte_offset: u64) -> f32 {
        let start = self.content_start_byte();
        let total = self.total_bytes().saturating_sub(start);
        if total == 0 {
            return 1.0;
        }
        let pos = byte_offset.saturating_sub(start).min(total);
        (pos as f64 / total as f64) as f32
    }
}

/// Finds the byte index immediately AFTER the first newline in `raw`.
/// Note: `0x0A` (`\n`) is NEVER a trail byte in UTF-8, EUC-KR, or CP949!
fn find_first_newline_end(raw: &[u8], enc: DetectedEncoding) -> Option<usize> {
    match enc {
        DetectedEncoding::Utf16Le => {
            let mut i = 0;
            while i + 1 < raw.len() {
                if raw[i] == 0x0A && raw[i + 1] == 0x00 {
                    return Some(i + 2);
                }
                i += 2;
            }
            None
        }
        DetectedEncoding::Utf16Be => {
            let mut i = 0;
            while i + 1 < raw.len() {
                if raw[i] == 0x00 && raw[i + 1] == 0x0A {
                    return Some(i + 2);
                }
                i += 2;
            }
            None
        }
        _ => raw.iter().position(|&b| b == b'\n').map(|pos| pos + 1),
    }
}

/// Finds the byte index immediately AFTER the last newline in `raw`.
fn find_last_newline_end(raw: &[u8], enc: DetectedEncoding) -> Option<usize> {
    match enc {
        DetectedEncoding::Utf16Le => {
            let mut i = raw.len() & !1;
            while i >= 2 {
                i -= 2;
                if raw[i] == 0x0A && raw[i + 1] == 0x00 {
                    return Some(i + 2);
                }
            }
            None
        }
        DetectedEncoding::Utf16Be => {
            let mut i = raw.len() & !1;
            while i >= 2 {
                i -= 2;
                if raw[i] == 0x00 && raw[i + 1] == 0x0A {
                    return Some(i + 2);
                }
            }
            None
        }
        _ => raw.iter().rposition(|&b| b == b'\n').map(|pos| pos + 1),
    }
}

#[inline]
fn read_utf16_unit(bytes: &[u8], big_endian: bool) -> u16 {
    if big_endian {
        u16::from_be_bytes([bytes[0], bytes[1]])
    } else {
        u16::from_le_bytes([bytes[0], bytes[1]])
    }
}

/// Snaps the start of a newline-less byte slice forward past any split leading code unit
/// (UTF-16 low surrogate `0xDC00..=0xDFFF` or UTF-8 continuation bytes `0x80..=0xBF`).
fn snap_start_to_char_boundary(raw: &[u8], enc: DetectedEncoding) -> usize {
    match enc {
        DetectedEncoding::Utf16Le | DetectedEncoding::Utf16Be => {
            if raw.len() >= 2 {
                let unit = read_utf16_unit(raw, enc == DetectedEncoding::Utf16Be);
                if (0xDC00..=0xDFFF).contains(&unit) {
                    return 2;
                }
            }
            0
        }
        DetectedEncoding::Utf8 | DetectedEncoding::Utf8Bom => {
            let mut i = 0;
            while i < raw.len() && i < 3 && (raw[i] & 0xC0) == 0x80 {
                i += 1;
            }
            i
        }
        DetectedEncoding::Cp949 | DetectedEncoding::EucKr => 0,
    }
}

/// Snaps the end of a newline-less byte slice to a clean multibyte character boundary,
/// keeping UTF-16 surrogate pairs (`0xD800..=0xDBFF` + `0xDC00..=0xDFFF`) intact.
fn snap_end_to_char_boundary(raw: &[u8], enc: DetectedEncoding) -> usize {
    let len = raw.len();
    if len == 0 {
        return 0;
    }
    match enc {
        DetectedEncoding::Utf16Le | DetectedEncoding::Utf16Be => {
            let mut end = len & !1;
            if end >= 2 {
                let last_unit =
                    read_utf16_unit(&raw[end - 2..end], enc == DetectedEncoding::Utf16Be);
                // Never leave a dangling high surrogate at the end of a chunk!
                if (0xD800..=0xDBFF).contains(&last_unit) {
                    end -= 2;
                }
            }
            end
        }
        DetectedEncoding::Utf8 | DetectedEncoding::Utf8Bom => {
            for back in 1..=3.min(len) {
                let idx = len - back;
                let b = raw[idx];
                let expected = if b < 0x80 {
                    1
                } else if (0xC2..=0xDF).contains(&b) {
                    2
                } else if (0xE0..=0xEF).contains(&b) {
                    3
                } else if (0xF0..=0xF4).contains(&b) {
                    4
                } else {
                    continue;
                };
                if expected > back {
                    return idx;
                }
                break;
            }
            len
        }
        DetectedEncoding::Cp949 | DetectedEncoding::EucKr => {
            // Scan forward tracking 1-byte ASCII vs 2-byte Korean character boundaries
            let mut i = 0;
            while i < len {
                if raw[i] < 0x80 {
                    i += 1;
                } else if i + 1 < len {
                    i += 2;
                } else {
                    // Trailing lone lead byte -> stop before it
                    return i;
                }
            }
            len
        }
    }
}

/// Splits raw bytes along newline boundaries first (preserving exact byte offsets per line!),
/// then decodes each line cleanly using `enc`.
fn split_and_decode_lines(raw: &[u8], base_offset: u64, enc: DetectedEncoding) -> Vec<TextLine> {
    let mut lines = Vec::new();
    let mut pos = 0usize;

    while pos < raw.len() {
        let rest = &raw[pos..];
        let (line_raw, next_pos) = match find_first_newline_end(rest, enc) {
            Some(nl_end) => {
                let mut content_end = nl_end;
                // Strip trailing `\n` (and optional `\r`)
                match enc {
                    DetectedEncoding::Utf16Le => {
                        content_end = content_end.saturating_sub(2);
                        if content_end >= 2
                            && rest[content_end - 2] == 0x0D
                            && rest[content_end - 1] == 0x00
                        {
                            content_end -= 2;
                        }
                    }
                    DetectedEncoding::Utf16Be => {
                        content_end = content_end.saturating_sub(2);
                        if content_end >= 2
                            && rest[content_end - 2] == 0x00
                            && rest[content_end - 1] == 0x0D
                        {
                            content_end -= 2;
                        }
                    }
                    _ => {
                        content_end = content_end.saturating_sub(1);
                        if content_end >= 1 && rest[content_end - 1] == b'\r' {
                            content_end -= 1;
                        }
                    }
                }
                (&rest[..content_end], pos + nl_end)
            }
            None => (rest, raw.len()),
        };

        let mut decoded = decode_bytes(line_raw, enc);
        if decoded.contains('\t') {
            decoded = decoded.replace('\t', "    ");
        }
        lines.push(TextLine {
            start_byte: base_offset + pos as u64,
            end_byte: base_offset + next_pos as u64,
            text: decoded,
        });
        pos = next_pos;
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::encode_for_test_cp949;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn lazy_file_document_loads_only_requested_chunks_and_caps_lru_on_large_txt() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("kkulpix_lazy_txt_{nanos}.txt"));

        // Write a ~4 MiB Korean UTF-8 web novel file (64+ chunks)
        let line_template = "제1화. 끝없는 회랑을 걸으며 주인공은 오래된 검을 고쳐 잡았다.";
        let line_bytes = line_template.as_bytes();
        let repeat_count = (4 * 1024 * 1024) / (line_bytes.len() + 10) + 100;
        {
            let mut f = File::create(&path).unwrap();
            for i in 0..repeat_count {
                writeln!(f, "[{i:06}] {line_template}").unwrap();
            }
        }

        let mut doc = LazyTextDocument::open(
            TextSource::from_file(&path).unwrap(),
            TextEncodingPreference::Auto,
        )
        .unwrap();
        assert_eq!(doc.detected_encoding(), DetectedEncoding::Utf8);
        assert!(doc.total_bytes() > 4 * 1024 * 1024);
        // Opening must NOT eagerly load chunks!
        assert_eq!(doc.cached_chunk_count(), 0);
        assert_eq!(doc.chunks_loaded_count(), 0);

        // Load first chunk
        let c0 = doc.load_chunk_starting_at(0).unwrap();
        assert!(c0.lines[0].text.starts_with("[000000] "));
        assert_eq!(doc.cached_chunk_count(), 1);

        // Seek directly to 75% of the file without scanning the whole file!
        let seek_target = (doc.total_bytes() * 3) / 4;
        let snapped = doc.snap_to_line_start(seek_target).unwrap();
        let c_mid = doc.load_chunk_starting_at(snapped).unwrap();
        assert!(c_mid.lines[0].text.starts_with('['));
        assert!(c_mid.lines[0].text.contains("주인공은 오래된 검을"));
        assert_eq!(doc.cached_chunk_count(), 2);

        // Sequentially walk past 40 chunks -> LRU cache MUST stay strictly <= MAX_CACHED_CHUNKS
        let mut cursor = 0u64;
        for _ in 0..40 {
            let chunk = doc.load_chunk_starting_at(cursor).unwrap();
            assert!(chunk.end_byte > cursor);
            assert!(doc.cached_chunk_count() <= MAX_CACHED_CHUNKS);
            cursor = chunk.end_byte;
        }
        assert_eq!(doc.cached_chunk_count(), MAX_CACHED_CHUNKS);

        // Backward chunk loading aligns cleanly to exact line starts
        let prev = doc.load_chunk_ending_at(c_mid.start_byte).unwrap().unwrap();
        assert_eq!(prev.end_byte, c_mid.start_byte);
        assert!(prev.lines.last().unwrap().text.starts_with('['));

        let _ = std::fs::remove_file(&path);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn lazy_cp949_chunk_boundaries_never_split_korean_characters() {
        let mut raw = Vec::new();
        for i in 0..3000 {
            let line = format!("{i}화: 뷁과 똠방각하가 던전 입구에서 검을 뽑았다.\r\n");
            raw.extend_from_slice(&encode_for_test_cp949(&line));
        }

        let mut doc = LazyTextDocument::open(
            TextSource::from_bytes(raw),
            TextEncodingPreference::Auto,
        )
        .unwrap();
        assert_eq!(doc.detected_encoding(), DetectedEncoding::Cp949);

        let mut cursor = 0u64;
        let mut total_lines = 0usize;
        while cursor < doc.total_bytes() {
            let chunk = doc.load_chunk_starting_at(cursor).unwrap();
            assert!(!chunk.lines.is_empty());
            for line in &chunk.lines {
                assert!(
                    !line.text.contains('\u{FFFD}'),
                    "split or corrupted char in line: {}",
                    line.text
                );
                assert!(line.text.contains("뷁과 똠방각하가"));
                total_lines += 1;
            }
            cursor = chunk.end_byte;
        }
        assert_eq!(total_lines, 3000);
    }

    #[test]
    fn utf16_le_and_be_keep_emoji_surrogate_pairs_intact_across_chunk_boundaries() {
        // Place a 4-byte UTF-16 emoji surrogate pair (`😀`, U+1F600) RIGHT across the 256 KiB
        // `MAX_CHUNK_BYTES` boundary (high surrogate at 256KiB-2..256KiB, low at 256KiB..256KiB+2)
        // AND across a 64 KiB backward chunk boundary!
        let prefix_bmp_chars = (MAX_CHUNK_BYTES / 2) - 1; // 131_071 BMP chars = 262_142 bytes
        let mut original = String::with_capacity(prefix_bmp_chars + 16);
        for i in 0..prefix_bmp_chars {
            original.push(if i % 2 == 0 { '가' } else { 'A' });
        }
        original.push_str("😀🎉🚀끝");

        for big_endian in [false, true] {
            let mut raw = if big_endian {
                vec![0xFE, 0xFF]
            } else {
                vec![0xFF, 0xFE]
            };
            for u in original.encode_utf16() {
                raw.extend_from_slice(&if big_endian {
                    u.to_be_bytes()
                } else {
                    u.to_le_bytes()
                });
            }

            let mut doc = LazyTextDocument::open(
                TextSource::from_bytes(raw),
                TextEncodingPreference::Auto,
            )
            .unwrap();
            assert_eq!(
                doc.active_encoding(),
                if big_endian {
                    DetectedEncoding::Utf16Be
                } else {
                    DetectedEncoding::Utf16Le
                }
            );

            // 1. Forward pass across chunks must reconstruct the EXACT string with ZERO U+FFFD!
            let mut cursor = doc.content_start_byte();
            let mut rebuilt = String::new();
            let mut chunk_count = 0usize;
            while cursor < doc.total_bytes() {
                let chunk = doc.load_chunk_starting_at(cursor).unwrap();
                assert!(chunk.end_byte > cursor, "must make strict forward progress");
                for line in &chunk.lines {
                    assert!(!line.text.contains('\u{FFFD}'), "corrupted surrogate pair!");
                    rebuilt.push_str(&line.text);
                }
                cursor = chunk.end_byte;
                chunk_count += 1;
            }
            assert!(chunk_count >= 2, "test must span at least 2 chunks");
            assert_eq!(rebuilt, original);

            // 2. Backward pass from EOF across `load_chunk_ending_at` must also preserve every emoji!
            let mut back_end = doc.total_bytes();
            let mut pieces = Vec::new();
            while back_end > doc.content_start_byte() {
                let chunk = doc.load_chunk_ending_at(back_end).unwrap().unwrap();
                assert!(chunk.start_byte < back_end, "must make strict backward progress");
                let text: String = chunk.lines.iter().map(|l| l.text.as_str()).collect();
                assert!(!text.contains('\u{FFFD}'), "corrupted surrogate on backward load!");
                pieces.push(text);
                back_end = chunk.start_byte;
            }
            pieces.reverse();
            assert_eq!(pieces.concat(), original);
        }
    }

    #[test]
    fn truncated_local_file_handles_short_and_empty_reads_without_panicking() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("kkulpix_trunc_txt_{nanos}.txt"));

        // Create a 300 KiB file without newlines, open it lazily, then truncate it to 100 bytes on disk!
        std::fs::write(&path, vec![b'X'; 300 * 1024]).unwrap();
        let mut doc = LazyTextDocument::open(
            TextSource::from_file(&path).unwrap(),
            TextEncodingPreference::Auto,
        )
        .unwrap();
        assert_eq!(doc.total_bytes(), 300 * 1024);

        // Shrink the file on disk while the document is open (simulating external truncation)
        std::fs::write(&path, b"shortened content").unwrap();

        // 1. Short read at offset 0 returns actual 17 bytes cleanly AND updates total_bytes to 17!
        let c0 = doc.load_chunk_starting_at(0).unwrap();
        assert_eq!(c0.end_byte, 17);
        assert_eq!(doc.total_bytes(), 17);
        assert_eq!(c0.lines.len(), 1);
        assert_eq!(c0.lines[0].text, "shortened content");

        // 2. Empty read past new EOF clamps cleanly to actual EOF (17)
        let c_empty = doc.load_chunk_starting_at(100_000).unwrap();
        assert_eq!(c_empty.start_byte, 17);
        assert_eq!(c_empty.end_byte, 17);
        assert!(c_empty.lines.is_empty());

        // 3. Backward load past new EOF clamps to actual 17 bytes cleanly
        let back = doc.load_chunk_ending_at(200_000).unwrap().unwrap();
        assert_eq!(back.start_byte, 0);
        assert_eq!(back.end_byte, 17);
        assert_eq!(back.lines[0].text, "shortened content");

        // 4. Truncating all the way to 0 bytes evicts stale cache & reports 0 EOF
        std::fs::write(&path, b"").unwrap();
        assert_eq!(doc.refresh_total_bytes(), 0);
        assert_eq!(doc.cached_chunk_count(), 0);
        let c_zero = doc.load_chunk_starting_at(0).unwrap();
        assert_eq!(c_zero.start_byte, 0);
        assert_eq!(c_zero.end_byte, 0);
        assert!(c_zero.lines.is_empty());
        assert!(doc.load_chunk_ending_at(200_000).unwrap().is_none());

        // 5. `snap_to_line_start` past new EOF does not panic
        let snapped = doc.snap_to_line_start(200_000).unwrap();
        assert_eq!(snapped, 0);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn shrinking_file_updates_total_bytes_and_evicts_stale_chunks_for_boundary_mid_and_zero() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("kkulpix_shrink_eof_{nanos}.txt"));

        // Build a 3-chunk file (~200 KiB) with newline-delimited lines
        let mut initial = Vec::new();
        for i in 0..4000 {
            writeln!(&mut initial, "line-{i:04}-payload-0123456789abcdef0123456789").unwrap();
        }
        std::fs::write(&path, &initial).unwrap();

        let mut doc = LazyTextDocument::open(
            TextSource::from_file(&path).unwrap(),
            TextEncodingPreference::Auto,
        )
        .unwrap();
        let c0 = doc.load_chunk_starting_at(0).unwrap();
        let c1 = doc.load_chunk_starting_at(c0.end_byte).unwrap();
        let boundary = c0.end_byte;
        assert!(c1.end_byte > boundary);
        assert_eq!(doc.cached_chunk_count(), 2);

        // Case 1: Truncate right at chunk boundary (`boundary`)
        std::fs::write(&path, &initial[..boundary as usize]).unwrap();
        let after_boundary = doc.load_chunk_starting_at(boundary).unwrap();
        assert_eq!(doc.total_bytes(), boundary);
        assert_eq!(after_boundary.start_byte, boundary);
        assert_eq!(after_boundary.end_byte, boundary);
        assert!(after_boundary.lines.is_empty());
        // Chunk 1 past boundary was evicted, chunk 0 remains valid!
        assert_eq!(doc.cached_chunk_count(), 1);

        // Case 2: Truncate mid-chunk (half of chunk 0)
        let mid = (boundary / 2) as usize;
        std::fs::write(&path, &initial[..mid]).unwrap();
        let reloaded_c0 = doc.load_chunk_starting_at(0).unwrap();
        assert_eq!(doc.total_bytes(), mid as u64);
        assert_eq!(reloaded_c0.end_byte, mid as u64);
        assert!(reloaded_c0.end_byte < boundary);

        // Case 3: Truncate to 0 bytes
        std::fs::write(&path, b"").unwrap();
        let empty = doc.load_chunk_starting_at(0).unwrap();
        assert_eq!(doc.total_bytes(), 0);
        assert_eq!(doc.cached_chunk_count(), 0);
        assert!(empty.lines.is_empty());

        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_replace_by_rename_reopens_new_file_and_recovers_from_transient_unreadable_state() {
        use std::os::unix::fs::PermissionsExt;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_atomic_replace_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chapter.txt");
        let tmp_path = dir.join("chapter.txt.tmp");

        // Open a 19,000-byte local TXT file and cache its first chunk
        let original = "A".repeat(19_000);
        std::fs::write(&path, &original).unwrap();
        let mut doc = LazyTextDocument::open(
            TextSource::from_file(&path).unwrap(),
            TextEncodingPreference::Auto,
        )
        .unwrap();
        let c0 = doc.load_chunk_starting_at(0).unwrap();
        assert_eq!(doc.total_bytes(), 19_000);
        assert_eq!(c0.end_byte, 19_000);

        // Simulate a transient unreadable replacement (chmod 000 tmp renamed over path):
        // refresh must NOT panic and must keep serving the old handle until readable again!
        let locked_tmp = dir.join("locked.tmp");
        std::fs::write(&locked_tmp, b"unreadable temp").unwrap();
        std::fs::set_permissions(&locked_tmp, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::rename(&locked_tmp, &path).unwrap();

        let transient = doc.refresh_backing();
        assert!(!transient.replaced);
        assert_eq!(transient.total_bytes, 19_000);

        // Restore readability & perform normal atomic temp-write + rename to a 19-byte file!
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
        let replaced_body = b"19-byte replacement";
        assert_eq!(replaced_body.len(), 19);
        std::fs::write(&tmp_path, replaced_body).unwrap();
        std::fs::rename(&tmp_path, &path).unwrap();

        let outcome = doc.refresh_backing();
        assert!(outcome.replaced, "atomic rename replacement must be detected via inode change");
        assert_eq!(outcome.total_bytes, 19);
        assert_eq!(doc.total_bytes(), 19);
        assert_eq!(doc.cached_chunk_count(), 0, "stale chunks must be cleared on replacement");

        let reloaded = doc.load_chunk_starting_at(0).unwrap();
        assert_eq!(reloaded.end_byte, 19);
        assert_eq!(reloaded.lines.len(), 1);
        assert_eq!(reloaded.lines[0].text, "19-byte replacement");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
