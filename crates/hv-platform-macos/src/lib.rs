use std::path::{Path, PathBuf};

/// Opens a native macOS file picker (`NSOpenPanel`) filtered to supported images and archives.
pub fn open_image_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open Image or Archive")
        .add_filter(
            "Images & Archives",
            &[
                "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "tga",
                "ico", "pnm", "qoi", "dds", "zip", "cbz", "rar", "cbr", "7z", "cb7", "tar", "cbt",
            ],
        )
        .pick_file()
}

/// Reveals the specified file or directory in macOS Finder via `NSWorkspace`.
#[cfg(target_os = "macos")]
pub fn reveal_in_finder(path: &Path) {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSArray, NSString, NSURL};

    let Some(path_str) = path.to_str() else {
        return;
    };
    let ns_path = NSString::from_str(path_str);
    let url = NSURL::fileURLWithPath(&ns_path);
    let urls = NSArray::from_retained_slice(&[url]);
    let workspace = NSWorkspace::sharedWorkspace();
    workspace.activateFileViewerSelectingURLs(&urls);
}

#[cfg(not(target_os = "macos"))]
pub fn reveal_in_finder(_path: &Path) {}

/// Moves the specified file to the macOS Trash using `NSFileManager`.
#[cfg(target_os = "macos")]
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    let path_str = path
        .to_str()
        .ok_or_else(|| "Invalid UTF-8 path".to_string())?;
    let ns_path = NSString::from_str(path_str);
    let url = NSURL::fileURLWithPath(&ns_path);
    let manager = NSFileManager::defaultManager();
    manager
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|err| err.localizedDescription().to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn move_to_trash(_path: &Path) -> Result<(), String> {
    Err("Trash is only implemented on macOS".to_string())
}

/// Opens a GPS coordinate in Apple Maps via `NSWorkspace`.
#[cfg(target_os = "macos")]
pub fn open_gps_in_maps(lat: f64, lon: f64) {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let url_str = format!("https://maps.apple.com/?ll={lat:.6},{lon:.6}&q=Photo");
    let ns_str = NSString::from_str(&url_str);
    if let Some(url) = NSURL::URLWithString(&ns_str) {
        let workspace = NSWorkspace::sharedWorkspace();
        workspace.openURL(&url);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn open_gps_in_maps(_lat: f64, _lon: f64) {}
