use hv_core::{ContainerKind, ImageEntry};
use memmap2::Mmap;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("Path does not exist: {0}")]
    NotFound(String),
    #[error("No supported images found in {0}")]
    EmptyContainer(String),
    #[error("Image index {0} is out of bounds")]
    IndexOutOfBounds(usize),
    #[error("Archive error: {0}")]
    Archive(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Raw image file bytes backed by either a zero-copy memory map or an owned buffer.
pub enum ImageBytes {
    Mmap(Mmap),
    Owned(Vec<u8>),
}

impl AsRef<[u8]> for ImageBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Mmap(m) => m.as_ref(),
            Self::Owned(v) => v.as_slice(),
        }
    }
}

/// Unified container abstraction for Phase 1 local folders and Phase 2 archive files (ZIP/7Z/TAR/RAR).
pub trait ImageContainer: Send + Sync {
    fn kind(&self) -> ContainerKind;
    fn root_path(&self) -> &Path;
    fn display_name(&self) -> String;
    fn entries(&self) -> &[ImageEntry];
    fn read_bytes(&self, index: usize) -> Result<ImageBytes, VfsError>;

    fn len(&self) -> usize {
        self.entries().len()
    }

    fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }
}
