use hv_core::{ContainerKind, ImageEntry};
use std::io::Read;
use std::path::Path;
use thiserror::Error;

/// Default maximum uncompressed size for a single image file or archive entry (256 MiB).
pub const DEFAULT_MAX_ENTRY_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum uncompressed size for ZIP cover thumbnail probing (32 MiB).
pub const DEFAULT_MAX_COVER_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("Path does not exist: {0}")]
    NotFound(String),
    #[error("No supported images found in {0}")]
    EmptyContainer(String),
    #[error("Image index {0} is out of bounds")]
    IndexOutOfBounds(usize),
    #[error("Entry '{label}' exceeds maximum allowed size of {limit} bytes")]
    LimitExceeded { label: String, limit: usize },
    #[error("Archive error: {0}")]
    Archive(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Raw image file bytes backed by an owned bounded buffer.
pub enum ImageBytes {
    Owned(Vec<u8>),
}

impl ImageBytes {
    /// Transfers ownership of the underlying byte buffer without copying.
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(v) => v,
        }
    }
}

impl AsRef<[u8]> for ImageBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
        }
    }
}

/// Reads from `reader` into a `Vec<u8>` while strictly enforcing `max_bytes`.
/// Checks `hint_size` before allocation and stops streaming immediately if `max_bytes` is exceeded.
pub(crate) fn read_bounded<R: Read + ?Sized>(
    reader: &mut R,
    max_bytes: usize,
    hint_size: Option<u64>,
    label: &str,
) -> Result<Vec<u8>, VfsError> {
    if let Some(hint) = hint_size
        && hint > max_bytes as u64
    {
        return Err(VfsError::LimitExceeded {
            label: label.to_string(),
            limit: max_bytes,
        });
    }

    let cap = hint_size
        .map(|h| (h as usize).min(max_bytes).min(8 * 1024 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    let take_limit = (max_bytes as u64).saturating_add(1);
    reader.take(take_limit).read_to_end(&mut buf)?;

    if buf.len() > max_bytes {
        return Err(VfsError::LimitExceeded {
            label: label.to_string(),
            limit: max_bytes,
        });
    }

    Ok(buf)
}

/// Unified container abstraction for local folders and archive files (ZIP/7Z/TAR/RAR).
pub trait ImageContainer: Send + Sync {
    fn kind(&self) -> ContainerKind;
    fn root_path(&self) -> &Path;
    fn display_name(&self) -> String;
    fn entries(&self) -> &[ImageEntry];
    fn read_bytes(&self, index: usize) -> Result<ImageBytes, VfsError>;

    /// Stable container-internal identity for `index` that survives filename-encoding changes
    /// and re-sorting (e.g. ZIP central-directory index + raw-name/body CRC32 + size).
    fn stable_entry_id(&self, _index: usize) -> Option<&str> {
        None
    }

    /// Resolves the current sorted display index matching `entry_id`, if supported by this container.
    fn index_of_stable_entry_id(&self, _entry_id: &str) -> Option<usize> {
        None
    }

    /// Resolves a legacy bookmark entry name (without `stable_entry_id`) against all supported
    /// filename interpretations of this container, returning unique `(display_index, stable_id)`
    /// candidates deduplicated by `stable_id`.
    fn find_legacy_entry_candidates(&self, _entry_name: &str) -> Vec<(usize, String)> {
        Vec::new()
    }

    fn len(&self) -> usize {
        self.entries().len()
    }

    fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }
}
