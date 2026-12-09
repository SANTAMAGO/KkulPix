# KkulPix (꿀픽스)

> **Ultra-fast, ad-free native image, RAW, animation, comic archive, PDF, and CJK/Korean web-novel text viewer for Apple Silicon macOS — built in Rust with Metal (`wgpu`) and Apple PDFKit.**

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
- **Built-In Korean Web-Novel Text Viewer (`v0.2.0`)**
  - **Auto Encoding Detection & Overrides**: Automatically detects **UTF-8 (with/without BOM)**, **CP949**, **EUC-KR**, and **UTF-16 LE/BE** with live manual override (`T`), plus an independent **ZIP Filename Encoding** selector (`Auto` / `CP949` / `CP437`) for legacy non-UTF-8 ZIP archives.
  - **Direct Text Reading & Mixed Archive Switching (`V`)**: Open `.txt`, `.text`, `.md`, `.log`, `.nfo` files directly from folders or ZIP / RAR / 7Z / TAR archives, and toggle seamlessly between cover/illustrations and text chapters with **`V`**.
  - **Natural Chapter Sorting**: Orders chapter filenames naturally (`1화.txt` → `2화.txt` → `10화.txt`) with a searchable chapter picker (`L`).
  - **Two Reading Modes (`M`)**: Switch instantly between clean line-aligned **Paged Mode** and smooth **Continuous Scroll Mode**.
  - **Custom Typography & Themes (`T`)**: Native macOS Korean fonts (**Apple SD Gothic Neo**, **AppleMyungjo Serif**, **SF Mono**), real-time **font size**, **letter spacing (자간)**, **line height (행간)**, **horizontal/vertical margins (여백)**, **max column width**, and **Dark / Sepia / Light / OLED** themes — all saved automatically.
  - **Lazy Loading for Large TXT Files**: Reads only a 64 KiB sample on open and streams newline-aligned 64 KiB chunks on demand with a bounded LRU cache (~1.5 MiB) and dynamic EOF tracking, so 100 MB+ single-file novels open and seek instantaneously.
  - **Pinpoint Reading Position Auto-Save & Bookmarks**: Automatically saves and restores chapter, byte offset, and mid-paragraph row/character anchor (even for newline-less multi-page paragraphs and across window/font resizes), kept separate from image/PDF positions, with legacy ZIP bookmark recovery across filename encodings (`Auto`/`CP949`/`CP437`), alongside manual bookmarks (`B` / `F3`).
- **Native macOS PDF Reading Mode (`PDFKit` · `v0.2.0`)**
  - **Apple PDFKit Native Rendering**: Opens local `.pdf` files lazily by URL from the File Manager (`F`), `Cmd + O`, Finder "Open With" (`com.adobe.pdf`), drag-and-drop, or CLI args — preserving embedded/subset fonts, Japanese vertical writing (`縦書き`), CJK glyphs, tables, illustrations, mixed orientations, and Retina zoom sharpness.
  - **Reading Controls, TOC & Non-Blocking Search**: Switch **Paged** ↔ **Continuous Scroll** (`M`), **Fit Page** / **Fit Width** / **Custom Zoom** (independent of TXT font size), browse hierarchical **TOC (`PDFOutline`)**, select & copy text (`Cmd + C`, respecting document `allowsCopying`), and run non-blocking async **`Cmd + F`** search with in-page highlights and scanned-PDF no-text-layer notice.
  - **Password-Protected PDFs & Bookmarks**: Prompts cleanly for encrypted PDF passwords (never logged or saved), recovers gracefully from corrupted PDFs, and saves/restores PDF page & exact `PDFDestination` coordinates independently of image/TXT bookmarks.
- **Dynamic Core Text CJK Font Cascade (`ko` / `ja` / `zh-Hans` / `zh-Hant`)**
  - Resolves macOS system CJK fonts dynamically via Core Text (`CTFontCopyDefaultCascadeListForLanguages`) with exact `.ttc` face indices (zero proprietary Apple fonts bundled), supporting Korean, Japanese, Simplified Chinese, and Traditional Chinese with a user-selectable regional Han-unification priority in UI and Text Viewer.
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

## Text Viewer Guide (Korean Web-Novel Reader)

KkulPix includes a native, distraction-free reader tailored for long-form Korean web novels and multi-chapter text archives:

