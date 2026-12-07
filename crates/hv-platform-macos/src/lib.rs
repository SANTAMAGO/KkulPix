use std::path::{Path, PathBuf};

/// Opens a native macOS file picker (`NSOpenPanel`) filtered to supported images and archives.
pub fn open_image_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open Image or Archive")
        .add_filter(
            "Images & Archives",
            &[
                "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "tga",
                "ico", "pnm", "qoi", "dds", "heic", "heif", "hif", "avif", "avis", "jxl", "exr",
                "hdr", "svg", "svgz", "psd", "clip", "dng", "cr2", "cr3", "crw", "nef", "nrw",
                "arw", "srf", "sr2", "orf", "rw2", "raf", "pef", "iiq", "3fr", "rwl", "zip",
                "cbz", "rar", "cbr", "7z", "cb7", "tar", "cbt",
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

/// Active monitor's ICC/ICM color profile retrieved from macOS `NSScreen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorColorProfile {
    pub name: String,
    pub icc_bytes: Vec<u8>,
}

/// Queries the ICC color profile of the macOS monitor currently displaying `window`.
/// Automatically detects monitor switches when the user drags the window across displays.
#[cfg(target_os = "macos")]
pub fn current_monitor_color_profile(
    window: &impl raw_window_handle::HasWindowHandle,
) -> Option<MonitorColorProfile> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSScreen, NSView};
    use raw_window_handle::RawWindowHandle;

    let screen = window
        .window_handle()
        .ok()
        .and_then(|handle| match handle.as_raw() {
            RawWindowHandle::AppKit(appkit) => {
                let ns_view_ptr = appkit.ns_view.as_ptr() as *const NSView;
                let ns_view: &NSView = unsafe { &*ns_view_ptr };
                ns_view.window().and_then(|w| w.screen())
            }
            _ => None,
        })
        .or_else(|| {
            let mtm = MainThreadMarker::new()?;
            NSScreen::mainScreen(mtm)
        })?;

    let color_space = screen.colorSpace()?;
    let icc_data = color_space.ICCProfileData()?;
    let icc_bytes = icc_data.to_vec();
    if icc_bytes.is_empty() {
        return None;
    }

    let name = color_space
        .localizedName()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Display ICC".to_string());

    Some(MonitorColorProfile { name, icc_bytes })
}

#[cfg(not(target_os = "macos"))]
pub fn current_monitor_color_profile(
    _window: &impl raw_window_handle::HasWindowHandle,
) -> Option<MonitorColorProfile> {
    None
}
