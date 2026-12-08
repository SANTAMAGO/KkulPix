# KkulPix (꿀픽스)

> **Ultra-fast, ad-free native image, RAW, animation, comic archive, and Korean web-novel text viewer for Apple Silicon macOS — built in Rust with Metal (`wgpu`).**

[English](README.md) | [한국어](README.ko.md) | [日本語](README.ja.md)

---

## Highlights

- **Apple Silicon Native & Zero Ads**
  - Built in Rust using `winit` + `wgpu` (Metal GPU) + `egui` + `objc2`, delivering instant startup, < 0.5% idle CPU, HiDPI/Retina sharpness, and zero ads or telemetry.
- **Wide Format Support (Still, RAW, Vector, HDR, Creative & Animated)**
  - **Standard & Modern**: JPEG (`zune-jpeg` ARM64 NEON SIMD), PNG, APNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM, QOI, DDS
  - **Next-Gen & Apple Native**: HEIC / HEIF / HIF, AVIF, Animated AVIF (`avis`), JPEG XL (`jxl`, macOS 14+ ImageIO + pure-Rust `jxl-oxide` fallback)
  - **HDR & Vector**: OpenEXR (`exr`) & Radiance HDR (`hdr`) with real-time ACES filmic tone-mapping, SVG / SVGZ (`resvg`)
  - **Illustration & Design**: Photoshop (`psd`), Clip Studio Paint (`clip` embedded high-res preview via in-memory SQLite)
  - **Camera RAW**: DNG, CR2, CR3, CRW, NEF, NRW, ARW, SRF, SR2, ORF, RW2, RAF, PEF, IIQ, 3FR, RWL (via macOS `ImageIO`)
  - **Multi-Frame Animations**: Animated AVIF, Animated GIF, Animated WebP, APNG, HEICS with Play/Pause (`P`) and frame stepping (`,` / `.`)
- **Direct Archive Viewing (Zero Extraction to Disk)**
  - Open **ZIP / CBZ**, **RAR / CBR**, **7Z / CB7**, and **TAR / CBT** directly in RAM without unpacking temporary files — supporting both comic/image archives and multi-chapter text/web-novel archives.
  - Press **`Enter`** inside an image archive (or **`L`** in Text Viewer) to open the searchable internal list and jump directly to any page or chapter.
- **Built-In Korean Web-Novel Text Viewer**
  - **Auto Encoding Detection**: Automatically detects **UTF-8 (with/without BOM)**, **CP949**, **EUC-KR**, and **UTF-16 LE/BE**, with instant live encoding override (`T`) and CP949 filename fallback for Korean Windows ZIP archives.
  - **Direct Text Reading Inside Archives**: Open `.txt`, `.text`, `.md`, `.log`, `.nfo` files directly from folders or ZIP / RAR / 7Z / TAR archives (even novel archives containing a cover image + chapters).
  - **Natural Chapter Sorting**: Orders chapter filenames naturally (`1화.txt` → `2화.txt` → `10화.txt`).
  - **Two Reading Modes (`M`)**: Switch instantly between clean line-aligned **Paged Mode** and smooth **Continuous Scroll Mode**.
  - **Custom Typography & Themes (`T`)**: Native macOS Korean fonts (**Apple SD Gothic Neo**, **AppleMyungjo Serif**, **SF Mono**), real-time **font size**, **letter spacing (자간)**, **line height (행간)**, **horizontal/vertical margins (여백)**, **max column width**, and **Dark / Sepia / Light / OLED** themes — all saved automatically.
  - **Lazy Loading for Large TXT Files**: Reads only a 64 KiB sample on open and streams newline-aligned 64 KiB chunks on demand with a bounded LRU cache (~1.5 MiB), so 100 MB+ single-file novels open and seek instantaneously.
  - **Auto-Save Last Reading Position**: Automatically saves and restores both active chapter and exact byte offset on chapter switch, exit, or archive reopen, alongside manual bookmarks (`B` / `F3`).
- **Smart Two-Page View & Continuous Webtoon Scroll**
  - **Two-Page Spread**: Left-to-Right (`7`) and Right-to-Left / Manga (`6`), with smart wide-spread detection, cover-page single option, `±1` pairing shift (`Shift + ← / →`), and persistent layout preferences.
  - **Webtoon Mode (`3`)**: Smooth virtualized vertical strip scrolling across consecutive pages.
