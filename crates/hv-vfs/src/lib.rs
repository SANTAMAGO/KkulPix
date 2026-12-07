pub mod archive;
pub mod browser;
pub mod container;
pub mod folder;
pub mod navigator;
pub mod supported;

pub use archive::{ArchiveContainer, ArchiveFormat, read_zip_first_image_bytes};
pub use browser::{BrowserEntry, BrowserEntryKind, BrowserSort, list_directory};
pub use container::{ImageBytes, ImageContainer, VfsError};
pub use folder::FolderContainer;
pub use navigator::{ContainerDirection, find_adjacent_container, find_adjacent_folder};
pub use supported::{
    SUPPORTED_ARCHIVE_EXTENSIONS, SUPPORTED_IMAGE_EXTENSIONS, is_archive_image_entry,
    is_supported_archive, is_supported_image,
};
