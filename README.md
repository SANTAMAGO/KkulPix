<div align="center">

# HoneyView for macOS

**Ultra-fast native image & comic archive viewer for Apple Silicon macOS — written in Rust**

[English](README.md) | [한국어](README.ko.md) | [日本語](README.ja.md)

</div>

---

Inspired by Bandisoft Honeyview, **HoneyView for macOS** combines Rust SIMD image decoding (`zune-jpeg` ARM64 NEON), **Metal GPU custom WGSL resampling shaders** (`wgpu`), an event-driven zero-idle-CPU rendering loop (`winit` + `egui`), and native macOS system integration (`objc2`).

## Key Features

- **Blazing-Fast Viewing & Prefetching**
  - Multi-threaded `N±4` priority background decoding with memory-bounded LRU RAM cache and Metal VRAM texture LRU cache (up to 8 hot textures) for sub-millisecond page turns.
  - Custom Metal/WGSL shader supporting real-time **`Nearest`**, **`Bilinear`**, **`Bicubic`**, and **`Lanczos3`** resampling, EXIF auto-rotation, manual rotation/flip, color inversion, gamma, and Retina HiDPI 1:1 pixel accuracy.
  - Event-driven redraw (`ControlFlow::Wait`) for minimal idle CPU and battery usage.
- **Direct Archive Viewing (Zero Disk Extraction)**
  - Browse and read images sequentially inside **ZIP / CBZ**, **RAR / CBR** (RAR4 & RAR5), **7Z / CB7**, and **TAR / CBT** archives directly from memory streams.
  - Natural sorting (`1.jpg → 2.jpg → 10.jpg`) while filtering out macOS `__MACOSX/` and `._*` junk files.
  - Press **`Enter`** inside an archive to open the internal image list, filter by filename/page, and jump to any page instantly.
  - Press **`[` / `]`** to switch directly to the previous/next folder or archive in the same directory.
- **Smart Two-Page View (Comics & Manga)**
  - **Left → Right (`7`)**, **Right → Left / Manga (`6`)**, and **1P ↔ 2P toggle (`2`)**.
  - Automatic height normalization, **automatic single-page display for wide landscape spreads**, optional **cover-page-alone (`Cover`)** mode, and **±1 page shift (`Shift + ← / →`)** for misaligned spreads.
  - Selected layout mode (`1P` / `2P L→R` / `2P R→L`) and `Cover` preference are persisted automatically across launches.
- **Built-In High-Contrast Dark File Manager (`F`)**
  - Responsive thumbnail **Grid** and **List** views with lazy async thumbnail loading (including ZIP/CBZ cover previews), clickable path breadcrumbs, quick `Places` sidebar (`Downloads`, `Pictures`, `Desktop`, `Home`), live filter, and natural/date/size sorting.
  - File management right inside the browser: **Move to macOS Trash (`Delete` / `Cmd+⌫`)**, **Rename (`F2`)**, **Reveal in Finder (`Shift+Cmd+R`)**, and right-click context menu.
- **Bookmarks, Auto-Resume & Persistent Window State**
  - Automatically saves your last reading position (path, page, and container) on exit or container switch, and automatically resumes archives where you left off.
  - Pin manual bookmarks with **`B`** and open the **Bookmarks & Last Read** panel anytime with **`F3`**.
  - Window dimensions (Retina logical size) are automatically saved and restored on next launch.
- **EXIF & GPS Overlay (`Tab`)**
  - View camera model, lens, shutter speed, aperture, ISO, focal length, timestamp, decode time, and click GPS coordinates to open directly in **Apple Maps**.

## Supported Formats

| Category | Formats |
|---|---|
| **Images** | JPEG (`.jpg`, `.jpeg`, `.jpe`, `.jfif`), PNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM/PBM/PGM/PPM, QOI, DDS |
| **Archives (No Extraction)** | ZIP, CBZ, RAR, CBR, 7Z, CB7, TAR, CBT |

## Installation

### Option 1: macOS `.dmg` Installer (Recommended)

1. Build (or download from Releases) the `.dmg` installer:
   ```bash
   ./bundle/build-dmg.sh
   open dist/HoneyView-0.1.0-arm64.dmg
   ```
2. Drag **`HoneyView.app`** into the **`Applications`** folder.
3. Launch **HoneyView** from Applications or Spotlight.

> **Note (Ad-hoc signed build):** If macOS Gatekeeper prompts on first launch, right-click `HoneyView.app` → **Open**, or run `xattr -cr /Applications/HoneyView.app`.

