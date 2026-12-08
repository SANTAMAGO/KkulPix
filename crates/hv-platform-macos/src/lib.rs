use std::path::{Path, PathBuf};

/// Opens a native macOS file picker (`NSOpenPanel`) filtered to supported images, texts, and archives.
pub fn open_image_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open Image, Text, or Archive")
        .add_filter(
            "Images, Texts & Archives",
            &[
                "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "tga",
                "ico", "pnm", "qoi", "dds", "heic", "heif", "hif", "avif", "avis", "jxl", "exr",
                "hdr", "svg", "svgz", "psd", "clip", "dng", "cr2", "cr3", "crw", "nef", "nrw",
                "arw", "srf", "sr2", "orf", "rw2", "raf", "pef", "iiq", "3fr", "rwl", "txt",
                "text", "md", "markdown", "log", "nfo", "zip", "cbz", "rar", "cbr", "7z", "cb7",
                "tar", "cbt",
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

/// Atomically renames `from` to `to`, failing with `ErrorKind::AlreadyExists` if `to` already exists.
/// On macOS, uses the kernel `renamex_np(..., RENAME_EXCL)` syscall so existing files can never be
/// silently overwritten even under concurrent access.
#[cfg(target_os = "macos")]
pub fn rename_without_overwrite(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::{CString, c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;

    const RENAME_EXCL: c_uint = 0x0000_0004;

    unsafe extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
    }

    let c_from = CString::new(from.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Source path contains interior NUL byte",
        )
    })?;
    let c_to = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Destination path contains interior NUL byte",
        )
    })?;

    let rc = unsafe { renamex_np(c_from.as_ptr(), c_to.as_ptr(), RENAME_EXCL) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
pub fn rename_without_overwrite(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "Destination file already exists",
        ));
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn rename_without_overwrite_preserves_existing_file_and_succeeds_when_free() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kkulpix_rename_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();

        let file_a = dir.join("a.txt");
        let file_b = dir.join("b.txt");
        let file_c = dir.join("c.txt");
        std::fs::write(&file_a, b"original-A").unwrap();
        std::fs::write(&file_b, b"original-B").unwrap();

        // Collision must fail atomically with AlreadyExists and preserve both files untouched.
        let err = rename_without_overwrite(&file_a, &file_b).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&file_a).unwrap(), b"original-A");
        assert_eq!(std::fs::read(&file_b).unwrap(), b"original-B");

        // Non-colliding rename must succeed.
        rename_without_overwrite(&file_a, &file_c).unwrap();
        assert!(!file_a.exists());
        assert_eq!(std::fs::read(&file_c).unwrap(), b"original-A");
        assert_eq!(std::fs::read(&file_b).unwrap(), b"original-B");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