- **Per-Monitor ICC / ICM Color Management (`C`)**
  - Reads the active macOS display's ICC profile (`NSScreen::colorSpace()`) and automatically re-calibrates when dragging the window across monitors (e.g., MacBook Liquid Retina Display P3 ↔ external sRGB/wide-gamut display).
  - Supports embedded ICC profiles via `moxcms` and Apple CoreGraphics ColorSync, with live toggle (`C`) and Image/Display ICC info in the `Tab` overlay.
- **AI Generation Prompt Viewer (`Tab`)**
  - Automatically parses and displays embedded prompts & generation parameters from **Stable Diffusion (A1111 / Forge)**, **ComfyUI**, and **NovelAI** images, with one-click **Copy** buttons.
- **EXIF Metadata & Apple Maps GPS**
  - Press **`Tab`** to inspect camera, lens, shutter, aperture, ISO, ICC color profiles, and clickable GPS coordinates opening in Apple Maps.
- **GPU Real-Time Resampling & Transforms**
  - Metal WGSL shaders for **Nearest**, **Bilinear**, **Bicubic**, and **Lanczos3** (`S`), plus lossless 90° rotation, horizontal/vertical flip, EXIF auto-rotate, and color inversion.
- **Built-In File Manager (`F`), Bookmarks & Persistence**
  - Fast thumbnail browser with natural sorting, Rename (`F2`), Move to macOS Trash (`Delete` / `Cmd+Backspace`), and Reveal in Finder (`Shift+Cmd+R`).
  - Automatic last-read bookmarking on exit/switch, manual pinned bookmarks (`B` / `F3`), and persistent window dimensions & view modes.

---

## Installation

### Requirements
- **macOS 13.0 (Ventura) or later** (macOS 14+ recommended for native JXL & AVIF hardware acceleration)
- **Apple Silicon** (`arm64`: M1 / M2 / M3 / M4)