### Option 2: Build & Run from Source

**Requirements:** macOS 13.0+ (Apple Silicon recommended), Rust `1.95+` (`rustup`), Xcode Command Line Tools (`xcode-select --install`).

```bash
# Run directly on a folder, image, or archive
cargo run --release -- ~/Downloads

# Run workspace unit tests
cargo test --workspace

# Build signed macOS .app bundle only
./bundle/build-app.sh
open dist/HoneyView.app
```

## Keyboard Shortcuts

### Image Viewer

| Action | Shortcut |
|---|---|
| Next / Previous Page | `Space`, `PgDn`, `→`, `↓` / `Backspace`, `PgUp`, `←`, `↑`, Mouse Wheel |
| Shift ±1 Page (Spread Alignment) | `Shift + →` / `Shift + ←` |
| Jump ±10 / First / Last Page | `Cmd + PgDn` / `Cmd + PgUp` / `Home`, `End` |
| Previous / Next Folder or Archive | `[` / `]` |
| Two-Page: Toggle / L→R / R→L | `2` / `7` / `6` |
| 100% / Fit Window / Fit Width | `0` / `1` or `9` / `8` |
| Zoom In / Out / Lock Zoom | `+` / `-` / `Cmd + K` / Trackpad Pinch / `Cmd + Wheel` |
| Rotate CW / CCW / Flip H / Flip V | `Cmd + R` / `Cmd + L` / `Cmd + M` / `Cmd + F` |
| Cycle Resampling Shader | `S` (`Nearest` / `Bilinear` / `Bicubic` / `Lanczos3`) |
| Invert Colors / EXIF Auto-Rotate | `I` / `E` |
| Archive Image List / Hide UI | `Enter` (Archive: Image List, Folder: Hide UI), `H` (Hide UI) |
| Toggle File Manager | `F` |
| Pin Bookmark / Bookmarks Panel | `B` / `F3` |
| EXIF & GPS Overlay | `Tab` |
| Fullscreen | `Cmd + Enter`, `Ctrl + Cmd + F`, `F11`, Middle-Click |
| Open File / Reveal in Finder / Trash | `Cmd + O` / `Shift + Cmd + R` / `Delete`, `Cmd + Backspace` |
| Quit | `ESC`, `Cmd + W`, `Cmd + Q` |

### File Manager (`F`)

| Action | Shortcut |
|---|---|
| Navigate Selection | `↑`, `↓`, `←`, `→` |
| Open Folder / Archive / Image | `Enter`, `Space`, Double-Click |
| Parent Folder | `Backspace` |
| Move Selected to Trash | `Delete`, `Cmd + Backspace`, Right-Click Menu |
| Rename Selected | `F2`, Right-Click Menu |
| Reveal in Finder | `Shift + Cmd + R`, Right-Click Menu |
| Bookmarks & Last Read | `F3` |
| Return to Viewer | `F`, `ESC` |

## Architecture (Cargo Workspace)

```text
Honeyview-mac/
├── Cargo.toml                  # Workspace manifest
├── crates/
│   ├── hv-core/                # Shared types, D4 transform math, ViewState, AppConfig, BookmarkStore
│   ├── hv-vfs/                 # ImageContainer trait, FolderContainer (mmap), ArchiveContainer (ZIP/RAR/7Z/TAR), Browser & Natural Sort
│   ├── hv-decoder/             # zune-jpeg SIMD fast path, image crate fallback, EXIF/GPS parser, thumbnail generator
│   ├── hv-cache/               # Multi-threaded priority prefetch scheduler & memory-bounded LRU cache
│   ├── hv-renderer/            # wgpu Metal renderer, WGSL resampling shaders (Bicubic/Lanczos3), dual-page pipeline, egui-wgpu
│   ├── hv-platform-macos/      # objc2 macOS integration (NSOpenPanel, NSWorkspace Finder/Maps, NSFileManager Trash)
│   └── hv-app/                 # Main binary, winit event loop, File Manager, overlays & high-contrast Dark Studio UI
└── bundle/
    ├── Info.plist              # macOS bundle metadata & document type associations
    ├── AppIcon.icns            # Multi-resolution macOS app icon
    ├── build-app.sh            # Build & ad-hoc sign dist/HoneyView.app
    └── build-dmg.sh            # Build drag-to-Applications dist/HoneyView-*.dmg
```

## License

MIT License