1. **Opening Text & Mixed Archives**
   - Open any `.txt`, `.text`, `.md`, `.log`, or `.nfo` file from the File Manager (`F`), `Cmd + O`, or drag-and-drop. Sibling chapters in the same folder are indexed automatically in natural order (`1화.txt` → `2화.txt` → `10화.txt`).
   - Open `.zip` / `.cbz`, `.rar` / `.cbr`, `.7z` / `.cb7`, or `.tar` / `.cbt` archives directly without extracting to disk.
   - For mixed archives containing both cover art/illustrations and text chapters (e.g., `표지.png` + `소설.txt`), press **`V`** or click the top-bar switcher button to jump freely between the Text Viewer and Image Viewer; each viewer remembers its own reading position independently.
2. **Body Encoding vs. Legacy ZIP Filename Encoding**
   - **TXT Body Encoding (`T`)**: Auto-detects UTF-8 (BOM / no BOM), CP949, EUC-KR, UTF-16 LE, and UTF-16 BE on a 64 KiB head sample, with one-click manual override when needed.
   - **ZIP Filename Encoding (`Auto` / `CP949` / `CP437`)**: Always prioritizes Info-ZIP Unicode Extra (`0x7075`) and valid UTF-8 names first, then resolves legacy non-UTF-8 ZIP entry bytes according to the selected mode. Change it independently of TXT body encoding from Text Viewer settings (`T`) or the Image Viewer top bar (`ZIP: Auto`) whenever an ambiguous short legacy filename (such as CP949 `똠.txt` or CP437 `créé.txt`) needs an explicit codepage.
3. **Typography, Reading Modes & Large Files**
   - Press **`M`** to toggle **Paged Mode** (clean line-aligned pages with left/right click zones and auto-advance to the next chapter at EOF) and **Continuous Scroll Mode**.
   - Press **`T`** to customize font family (**Apple SD Gothic Neo**, **AppleMyungjo Serif**, **SF Mono**), font size (`Cmd + =` / `Cmd + -` / `Cmd + Wheel`), letter spacing, line height, margins, column width, and **Dark / Sepia / Light / OLED** themes.
   - Local `.txt` files stream lazily in 64 KiB chunks with a bounded LRU cache (~1.5 MiB) and dynamic EOF tracking, keeping memory flat even on 100 MB+ omnibus files and handling external edits cleanly.
4. **Exact Position Persistence & Bookmarks**
   - Reading progress saves the chapter index, line byte offset, and mid-paragraph row/character anchor automatically on page turn, chapter change, mode switch (`V`), or app exit—resuming accurately even inside long single-paragraph chapters or after resizing the window/font.
   - Press **`B`** to pin a manual bookmark and **`F3`** to open the Bookmarks & Last Read panel.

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

### PDF Viewer (`PDFKit`)
| Shortcut | Action |
| :--- | :--- |
| `Space` / `→` / `PgDn` | Next PDF page |
| `Backspace` / `←` / `PgUp` | Previous PDF page |
| `Home` / `End` | First / Last PDF page |
| `M` | Toggle Paged ↔ Continuous Scroll display mode |
| `Cmd + =` / `Cmd + -` / `Cmd + 0` | Zoom In / Zoom Out / Reset to Fit Page (independent of TXT font size) |
| `Cmd + F` / `Cmd + G` / `Shift + Cmd + G` | Async PDF text search / Next match / Previous match |
| `Cmd + C` | Copy selected PDF text (respects document `allowsCopying` permission) |
| `H` | Toggle PDF HUD bars |
| `B` / `F3` | Pin PDF page + destination Bookmark / Open Bookmarks Panel |
| `F` / `Esc` | Close search or return to File Manager (auto-saves exact PDF destination) |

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
│   ├── hv-platform-macos       # objc2 AppKit NSScreen ICC, Core Text CJK cascade, PDFKit PDFView, Finder Open With, Trash
│   └── hv-app                  # winit + egui Dark Studio UI, File Manager, Webtoon, Text Viewer, PDF Viewer, Bookmarks (bin: kkulpix)
└── bundle/
    ├── Info.plist              # macOS bundle metadata & document associations
    ├── AppIcon.icns            # Multi-resolution KkulPix icon
    ├── build-app.sh            # Build & ad-hoc sign dist/KkulPix.app
    └── build-dmg.sh            # Package compressed dist/KkulPix-0.2.0-arm64.dmg
```

## License

MIT License.