### Option 1: Install from `.dmg`
1. Download the latest published Apple Silicon DMG from [GitHub Releases](https://github.com/SANTAMAGO/KkulPix/releases) (latest published release: [KkulPix v0.1.4 DMG](https://github.com/SANTAMAGO/KkulPix/releases/download/v0.1.4/KkulPix-0.1.4-arm64.dmg); for `v0.2.0` builds from this branch, use Option 2 below).
2. Double-click the `.dmg` and drag **`KkulPix.app`** into **`Applications`**.
3. Local builds created by `./bundle/build-dmg.sh` use ad-hoc signing for personal use. For public distribution to other macOS users, sign `KkulPix.app` with an Apple **Developer ID Application** certificate and notarize the DMG via Apple Notary (`xcrun notarytool`).

### Option 2: Build from Source (Rust)
```bash
git clone https://github.com/SANTAMAGO/KkulPix.git
cd KkulPix

# Run directly
cargo run --release -- /path/to/image-or-archive

# Fetch the locked dependencies before the offline packaging build
cargo fetch --locked

# Build KkulPix.app and the local DMG
./bundle/build-dmg.sh
```
The local build creates `dist/KkulPix.app` and `dist/KkulPix-0.2.0-arm64.dmg` on your Mac. The `dist/` directory is created by the build and is excluded from Git.

---

## Keyboard Shortcuts

### Navigation & Layout
| Shortcut | Action |
| :--- | :--- |
| `Space` / `→` / `↓` / `PgDn` / `Wheel Down` | Next image / spread (or scroll down in Webtoon mode) |
| `Backspace` / `←` / `↑` / `PgUp` / `Wheel Up` | Previous image / spread (or scroll up in Webtoon mode) |
| `Cmd + PgDn` / `Cmd + PgUp` | Jump forward / backward 10 pages |
| `Home` / `End` | First / last image |
| `[` / `]` | Previous / next sibling folder or archive |
| `2` | Toggle Single Page ↔ Two-Page mode |
| `7` / `6` | Two-Page Left→Right / Right→Left (Manga) |
| `3` | Webtoon continuous vertical scroll mode |
| `Shift + →` / `Shift + ←` | Shift two-page pairing by ±1 page |

### Zoom, Transforms, Color & Animation
| Shortcut | Action |
| :--- | :--- |
| `1` / `9` | Fit to Window |
| `8` | Fit to Width |
| `0` / Double-Click | Toggle 100% Original Size ↔ Fit |
| `+` / `-` / `Cmd + Wheel` / Pinch | Zoom In / Out |
| `Cmd + K` | Lock / Unlock Zoom across images |
| `Cmd + R` / `Cmd + L` | Rotate 90° CW / CCW |
| `Cmd + M` / `Cmd + F` | Flip Horizontal / Vertical |
| `S` | Cycle GPU Filter (`Nearest` → `Bilinear` → `Bicubic` → `Lanczos3`) |
| `C` | Toggle Per-Monitor ICC Color Management |
| `I` / `E` | Invert Colors / Toggle EXIF Auto-Rotate |
| `P` / `,` / `.` | Play·Pause / Prev Frame / Next Frame (Animations) |

### Text Viewer (Web-Novel Reader)
| Shortcut | Action |
| :--- | :--- |
| `Space` / `→` / `↓` / `PgDn` / `Wheel Down` | Next page (auto-advances to next chapter at EOF) or scroll down |
| `Backspace` / `←` / `↑` / `PgUp` / `Wheel Up` | Previous page or scroll up |
| `]` / `Shift + →` / `[` / `Shift + ←` | Next / Previous chapter (`1화` ↔ `2화` ↔ `10화`) |
| `M` | Toggle Paged Mode ↔ Continuous Scroll Mode |
| `T` | Open / Close Typography, Margins, Theme & Encoding Settings |
| `Cmd + =` / `Cmd + -` / `Cmd + Wheel` | Increase / Decrease font size |
| `L` | Open searchable Chapter List |
| `V` | Switch between Text Viewer and Image Viewer in mixed archives/folders (e.g., cover + novel ZIP) |
| `H` / `Enter` | Toggle Distraction-Free UI Hide |
| `B` / `F3` | Pin exact chapter + byte-offset Bookmark / Open Bookmarks Panel |
| `F` / `Esc` | Return to File Manager (auto-saves exact reading position) |

### Overlays, Bookmarks & File Manager
| Shortcut | Action |
| :--- | :--- |
| `Enter` | Open Archive Image List (in archive) / Toggle Hide UI (in folder) |
| `Tab` | Toggle EXIF, ICC Profile & AI Prompt Overlay |
| `F` | Toggle Built-In File Manager |
| `B` / `F3` | Pin Bookmark / Open Bookmarks & Last Read Panel |
| `Cmd + O` | Open Image or Archive dialog |
| `Shift + Cmd + R` | Reveal in Finder |
| `Delete` / `Cmd + Backspace` | Move current file to macOS Trash |
| `F2` (File Manager) | Rename selected file |
| `Cmd + Enter` / `F11` / Middle-Click | Toggle Fullscreen |
| `Esc` / `Cmd + Q` | Close overlay or Quit (auto-saves position & window size) |

---

## Architecture

```
KkulPix/
├── Cargo.toml                  # Rust Edition 2024 workspace
├── crates/
│   ├── hv-core                 # ViewState, AppConfig, BookmarkStore, D4 transforms, types
│   ├── hv-vfs                  # Bounded local file I/O + ZIP/RAR/7Z/TAR virtual filesystem & navigator
│   ├── hv-decoder              # zune-jpeg SIMD, ImageIO, resvg, psd, jxl-oxide, .clip, AI prompts, moxcms ICC
│   ├── hv-text                 # CP949/EUC-KR/UTF-8/UTF-16 auto-detector + lazy chunked TXT document engine
│   ├── hv-cache                # Rayon N±k prefetcher + memory-bounded LRU RAM cache
│   ├── hv-renderer             # wgpu Metal renderer + WGSL Nearest/Bilinear/Bicubic/Lanczos3 shaders
│   ├── hv-platform-macos       # objc2 AppKit NSScreen ICC, NSWorkspace Finder, NSFileManager Trash
│   └── hv-app                  # winit + egui Dark Studio UI, File Manager, Webtoon, Text Viewer, Bookmarks (bin: kkulpix)
└── bundle/
    ├── Info.plist              # macOS bundle metadata & document associations
    ├── AppIcon.icns            # Multi-resolution KkulPix icon
    ├── build-app.sh            # Build & ad-hoc sign dist/KkulPix.app
    └── build-dmg.sh            # Package compressed dist/KkulPix-0.2.0-arm64.dmg
```

## License

MIT License.
