pub mod archive;
pub mod browser;
pub mod container;
pub mod folder;
pub mod navigator;
pub mod supported;

pub use archive::{
    ArchiveContainer, ArchiveContentKind, ArchiveFormat, DEFAULT_MAX_7Z_MEMORY_LIMIT_KB,
    DEFAULT_MAX_SOLID_BUFFER_BYTES, MAX_ARCHIVE_ENTRIES, read_zip_first_image_bytes,
    read_zip_first_image_bytes_with_limit,
};
pub use browser::{BrowserEntry, BrowserEntryKind, BrowserSort, list_directory};
pub use container::{
    DEFAULT_MAX_COVER_BYTES, DEFAULT_MAX_ENTRY_BYTES, ImageBytes, ImageContainer, VfsError,
};
pub use folder::FolderContainer;
pub use navigator::{
    ContainerDirection, find_adjacent_container, find_adjacent_container_with_encoding,
    find_adjacent_folder,
};
pub use supported::{
    SUPPORTED_ARCHIVE_EXTENSIONS, SUPPORTED_IMAGE_EXTENSIONS, SUPPORTED_PDF_EXTENSIONS,
    SUPPORTED_TEXT_EXTENSIONS, is_archive_image_entry, is_archive_text_entry,
    is_supported_archive, is_supported_image, is_supported_pdf, is_supported_text,
};
