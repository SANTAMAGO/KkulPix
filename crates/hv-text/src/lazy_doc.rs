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
use std::path::{Path, PathBuf};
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

/// Backing raw data source for a lazy text document.
pub enum TextSource {
    /// Local file opened on demand via `File::seek` (never loads entire file into RAM).
    File {
        path: PathBuf,
        file: Mutex<File>,
        total_bytes: u64,
    },
    /// In-memory raw bytes (e.g. extracted bounded entry from ZIP/RAR/7Z/TAR), still decoded lazily
    /// in 64 KiB chunks so huge archive TXT files never allocate a giant UTF-8 string + layout all at once.
    Memory(Arc<Vec<u8>>),
}

impl TextSource {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, TextError> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        let total_bytes = file.metadata()?.len();
        Ok(Self::File {
            path,
            file: Mutex::new(file),
            total_bytes,
        })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::Memory(Arc::new(bytes))
    }

    pub fn total_bytes(&self) -> u64 {
        match self {
            Self::File { total_bytes, .. } => *total_bytes,
            Self::Memory(buf) => buf.len() as u64,
        }
    }

    fn read_range(&self, start: u64, max_len: usize) -> Result<Vec<u8>, TextError> {
        let total = self.total_bytes();
        if start >= total || max_len == 0 {
            return Ok(Vec::new());
        }
        let to_read = ((total - start) as usize).min(max_len);
        match self {
            Self::File { file, .. } => {
                let mut guard = file.lock().unwrap_or_else(|e| e.into_inner());
                guard.seek(SeekFrom::Start(start))?;
                let mut buf = Vec::with_capacity(to_read.min(MAX_CHUNK_BYTES));
                (&mut *guard).take(to_read as u64).read_to_end(&mut buf)?;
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
        let total = self.total_bytes();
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
        if let Some(after_nl) = find_last_newline_end(&raw, self.active_encoding) {
            Ok(scan_start + after_nl as u64)
        } else if scan_start == start_min {
            Ok(start_min)
        } else {
            // Very long line (> 16 KiB): snap safely to a character boundary near `target`
            let safe_len = snap_end_to_char_boundary(&raw, self.active_encoding);
            Ok((scan_start + safe_len as u64).max(start_min))
        }
    }

    /// Loads (or returns cached) a newline-aligned decoded chunk starting at `start_byte`.
    pub fn load_chunk_starting_at(&mut self, start_byte: u64) -> Result<Arc<TextChunk>, TextError> {
        let total = self.total_bytes();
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
        let at_eof = start + raw.len() as u64 >= total;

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
                }
                if start + raw.len() as u64 >= total {
                    raw.len()
                } else if let Some(nl_end) = find_first_newline_end(&raw, self.active_encoding) {
                    nl_end
                } else {
                    snap_end_to_char_boundary(&raw, self.active_encoding).max(1)
                }
            }
        };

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
        let start_min = self.content_start_byte();
        let end = end_byte.min(self.total_bytes());
        if end <= start_min {
            return Ok(None);
        }

        let mut raw_start = end.saturating_sub(CHUNK_TARGET_BYTES as u64).max(start_min);
        if self.active_encoding.is_utf16() && !raw_start.saturating_sub(start_min).is_multiple_of(2)
        {
            raw_start = raw_start.saturating_sub(1).max(start_min);
        }

        let raw = self.source.read_range(raw_start, (end - raw_start) as usize)?;
        let aligned_start = if raw_start == start_min {
            start_min
        } else if let Some(nl_end) = find_first_newline_end(&raw, self.active_encoding) {
            if raw_start + (nl_end as u64) < end {
                raw_start + nl_end as u64
            } else {
                raw_start
            }
        } else {
            // Long line without newline: align safely forward from `raw_start`
            raw_start
        };

        if let Some(cached) = self.chunk_cache.get(&aligned_start)
            && cached.end_byte == end
        {
            return Ok(Some(Arc::clone(cached)));
        }

        let offset_in_raw = (aligned_start - raw_start) as usize;
        let slice = &raw[offset_in_raw..];
        let lines = split_and_decode_lines(slice, aligned_start, self.active_encoding);
        let chunk = Arc::new(TextChunk {
            start_byte: aligned_start,
            end_byte: end,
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

/// Snaps the end of a newline-less byte slice to a clean multibyte character boundary.
fn snap_end_to_char_boundary(raw: &[u8], enc: DetectedEncoding) -> usize {
    let len = raw.len();
    if len == 0 {
        return 0;
    }
    match enc {
        DetectedEncoding::Utf16Le | DetectedEncoding::Utf16Be => len & !1,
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
}
