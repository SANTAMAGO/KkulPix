//! Korean web-novel optimized text engine for KkulPix:
//! - Automatic encoding detection (`UTF-8`, `UTF-8 BOM`, `CP949`, `EUC-KR`, `UTF-16 LE/BE`)
//! - Lossy-safe native macOS `libiconv` CP949/EUC-KR decoding with zero extra crate dependencies
//! - True lazy chunked loading (`LazyTextDocument`) for large TXT files (disk seek + LRU cache)

pub mod encoding;
pub mod lazy_doc;

pub use encoding::{DetectedEncoding, decode_bytes, detect_encoding, encode_for_test_cp949};
pub use lazy_doc::{
    CHUNK_TARGET_BYTES, LazyTextDocument, MAX_CACHED_CHUNKS, RefreshOutcome, TextChunk, TextError,
    TextLine, TextSource,
};
