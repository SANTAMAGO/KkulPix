use std::path::Path;

/// File extensions supported by the hybrid image decoder pipeline.
pub const SUPPORTED_IMAGE_EXTENSIONS: &[&str] = &[
    // Standard raster formats
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "webp", "gif", "bmp", "tif", "tiff", "tga", "ico",
    "pnm", "pbm", "pgm", "ppm", "qoi", "dds",
    // Next-gen, HDR, vector & artwork formats
    "heic", "heif", "hif", "avif", "avis", "jxl", "exr", "hdr", "svg", "svgz", "psd", "clip",
    // Camera RAW formats (decoded via macOS ImageIO)
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "orf", "rw2", "raf", "pef",
    "iiq", "3fr", "rwl",
];

/// Archive extensions supported for direct zero-extraction viewing.
pub const SUPPORTED_ARCHIVE_EXTENSIONS: &[&str] = &[
    "zip", "cbz", "rar", "cbr", "7z", "cb7", "tar", "cbt",
];

/// Text / web-novel file extensions supported by the built-in Text Viewer.
pub const SUPPORTED_TEXT_EXTENSIONS: &[&str] = &[
    "txt", "text", "md", "markdown", "log", "nfo",
];

/// PDF document file extensions supported by the built-in macOS PDFKit reader.
pub const SUPPORTED_PDF_EXTENSIONS: &[&str] = &["pdf"];

/// Returns true if the given path has a supported image file extension (case-insensitive).
pub fn is_supported_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_IMAGE_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Returns true if the given path has a supported archive file extension (case-insensitive).
pub fn is_supported_archive(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_ARCHIVE_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Returns true if the given path has a supported text file extension (case-insensitive).
pub fn is_supported_text(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_TEXT_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Returns true if the given path has a supported PDF extension (case-insensitive).
pub fn is_supported_pdf(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_PDF_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

fn is_visible_archive_path(entry_name: &str) -> Option<String> {
    let normalized = entry_name.replace('\\', "/");
    if normalized.ends_with('/') {
        return None;
    }
    for segment in normalized.split('/') {
        if segment == "__MACOSX" || segment.starts_with('.') {
            return None;
        }
    }
    Some(normalized)
}

/// Returns true if an entry path inside an archive is a valid visible image
/// (filters out macOS `__MACOSX/` metadata and dotfiles like `._image.jpg`).
pub fn is_archive_image_entry(entry_name: &str) -> bool {
    let Some(normalized) = is_visible_archive_path(entry_name) else {
        return false;
    };
    is_supported_image(Path::new(&normalized))
}

/// Returns true if an entry path inside an archive is a valid visible text file
/// (filters out macOS `__MACOSX/` metadata and dotfiles like `._1화.txt`).
pub fn is_archive_text_entry(entry_name: &str) -> bool {
    let Some(normalized) = is_visible_archive_path(entry_name) else {
        return false;
    };
    is_supported_text(Path::new(&normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_checks_are_case_insensitive() {
        assert!(is_supported_image(Path::new("photo.JPG")));
        assert!(is_supported_image(Path::new("/tmp/comic/001.WebP")));
        assert!(is_supported_image(Path::new("sprite.png")));
        assert!(!is_supported_image(Path::new("notes.txt")));
        assert!(!is_supported_image(Path::new("no_extension")));

        assert!(is_supported_archive(Path::new("vol01.ZIP")));
        assert!(is_supported_archive(Path::new("manga.cbz")));
        assert!(is_supported_archive(Path::new("book.RAR")));
        assert!(is_supported_archive(Path::new("book.cbr")));
        assert!(is_supported_archive(Path::new("pack.7z")));
        assert!(is_supported_archive(Path::new("pack.tar")));
        assert!(!is_supported_archive(Path::new("photo.jpg")));

        assert!(is_supported_pdf(Path::new("novel.pdf")));
        assert!(is_supported_pdf(Path::new("DOC.PDF")));
        assert!(is_supported_pdf(Path::new("/tmp/book/Ch1.PdF")));
        assert!(!is_supported_pdf(Path::new("novel.txt")));
    }

    #[test]
    fn archive_entry_filter_ignores_macos_metadata() {
        assert!(is_archive_image_entry("ch01/001.jpg"));
        assert!(is_archive_image_entry("002.PNG"));
        assert!(!is_archive_image_entry("__MACOSX/ch01/._001.jpg"));
        assert!(!is_archive_image_entry("._001.jpg"));
        assert!(!is_archive_image_entry("ch01/"));
        assert!(!is_archive_image_entry("ch01/readme.txt"));
    }
}
