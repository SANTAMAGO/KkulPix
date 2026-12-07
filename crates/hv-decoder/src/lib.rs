pub mod ai_prompt;
pub mod color_profile;
pub mod exif_parser;
pub mod extra_formats;
#[cfg(target_os = "macos")]
pub mod macos_imageio;

use hv_core::{DecodedImage, ExifOrientation};
use image::{ImageFormat, ImageReader, Limits};
use std::io::Cursor;
use std::time::Instant;
use thiserror::Error;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// Default maximum width or height for decoded images (matches Metal 16K texture limit).
pub const DEFAULT_MAX_IMAGE_DIMENSION: u32 = 16_384;
/// Default maximum pixel count for a single image (128 megapixels).
pub const DEFAULT_MAX_IMAGE_PIXELS: u64 = 128_000_000;
/// Default maximum RGBA8 buffer size for a single image frame (512 MiB).
pub const DEFAULT_MAX_RGBA_BYTES: usize = 512 * 1024 * 1024;
/// Default maximum total RGBA8 memory across all frames of an animation (180 MiB).
pub const DEFAULT_MAX_ANIM_BYTES: usize = 180 * 1024 * 1024;
/// Default maximum number of decoded animation frames.
pub const DEFAULT_MAX_ANIM_FRAMES: usize = 300;
/// Default maximum uncompressed SVG/SVGZ XML document size (16 MiB).
pub const DEFAULT_MAX_SVG_XML_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("Empty image buffer")]
    EmptyBuffer,
    #[error("Unsupported or unrecognized image format")]
    UnsupportedFormat,
    #[error("Image exceeds decode memory/dimension budget: {0}")]
    BudgetExceeded(String),
    #[error("Image decode failed: {0}")]
    DecodeFailed(String),
}

/// Memory and dimension guardrails checked BEFORE allocating pixel buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeBudget {
    pub max_dimension: u32,
    pub max_pixels: u64,
    pub max_rgba_bytes: usize,
    pub max_anim_bytes: usize,
    pub max_anim_frames: usize,
    pub max_svg_xml_bytes: usize,
}

impl Default for DecodeBudget {
    fn default() -> Self {
        Self {
            max_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
            max_pixels: DEFAULT_MAX_IMAGE_PIXELS,
            max_rgba_bytes: DEFAULT_MAX_RGBA_BYTES,
            max_anim_bytes: DEFAULT_MAX_ANIM_BYTES,
            max_anim_frames: DEFAULT_MAX_ANIM_FRAMES,
            max_svg_xml_bytes: DEFAULT_MAX_SVG_XML_BYTES,
        }
    }
}

impl DecodeBudget {
    /// Validates image dimensions against `max_dimension`, `max_pixels`, and `max_rgba_bytes`
    /// and returns the exact RGBA8 byte size when within budget.
    pub fn validate_dimensions(&self, width: u32, height: u32) -> Result<usize, DecodeError> {
        if width == 0 || height == 0 {
            return Err(DecodeError::DecodeFailed(format!(
                "invalid image dimensions {width}x{height}"
            )));
        }
        if width > self.max_dimension || height > self.max_dimension {
            return Err(DecodeError::BudgetExceeded(format!(
                "{width}x{height} exceeds max dimension {}",
                self.max_dimension
            )));
        }
        let pixels = (width as u64).saturating_mul(height as u64);
        if pixels > self.max_pixels {
            return Err(DecodeError::BudgetExceeded(format!(
                "{width}x{height} ({pixels} px) exceeds max pixels {}",
                self.max_pixels
            )));
        }
        let rgba_u64 = pixels.checked_mul(4).ok_or_else(|| {
            DecodeError::BudgetExceeded("RGBA byte size arithmetic overflow".to_string())
        })?;
        let rgba_bytes = usize::try_from(rgba_u64).map_err(|_| {
            DecodeError::BudgetExceeded("RGBA byte size exceeds usize".to_string())
        })?;
        if rgba_bytes > self.max_rgba_bytes {
            return Err(DecodeError::BudgetExceeded(format!(
                "{width}x{height} ({rgba_bytes} bytes) exceeds max RGBA budget {} bytes",
                self.max_rgba_bytes
            )));
        }
        Ok(rgba_bytes)
    }
}

/// Optional parameters governing image decoding, budget guardrails, and per-monitor ICC management.
#[derive(Debug, Clone, Copy)]
pub struct DecodeOptions<'a> {
    pub ext: Option<&'a str>,
    pub monitor_icc: Option<&'a [u8]>,
    pub budget: DecodeBudget,
    pub decode_animation: bool,
}

impl Default for DecodeOptions<'_> {
    fn default() -> Self {
        Self {
            ext: None,
            monitor_icc: None,
            budget: DecodeBudget::default(),
            decode_animation: true,
        }
    }
}

/// Decodes raw image bytes into RGBA8 without a filename extension hint.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    decode_image_with_options(bytes, DecodeOptions::default())
}

/// Decodes raw image bytes into RGBA8 with an optional filename extension hint.
pub fn decode_image_with_ext(bytes: &[u8], ext: Option<&str>) -> Result<DecodedImage, DecodeError> {
    decode_image_with_options(
        bytes,
        DecodeOptions {
            ext,
            ..DecodeOptions::default()
        },
    )
}

/// Decodes raw image bytes into RGBA8 using a tiered hybrid pipeline with strict
/// pre-allocation pixel budgets and optional per-monitor ICC/ICM color management:
/// - Tier 1 (Fast Path): `zune-jpeg` ARM64 NEON SIMD directly to RGBA8 + `moxcms` ICC conversion
/// - Tier 2 (Specialized): Clip Studio Paint (`.clip`), SVG/SVGZ (`resvg` with local file blocking),
///   PSD (macOS `ImageIO` first + panic-isolated Rust fallback), OpenEXR/Radiance HDR (ACES),
///   JXL (`ImageIO` / `jxl-oxide`), and Camera RAW / HEIC / AVIF via macOS `ImageIO`
/// - Tier 3 (General): `image` crate (PNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM, QOI, DDS) + `moxcms`
/// - Tier 4 (Fallback): macOS `ImageIO` catch-all
pub fn decode_image_with_options(
    bytes: &[u8],
    opts: DecodeOptions<'_>,
) -> Result<DecodedImage, DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::EmptyBuffer);
    }

    let ext = opts.ext;
    let monitor_icc = opts.monitor_icc.filter(|icc| !icc.is_empty());
    let budget = opts.budget;
    let decode_anim = opts.decode_animation;

    let start = Instant::now();
    let (exif_orientation, exif) = exif_parser::parse_exif(bytes);
    let ai_info = ai_prompt::parse_ai_metadata(bytes);
    let embedded_icc = color_profile::extract_embedded_icc(bytes);
    let embedded_profile_name = embedded_icc
        .as_deref()
        .and_then(color_profile::icc_profile_description);

    // Tier 1 Fast Path: JPEG magic bytes (SOI marker 0xFF 0xD8 0xFF)
    if is_jpeg(bytes) {
        match decode_jpeg_fast(bytes, budget) {
            Ok((width, height, mut rgba)) => {
                if let Some(dst_icc) = monitor_icc {
                    let _ = color_profile::convert_rgba8_to_monitor_icc(
                        &mut rgba,
                        embedded_icc.as_deref(),
                        dst_icc,
                    );
                }
                return Ok(DecodedImage {
                    width,
                    height,
                    rgba,
                    orientation: exif_orientation,
                    format_name: "JPEG",
                    file_size: bytes.len() as u64,
                    decode_ms: start.elapsed().as_secs_f32() * 1000.0,
                    exif,
                    ai_info,
                    color_profile_name: embedded_profile_name,
                    frame0_delay_ms: 0,
                    extra_frames: Vec::new(),
                });
            }
            Err(err @ DecodeError::BudgetExceeded(_)) => return Err(err),
            Err(_) => {}
        }
    }

    // Multi-frame animation path via macOS ImageIO (Animated AVIF, GIF, WebP, APNG, HEICS)
    #[cfg(target_os = "macos")]
    if decode_anim && is_potentially_animated(bytes, ext) {
        match macos_imageio::decode_with_imageio(bytes, true, monitor_icc, budget) {
            Ok(io_dec) => {
                return Ok(DecodedImage {
                    width: io_dec.width,
                    height: io_dec.height,
                    rgba: io_dec.rgba,
                    orientation: prefer_orientation(exif_orientation, io_dec.orientation),
                    format_name: io_dec.format_name,
                    file_size: bytes.len() as u64,
                    decode_ms: start.elapsed().as_secs_f32() * 1000.0,
                    exif,
                    ai_info,
                    color_profile_name: io_dec.color_profile_name.or(embedded_profile_name),
                    frame0_delay_ms: io_dec.frame0_delay_ms,
                    extra_frames: io_dec.extra_frames,
                });
            }
            Err(err @ DecodeError::BudgetExceeded(_)) => return Err(err),
            Err(_) => {}
        }
    }

    // Clip Studio Paint (.clip) -> extract embedded high-res PNG preview
    if extra_formats::is_clip(bytes) || matches!(ext, Some(e) if e.eq_ignore_ascii_case("clip")) {
        let preview_png = extra_formats::extract_clip_preview_png(bytes)?;
        let mut decoded = decode_image_with_options(
            &preview_png,
            DecodeOptions {
                ext: Some("png"),
                monitor_icc,
                budget,
                decode_animation: false,
            },
        )?;
        decoded.format_name = "CLIP";
        decoded.file_size = bytes.len() as u64;
        decoded.decode_ms = start.elapsed().as_secs_f32() * 1000.0;
        return Ok(decoded);
    }

    // SVG / SVGZ vector rasterization via resvg (local file hrefs blocked)
    if extra_formats::is_svg(bytes, ext) {
        let (width, height, mut rgba) = extra_formats::decode_svg(bytes, budget, None)?;
        if let Some(dst_icc) = monitor_icc {
            let _ = color_profile::convert_rgba8_to_monitor_icc(&mut rgba, None, dst_icc);
        }
        return Ok(DecodedImage {
            width,
            height,
            rgba,
            orientation: ExifOrientation::Normal,
            format_name: "SVG",
            file_size: bytes.len() as u64,
            decode_ms: start.elapsed().as_secs_f32() * 1000.0,
            exif,
            ai_info,
            color_profile_name: Some("sRGB (SVG)".to_string()),
            frame0_delay_ms: 0,
            extra_frames: Vec::new(),
        });
    }

    // Photoshop PSD: validate header dimensions first; on macOS prefer safe native ImageIO
    // before falling back to panic-isolated `psd` crate so malformed PSDs never crash the app.
    if extra_formats::is_psd(bytes) {
        if let Some((w, h)) = extra_formats::peek_psd_dimensions(bytes) {
            budget.validate_dimensions(w, h)?;
        }

        #[cfg(target_os = "macos")]
        match macos_imageio::decode_with_imageio(bytes, false, monitor_icc, budget) {
            Ok(io_dec) => {
                return Ok(DecodedImage {
                    width: io_dec.width,
                    height: io_dec.height,
                    rgba: io_dec.rgba,
                    orientation: prefer_orientation(exif_orientation, io_dec.orientation),
                    format_name: "PSD",
                    file_size: bytes.len() as u64,
                    decode_ms: start.elapsed().as_secs_f32() * 1000.0,
                    exif,
                    ai_info,
                    color_profile_name: io_dec.color_profile_name.or(embedded_profile_name),
                    frame0_delay_ms: 0,
                    extra_frames: Vec::new(),
                });
            }
            Err(err @ DecodeError::BudgetExceeded(_)) => return Err(err),
            Err(_) => {}
        }

        let (width, height, mut rgba) = extra_formats::decode_psd(bytes, budget)?;
        if let Some(dst_icc) = monitor_icc {
            let _ = color_profile::convert_rgba8_to_monitor_icc(
                &mut rgba,
                embedded_icc.as_deref(),
                dst_icc,
            );
        }
        return Ok(DecodedImage {
            width,
            height,
            rgba,
            orientation: exif_orientation,
            format_name: "PSD",
            file_size: bytes.len() as u64,
            decode_ms: start.elapsed().as_secs_f32() * 1000.0,
            exif,
            ai_info,
            color_profile_name: embedded_profile_name,
            frame0_delay_ms: 0,
            extra_frames: Vec::new(),
        });
    }

    // OpenEXR & Radiance HDR with ACES filmic tone mapping
    if extra_formats::is_exr(bytes) || extra_formats::is_hdr(bytes) {
        let fmt_label = if extra_formats::is_exr(bytes) {
            "EXR"
        } else {
            "HDR"
        };
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
        apply_image_limits(&mut reader, budget, true);
        if let Ok((w, h)) = peek_image_dimensions(bytes) {
            budget.validate_dimensions(w, h)?;
        }
        let dynamic = reader
            .decode()
            .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
        budget.validate_dimensions(dynamic.width(), dynamic.height())?;
        let (width, height, mut rgba) = extra_formats::tonemap_hdr_to_rgba8(dynamic);
        if let Some(dst_icc) = monitor_icc {
            let _ = color_profile::convert_rgba8_to_monitor_icc(&mut rgba, None, dst_icc);
        }
        return Ok(DecodedImage {
            width,
            height,
            rgba,
            orientation: exif_orientation,
            format_name: fmt_label,
            file_size: bytes.len() as u64,
            decode_ms: start.elapsed().as_secs_f32() * 1000.0,
            exif,
            ai_info,
            color_profile_name: Some("ACES Filmic → sRGB".to_string()),
            frame0_delay_ms: 0,
            extra_frames: Vec::new(),
        });
    }

    // JPEG XL: prefer macOS 14+ ImageIO, fall back to pure-Rust jxl-oxide
    if extra_formats::is_jxl(bytes) || matches!(ext, Some(e) if e.eq_ignore_ascii_case("jxl")) {
        #[cfg(target_os = "macos")]
        match macos_imageio::decode_with_imageio(bytes, false, monitor_icc, budget) {
            Ok(io_dec) => {
                return Ok(DecodedImage {
                    width: io_dec.width,
                    height: io_dec.height,
                    rgba: io_dec.rgba,
                    orientation: prefer_orientation(exif_orientation, io_dec.orientation),
                    format_name: "JXL",
                    file_size: bytes.len() as u64,
                    decode_ms: start.elapsed().as_secs_f32() * 1000.0,
                    exif,
                    ai_info,
                    color_profile_name: io_dec.color_profile_name.or(embedded_profile_name),
                    frame0_delay_ms: 0,
                    extra_frames: Vec::new(),
                });
            }
            Err(err @ DecodeError::BudgetExceeded(_)) => return Err(err),
            Err(_) => {}
        }
        let (width, height, mut rgba) = extra_formats::decode_jxl_rust(bytes, budget)?;
        if let Some(dst_icc) = monitor_icc {
            let _ = color_profile::convert_rgba8_to_monitor_icc(&mut rgba, None, dst_icc);
        }
        return Ok(DecodedImage {
            width,
            height,
            rgba,
            orientation: exif_orientation,
            format_name: "JXL",
            file_size: bytes.len() as u64,
            decode_ms: start.elapsed().as_secs_f32() * 1000.0,
            exif,
            ai_info,
            color_profile_name: embedded_profile_name,
            frame0_delay_ms: 0,
            extra_frames: Vec::new(),
        });
    }

    // Camera RAW & HEIC/HEIF/HIF/AVIF: route directly to macOS ImageIO hardware decoder
    #[cfg(target_os = "macos")]
    if is_prefer_imageio_format(bytes, ext) {
        match macos_imageio::decode_with_imageio(bytes, decode_anim, monitor_icc, budget) {
            Ok(io_dec) => {
                return Ok(DecodedImage {
                    width: io_dec.width,
                    height: io_dec.height,
                    rgba: io_dec.rgba,
                    orientation: prefer_orientation(exif_orientation, io_dec.orientation),
                    format_name: io_dec.format_name,
                    file_size: bytes.len() as u64,
                    decode_ms: start.elapsed().as_secs_f32() * 1000.0,
                    exif,
                    ai_info,
                    color_profile_name: io_dec.color_profile_name.or(embedded_profile_name),
                    frame0_delay_ms: io_dec.frame0_delay_ms,
                    extra_frames: io_dec.extra_frames,
                });
            }
            Err(err @ DecodeError::BudgetExceeded(_)) => return Err(err),
            Err(_) => {}
        }
    }

    // Tier 3 General Path via `image` crate (PNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM, QOI, DDS)
    if let Ok(mut reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format()
        && reader.format().is_some()
    {
        let format_name = format_label(reader.format());
        if let Ok((w, h)) = peek_image_dimensions(bytes) {
            budget.validate_dimensions(w, h)?;
        }
        apply_image_limits(&mut reader, budget, false);
        match reader.decode() {
            Ok(dynamic) => {
                budget.validate_dimensions(dynamic.width(), dynamic.height())?;
                let rgba_img = dynamic.to_rgba8();
                let (width, height) = rgba_img.dimensions();
                let mut rgba = rgba_img.into_raw();
                if let Some(dst_icc) = monitor_icc {
                    let _ = color_profile::convert_rgba8_to_monitor_icc(
                        &mut rgba,
                        embedded_icc.as_deref(),
                        dst_icc,
                    );
                }
                return Ok(DecodedImage {
                    width,
                    height,
                    rgba,
                    orientation: exif_orientation,
                    format_name,
                    file_size: bytes.len() as u64,
                    decode_ms: start.elapsed().as_secs_f32() * 1000.0,
                    exif,
                    ai_info,
                    color_profile_name: embedded_profile_name,
                    frame0_delay_ms: 0,
                    extra_frames: Vec::new(),
                });
            }
            Err(image::ImageError::Limits(lim)) => {
                return Err(DecodeError::BudgetExceeded(lim.to_string()));
            }
            Err(_) => {}
        }
    }

    // Tier 4 Catch-all Fallback: macOS ImageIO
    #[cfg(target_os = "macos")]
    {
        let io_dec = macos_imageio::decode_with_imageio(bytes, decode_anim, monitor_icc, budget)?;
        Ok(DecodedImage {
            width: io_dec.width,
            height: io_dec.height,
            rgba: io_dec.rgba,
            orientation: prefer_orientation(exif_orientation, io_dec.orientation),
            format_name: io_dec.format_name,
            file_size: bytes.len() as u64,
            decode_ms: start.elapsed().as_secs_f32() * 1000.0,
            exif,
            ai_info,
            color_profile_name: io_dec.color_profile_name.or(embedded_profile_name),
            frame0_delay_ms: io_dec.frame0_delay_ms,
            extra_frames: io_dec.extra_frames,
        })
    }

    #[cfg(not(target_os = "macos"))]
    Err(DecodeError::UnsupportedFormat)
}

fn peek_image_dimensions(bytes: &[u8]) -> Result<(u32, u32), image::ImageError> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.into_dimensions()
}

fn apply_image_limits<R: std::io::BufRead + std::io::Seek>(
    reader: &mut ImageReader<R>,
    budget: DecodeBudget,
    is_hdr_f32: bool,
) {
    let mut limits = Limits::default();
    limits.max_image_width = Some(budget.max_dimension);
    limits.max_image_height = Some(budget.max_dimension);
    // HDR formats decode to 16 bytes/px (RGBA32F) before tone mapping to 4 bytes/px.
    let alloc_cap = if is_hdr_f32 {
        (budget.max_rgba_bytes as u64).saturating_mul(4)
    } else {
        budget.max_rgba_bytes as u64
    };
    limits.max_alloc = Some(alloc_cap);
    reader.limits(limits);
}

#[cfg(target_os = "macos")]
fn is_potentially_animated(bytes: &[u8], ext: Option<&str>) -> bool {
    // GIF87a / GIF89a
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF89a" || &bytes[..6] == b"GIF87a") {
        return true;
    }
    // Animated WebP (`RIFF....WEBP` with `ANIM` chunk in header)
    if bytes.len() >= 24 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let scan_end = bytes.len().min(128);
        if bytes[12..scan_end].windows(4).any(|w| w == b"ANIM") {
            return true;
        }
    }
    // APNG (PNG containing `acTL` animation control chunk before pixel data)
    if bytes.len() >= 32 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let scan_end = bytes.len().min(4096);
        if bytes[8..scan_end].windows(4).any(|w| w == b"acTL") {
            return true;
        }
    }
    // Animated AVIF / HEICS
    if matches!(ext, Some(e) if e.eq_ignore_ascii_case("avis") || e.eq_ignore_ascii_case("apng")) {
        return true;
    }
    false
}

#[cfg(target_os = "macos")]
fn prefer_orientation(exif: ExifOrientation, imageio: ExifOrientation) -> ExifOrientation {
    if exif != ExifOrientation::Normal {
        exif
    } else {
        imageio
    }
}

#[cfg(target_os = "macos")]
fn is_prefer_imageio_format(bytes: &[u8], ext: Option<&str>) -> bool {
    if let Some(e) = ext {
        let lower = e.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "heic"
                | "heif"
                | "hif"
                | "avif"
                | "avis"
                | "dng"
                | "cr2"
                | "cr3"
                | "crw"
                | "nef"
                | "nrw"
                | "arw"
                | "srf"
                | "sr2"
                | "orf"
                | "rw2"
                | "raf"
                | "pef"
                | "iiq"
                | "3fr"
                | "rwl"
        ) {
            return true;
        }
    }
    // Detect ISOBMFF `ftyp` box for HEIC/HEIF/AVIF/CR3 when no extension hint is provided
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        return matches!(
            brand,
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"avif" | b"avis" | b"crx "
        );
    }
    false
}

/// Decodes an image and generates a fast aspect-ratio-preserving RGBA8 thumbnail
/// with EXIF orientation already applied.
pub fn decode_thumbnail(bytes: &[u8], max_edge: u32) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    decode_thumbnail_with_ext(bytes, None, max_edge)
}

/// Decodes an image (with optional extension hint) into a fast aspect-preserving RGBA8 thumbnail.
/// Only frame 0 is ever decoded, and macOS ImageIO downscales directly to `max_edge` in hardware.
pub fn decode_thumbnail_with_ext(
    bytes: &[u8],
    ext: Option<&str>,
    max_edge: u32,
) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    decode_thumbnail_with_budget(bytes, ext, max_edge, DecodeBudget::default())
}

/// Decodes a thumbnail while enforcing an explicit `DecodeBudget`.
pub fn decode_thumbnail_with_budget(
    bytes: &[u8],
    ext: Option<&str>,
    max_edge: u32,
    budget: DecodeBudget,
) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::EmptyBuffer);
    }

    let max_edge = max_edge.max(16);

    // SVG: rasterize directly at thumbnail size without allocating a 2048px pixmap
    if extra_formats::is_svg(bytes, ext) {
        return extra_formats::decode_svg(bytes, budget, Some(max_edge));
    }

    // Clip Studio Paint (.clip): extract preview PNG and thumbnail it directly
    if extra_formats::is_clip(bytes) || matches!(ext, Some(e) if e.eq_ignore_ascii_case("clip")) {
        let preview_png = extra_formats::extract_clip_preview_png(bytes)?;
        return decode_thumbnail_with_budget(&preview_png, Some("png"), max_edge, budget);
    }

    // Fast macOS ImageIO hardware thumbnail path: decodes ONLY frame 0 directly at `max_edge`
    // with EXIF transform already applied (dramatically lowers peak RSS on animated GIF/WebP/PNG/JPEG).
    #[cfg(target_os = "macos")]
    if !extra_formats::is_exr(bytes) && !extra_formats::is_hdr(bytes) {
        match macos_imageio::decode_thumbnail_with_imageio(bytes, max_edge, budget) {
            Ok(thumb) => return Ok(thumb),
            Err(err @ DecodeError::BudgetExceeded(_)) => return Err(err),
            Err(_) => {}
        }
    }

    // Fallback: decode ONLY frame 0 (`decode_animation: false`) and downscale
    let decoded = decode_image_with_options(
        bytes,
        DecodeOptions {
            ext,
            monitor_icc: None,
            budget,
            decode_animation: false,
        },
    )?;

    let rgba_buf = image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.rgba)
        .ok_or_else(|| DecodeError::DecodeFailed("invalid RGBA dimensions".to_string()))?;

    let oriented = apply_exif_orientation(rgba_buf, decoded.orientation);
    let (ow, oh) = oriented.dimensions();

    if ow <= max_edge && oh <= max_edge {
        return Ok((ow, oh, oriented.into_raw()));
    }

    let scale = (max_edge as f32 / ow as f32).min(max_edge as f32 / oh as f32);
    let tw = ((ow as f32 * scale).round() as u32).max(1);
    let th = ((oh as f32 * scale).round() as u32).max(1);

    let resized = image::imageops::resize(&oriented, tw, th, image::imageops::FilterType::Triangle);
    Ok((tw, th, resized.into_raw()))
}

fn apply_exif_orientation(
    img: image::RgbaImage,
    orientation: ExifOrientation,
) -> image::RgbaImage {
    use image::imageops;

    match orientation {
        ExifOrientation::Normal => img,
        ExifOrientation::FlipHorizontal => imageops::flip_horizontal(&img),
        ExifOrientation::Rotate180 => imageops::rotate180(&img),
        ExifOrientation::FlipVertical => imageops::flip_vertical(&img),
        ExifOrientation::Transpose => imageops::flip_horizontal(&imageops::rotate270(&img)),
        ExifOrientation::Rotate90CW => imageops::rotate90(&img),
        ExifOrientation::Transverse => imageops::flip_horizontal(&imageops::rotate90(&img)),
        ExifOrientation::Rotate270CW => imageops::rotate270(&img),
    }
}

#[inline]
fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
}

fn decode_jpeg_fast(bytes: &[u8], budget: DecodeBudget) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(budget.max_dimension as usize)
        .set_max_height(budget.max_dimension as usize);
    let mut decoder = JpegDecoder::new_with_options(bytes, options);
    decoder.decode_headers().map_err(|e| {
        let msg = format!("{e:?}");
        if msg.contains("TooLarge") || msg.contains("max_width") || msg.contains("max_height") {
            DecodeError::BudgetExceeded(msg)
        } else {
            DecodeError::DecodeFailed(msg)
        }
    })?;
    let info = decoder
        .info()
        .ok_or_else(|| DecodeError::DecodeFailed("missing JPEG header info".to_string()))?;
    let width = info.width as u32;
    let height = info.height as u32;
    let expected = budget.validate_dimensions(width, height)?;

    let pixels = decoder
        .decode()
        .map_err(|e| DecodeError::DecodeFailed(format!("{e:?}")))?;

    if pixels.len() != expected {
        return Err(DecodeError::DecodeFailed(format!(
            "unexpected RGBA buffer size: got {}, expected {}",
            pixels.len(),
            expected
        )));
    }
    Ok((width, height, pixels))
}

fn format_label(format: Option<ImageFormat>) -> &'static str {
    match format {
        Some(ImageFormat::Jpeg) => "JPEG",
        Some(ImageFormat::Png) => "PNG",
        Some(ImageFormat::WebP) => "WebP",
        Some(ImageFormat::Gif) => "GIF",
        Some(ImageFormat::Bmp) => "BMP",
        Some(ImageFormat::Tiff) => "TIFF",
        Some(ImageFormat::Tga) => "TGA",
        Some(ImageFormat::Ico) => "ICO",
        Some(ImageFormat::Pnm) => "PNM",
        Some(ImageFormat::Qoi) => "QOI",
        Some(ImageFormat::Dds) => "DDS",
        Some(ImageFormat::OpenExr) => "EXR",
        Some(ImageFormat::Hdr) => "HDR",
        Some(_) => "IMAGE",
        None => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn decodes_generated_png_and_jpeg() {
        let img = ImageBuffer::from_fn(64, 48, |x, y| {
            Rgba([(x * 4) as u8, (y * 5) as u8, 128, 255])
        });

        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .unwrap();
        let decoded_png = decode_image(&png_bytes).unwrap();
        assert_eq!(decoded_png.width, 64);
        assert_eq!(decoded_png.height, 48);
        assert_eq!(decoded_png.format_name, "PNG");
        assert_eq!(decoded_png.rgba.len(), 64 * 48 * 4);

        let rgb_img = image::DynamicImage::ImageRgba8(img).to_rgb8();
        let mut jpg_bytes = Vec::new();
        rgb_img
            .write_to(&mut Cursor::new(&mut jpg_bytes), ImageFormat::Jpeg)
            .unwrap();
        let decoded_jpg = decode_image(&jpg_bytes).unwrap();
        assert_eq!(decoded_jpg.width, 64);
        assert_eq!(decoded_jpg.height, 48);
        assert_eq!(decoded_jpg.format_name, "JPEG");
        assert_eq!(decoded_jpg.rgba.len(), 64 * 48 * 4);
    }

    #[test]
    fn enforces_decode_budget_before_allocating_pixels() {
        let img = ImageBuffer::from_pixel(64, 48, Rgba([10u8, 20, 30, 255]));
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .unwrap();

        let tight_budget = DecodeBudget {
            max_dimension: 32,
            max_pixels: 1024,
            max_rgba_bytes: 4096,
            ..DecodeBudget::default()
        };

        let err = decode_image_with_options(
            &png_bytes,
            DecodeOptions {
                ext: Some("png"),
                budget: tight_budget,
                ..DecodeOptions::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, DecodeError::BudgetExceeded(_)));

        // Same image must succeed under a sufficient budget
        let ok = decode_image_with_options(
            &png_bytes,
            DecodeOptions {
                ext: Some("png"),
                budget: DecodeBudget {
                    max_dimension: 64,
                    max_pixels: 64 * 48,
                    max_rgba_bytes: 64 * 48 * 4,
                    ..DecodeBudget::default()
                },
                ..DecodeOptions::default()
            },
        )
        .unwrap();
        assert_eq!(ok.width, 64);
        assert_eq!(ok.height, 48);
    }

    #[test]
    fn malformed_psd_returns_error_without_panicking_and_subsequent_decode_works() {
        // Craft a malformed PSD header with truncated/corrupt sections
        let mut corrupt_psd = Vec::new();
        corrupt_psd.extend_from_slice(b"8BPS"); // Signature
        corrupt_psd.extend_from_slice(&1u16.to_be_bytes()); // Version 1
        corrupt_psd.extend_from_slice(&[0u8; 6]); // Reserved
        corrupt_psd.extend_from_slice(&3u16.to_be_bytes()); // 3 channels
        corrupt_psd.extend_from_slice(&16u32.to_be_bytes()); // Height = 16
        corrupt_psd.extend_from_slice(&16u32.to_be_bytes()); // Width = 16
        corrupt_psd.extend_from_slice(&8u16.to_be_bytes()); // Depth = 8
        corrupt_psd.extend_from_slice(&3u16.to_be_bytes()); // RGB
        // Corrupt color mode length claiming 999999 bytes
        corrupt_psd.extend_from_slice(&999_999u32.to_be_bytes());

        let err = decode_image_with_ext(&corrupt_psd, Some("psd"));
        assert!(err.is_err());

        // Subsequent valid image must still decode cleanly
        let valid_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#ff0000"/></svg>"##;
        let ok = decode_image_with_ext(valid_svg, Some("svg")).unwrap();
        assert_eq!(ok.format_name, "SVG");
    }

    #[test]
    fn svg_blocks_local_file_image_href() {
        use std::time::{SystemTime, UNIX_EPOCH};

        // Write a bright red PNG to a temp file on disk
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let secret_png = std::env::temp_dir().join(format!("kkulpix_svg_secret_{nanos}.png"));
        let red_img = ImageBuffer::from_pixel(32, 32, Rgba([255u8, 0, 0, 255]));
        red_img.save(&secret_png).unwrap();

        // SVG attempts to include the local PNG file over a pure black background
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
                <rect width="64" height="64" fill="#000000"/>
                <image href="{}" width="64" height="64"/>
            </svg>"##,
            secret_png.display()
        );
        let decoded = decode_image_with_ext(svg.as_bytes(), Some("svg")).unwrap();
        let _ = std::fs::remove_file(&secret_png);

        // No red pixels from the local file may appear anywhere in the rendered SVG
        let has_red = decoded
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 10);
        assert!(!has_red, "SVG loaded external local file via href!");
    }

    #[test]
    fn decodes_svg_vector_graphics() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
            <rect width="100" height="50" fill="#f5c842"/>
        </svg>"##;
        let decoded = decode_image_with_ext(svg, Some("svg")).unwrap();
        assert_eq!(decoded.format_name, "SVG");
        assert_eq!(decoded.width, 2048);
        assert_eq!(decoded.height, 1024);
        assert_eq!(
            decoded.rgba.len(),
            (decoded.width * decoded.height * 4) as usize
        );
    }

    #[test]
    fn decodes_radiance_hdr_with_tonemapping() {
        let hdr_img = image::Rgb32FImage::from_fn(16, 16, |_, _| image::Rgb([2.5, 1.0, 0.2]));
        let mut hdr_bytes = Vec::new();
        image::DynamicImage::ImageRgb32F(hdr_img)
            .write_to(&mut Cursor::new(&mut hdr_bytes), ImageFormat::Hdr)
            .unwrap();
        let decoded = decode_image_with_ext(&hdr_bytes, Some("hdr")).unwrap();
        assert_eq!(decoded.format_name, "HDR");
        assert_eq!(decoded.width, 16);
        assert_eq!(decoded.height, 16);
        // ACES tone-mapping should preserve red > green > blue without clipping all to 255
        assert!(decoded.rgba[0] > decoded.rgba[1]);
        assert!(decoded.rgba[1] > decoded.rgba[2]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_imageio_decodes_to_rgba8() {
        let img =
            ImageBuffer::from_fn(32, 24, |x, y| Rgba([(x * 8) as u8, (y * 10) as u8, 200, 255]));
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .unwrap();
        let decoded =
            macos_imageio::decode_with_imageio(&png_bytes, false, None, DecodeBudget::default())
                .unwrap();
        assert_eq!(decoded.width, 32);
        assert_eq!(decoded.height, 24);
        assert_eq!(decoded.rgba.len(), 32 * 24 * 4);
        assert_eq!(decoded.format_name, "PNG");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn decodes_multiframe_animated_gif() {
        use image::{Delay, Frame, codecs::gif::GifEncoder};

        let f1 = Frame::from_parts(
            ImageBuffer::from_pixel(16, 16, Rgba([255, 0, 0, 255])),
            0,
            0,
            Delay::from_numer_denom_ms(80, 1),
        );
        let f2 = Frame::from_parts(
            ImageBuffer::from_pixel(16, 16, Rgba([0, 0, 255, 255])),
            0,
            0,
            Delay::from_numer_denom_ms(120, 1),
        );

        let mut gif_bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut gif_bytes);
            enc.encode_frames(vec![f1, f2]).unwrap();
        }

        let decoded = decode_image_with_ext(&gif_bytes, Some("gif")).unwrap();
        assert!(decoded.is_animated());
        assert_eq!(decoded.frame_count(), 2);
        assert_eq!(decoded.width, 16);
        assert_eq!(decoded.height, 16);
        assert!(decoded.frame_delay_ms(0) >= 60);
        assert!(decoded.frame_delay_ms(1) >= 100);
    }

    #[test]
    fn svgz_enforces_decompressed_xml_budget_for_full_and_thumbnail() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><desc>{}</desc><rect width="64" height="64" fill="#f5c842"/></svg>"##,
            "A".repeat(4096)
        );
        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        enc.write_all(svg.as_bytes()).unwrap();
        let svgz = enc.finish().unwrap();

        // Normal budget succeeds for both full decode and thumbnail
        let full = decode_image_with_options(
            &svgz,
            DecodeOptions {
                ext: Some("svgz"),
                ..DecodeOptions::default()
            },
        )
        .unwrap();
        assert_eq!(full.format_name, "SVG");
        let (tw, th, _) =
            decode_thumbnail_with_budget(&svgz, Some("svgz"), 64, DecodeBudget::default()).unwrap();
        assert_eq!((tw, th), (64, 64));

        // Tight XML budget must reject SVGZ BEFORE usvg parsing for both full & thumbnail
        let tight = DecodeBudget {
            max_svg_xml_bytes: 512,
            ..DecodeBudget::default()
        };
        assert!(matches!(
            decode_image_with_options(
                &svgz,
                DecodeOptions {
                    ext: Some("svgz"),
                    budget: tight,
                    ..DecodeOptions::default()
                }
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));
        assert!(matches!(
            decode_thumbnail_with_budget(&svgz, Some("svgz"), 64, tight),
            Err(DecodeError::BudgetExceeded(_))
        ));
    }

    #[test]
    fn nested_embedded_svg_enforces_shared_xml_budget_and_depth_while_rendering_normal_data_uris() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        fn b64_encode(input: &[u8]) -> String {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
            for chunk in input.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = *chunk.get(1).unwrap_or(&0) as u32;
                let b2 = *chunk.get(2).unwrap_or(&0) as u32;
                let n = (b0 << 16) | (b1 << 8) | b2;
                out.push(TABLE[((n >> 18) & 63) as usize] as char);
                out.push(TABLE[((n >> 12) & 63) as usize] as char);
                if chunk.len() > 1 {
                    out.push(TABLE[((n >> 6) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
                if chunk.len() > 2 {
                    out.push(TABLE[(n & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
            out
        }

        fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
            let mut enc = GzEncoder::new(Vec::new(), Compression::best());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        }

        // 1. Normal SVG with both embedded `data:image/svg+xml` (green) and `data:image/png` (blue)
        let inner_green_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#00ff00"/></svg>"##;
        let blue_png_img = ImageBuffer::from_pixel(16, 16, Rgba([0u8, 0, 255, 255]));
        let mut blue_png = Vec::new();
        blue_png_img
            .write_to(&mut Cursor::new(&mut blue_png), ImageFormat::Png)
            .unwrap();

        let normal_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16">
                <image href="data:image/svg+xml;base64,{}" x="0" y="0" width="16" height="16"/>
                <image href="data:image/png;base64,{}" x="16" y="0" width="16" height="16"/>
            </svg>"##,
            b64_encode(inner_green_svg),
            b64_encode(&blue_png)
        );
        let normal_full = decode_image_with_ext(normal_svg.as_bytes(), Some("svg")).unwrap();
        let has_green = normal_full
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[1] > 200 && px[0] < 30);
        let has_blue = normal_full
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[2] > 200 && px[0] < 30);
        assert!(has_green, "embedded data:image/svg+xml must render");
        assert!(has_blue, "embedded data:image/png must render");
        let (tw, th, _) = decode_thumbnail_with_budget(
            normal_svg.as_bytes(),
            Some("svg"),
            32,
            DecodeBudget::default(),
        )
        .unwrap();
        assert_eq!((tw, th), (32, 16));

        // 2. Embedded gzipped SVGZ bomb inside a tiny outer SVG must fail with BudgetExceeded
        // for BOTH full decode and thumbnail when exceeding `max_svg_xml_bytes`.
        let inner_large_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><desc>{}</desc><rect width="16" height="16" fill="#ff0000"/></svg>"##,
            "Z".repeat(4096)
        );
        let inner_svgz_b64 = b64_encode(&gzip_bytes(inner_large_svg.as_bytes()));
        let outer_with_embedded_svgz = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image href="data:image/svg+xml;base64,{inner_svgz_b64}" width="32" height="32"/></svg>"##
        );
        assert!(
            outer_with_embedded_svgz.len() < 1024,
            "outer SVG itself must be smaller than the test budget"
        );
        let tight_embed = DecodeBudget {
            max_svg_xml_bytes: 2048,
            ..DecodeBudget::default()
        };
        assert!(matches!(
            decode_image_with_options(
                outer_with_embedded_svgz.as_bytes(),
                DecodeOptions {
                    ext: Some("svg"),
                    budget: tight_embed,
                    ..DecodeOptions::default()
                }
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));
        assert!(matches!(
            decode_thumbnail_with_budget(
                outer_with_embedded_svgz.as_bytes(),
                Some("svg"),
                64,
                tight_embed
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));

        // 3. Multiple embedded SVGZs that individually fit the budget but CUMULATIVELY exceed it
        // must fail with BudgetExceeded (shared tracker, not per-SVG fresh budget).
        let medium_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><desc>{}</desc><rect width="16" height="16" fill="#00ff00"/></svg>"##,
            "M".repeat(900)
        );
        let medium_svgz_b64 = b64_encode(&gzip_bytes(medium_svg.as_bytes()));
        let multi_embed_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
                <image href="data:image/svg+xml;base64,{medium_svgz_b64}" x="0" y="0" width="16" height="16"/>
                <image href="data:image/svg+xml;base64,{medium_svgz_b64}" x="16" y="0" width="16" height="16"/>
                <image href="data:image/svg+xml;base64,{medium_svgz_b64}" x="32" y="0" width="16" height="16"/>
            </svg>"##
        );
        // Outer (~600B) + 1 embedded (~1000B) fits in 2400B, but outer + 3 embedded (~3600B) exceeds it!
        let cumulative_budget = DecodeBudget {
            max_svg_xml_bytes: 2400,
            ..DecodeBudget::default()
        };
        assert!(matches!(
            decode_image_with_options(
                multi_embed_svg.as_bytes(),
                DecodeOptions {
                    ext: Some("svg"),
                    budget: cumulative_budget,
                    ..DecodeOptions::default()
                }
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));
        assert!(matches!(
            decode_thumbnail_with_budget(
                multi_embed_svg.as_bytes(),
                Some("svg"),
                64,
                cumulative_budget
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));

        // 4. Deeply nested embedded SVGs (> MAX_SVG_NESTING_DEPTH) must fail with BudgetExceeded
        let mut nested = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#ff00ff"/></svg>"##,
        );
        for _ in 0..=(extra_formats::MAX_SVG_NESTING_DEPTH + 1) {
            let encoded = b64_encode(&gzip_bytes(nested.as_bytes()));
            nested = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><image href="data:image/svg+xml;base64,{encoded}" width="16" height="16"/></svg>"##
            );
        }
        assert!(matches!(
            decode_image_with_options(
                nested.as_bytes(),
                DecodeOptions {
                    ext: Some("svg"),
                    ..DecodeOptions::default()
                }
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));
        assert!(matches!(
            decode_thumbnail_with_budget(
                nested.as_bytes(),
                Some("svg"),
                64,
                DecodeBudget::default()
            ),
            Err(DecodeError::BudgetExceeded(_))
        ));
    }

    #[test]
    fn svg_rejects_double_gzip_and_non_utf8_without_usvg_re_decompression() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        fn b64_encode(input: &[u8]) -> String {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
            for chunk in input.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = *chunk.get(1).unwrap_or(&0) as u32;
                let b2 = *chunk.get(2).unwrap_or(&0) as u32;
                let n = (b0 << 16) | (b1 << 8) | b2;
                out.push(TABLE[((n >> 18) & 63) as usize] as char);
                out.push(TABLE[((n >> 12) & 63) as usize] as char);
                out.push(if chunk.len() > 1 {
                    TABLE[((n >> 6) & 63) as usize] as char
                } else {
                    '='
                });
                out.push(if chunk.len() > 2 {
                    TABLE[(n & 63) as usize] as char
                } else {
                    '='
                });
            }
            out
        }

        fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
            let mut enc = GzEncoder::new(Vec::new(), Compression::best());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        }

        let red_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#ff0000"/></svg>"##;
        let single_gz = gzip_bytes(red_svg);
        let double_gz = gzip_bytes(&single_gz);

        // 1. Single-gzipped top-level SVGZ still renders red pixels in both full & thumbnail
        let ok_full = decode_image_with_ext(&single_gz, Some("svgz")).unwrap();
        assert!(ok_full.rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 200));
        let (tw, th, thumb_rgba) =
            decode_thumbnail_with_budget(&single_gz, Some("svgz"), 32, DecodeBudget::default())
                .unwrap();
        assert_eq!((tw, th), (32, 32));
        assert!(thumb_rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 200));

        // 2. Double-gzipped top-level SVGZ must FAIL with DecodeFailed (not decompressed a second
        //    time by usvg::Tree::from_data) for both full decode and thumbnail!
        assert!(matches!(
            decode_image_with_options(
                &double_gz,
                DecodeOptions {
                    ext: Some("svgz"),
                    ..DecodeOptions::default()
                }
            ),
            Err(DecodeError::DecodeFailed(_))
        ));
        assert!(matches!(
            decode_thumbnail_with_budget(&double_gz, Some("svgz"), 32, DecodeBudget::default()),
            Err(DecodeError::DecodeFailed(_))
        ));

        // 3. Invalid UTF-8 top-level SVG fails with DecodeFailed (full & thumbnail)
        let bad_utf8_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><desc>\xFF\xFE</desc></svg>";
        assert!(matches!(
            decode_image_with_ext(bad_utf8_svg, Some("svg")),
            Err(DecodeError::DecodeFailed(_))
        ));
        assert!(matches!(
            decode_thumbnail_with_budget(bad_utf8_svg, Some("svg"), 32, DecodeBudget::default()),
            Err(DecodeError::DecodeFailed(_))
        ));

        // 4. Double-gzipped embedded `data:image/svg+xml` must NOT be decompressed by usvg
        //    (outer black SVG renders with zero red pixels in both full & thumbnail), while
        //    a single-gzipped embedded SVGZ DOES render red pixels!
        let outer_with_single_gz_embed = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
                <rect width="32" height="32" fill="#000000"/>
                <image href="data:image/svg+xml;base64,{}" width="32" height="32"/>
            </svg>"##,
            b64_encode(&single_gz)
        );
        let ok_embed = decode_image_with_ext(outer_with_single_gz_embed.as_bytes(), Some("svg")).unwrap();
        assert!(
            ok_embed.rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 200),
            "single-gzipped embedded SVGZ must still render"
        );

        let outer_with_double_gz_embed = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
                <rect width="32" height="32" fill="#000000"/>
                <image href="data:image/svg+xml;base64,{}" width="32" height="32"/>
            </svg>"##,
            b64_encode(&double_gz)
        );
        let blocked_full =
            decode_image_with_ext(outer_with_double_gz_embed.as_bytes(), Some("svg")).unwrap();
        assert!(
            !blocked_full
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] > 10),
            "double-gzipped embedded SVG must NOT be re-decompressed by usvg"
        );
        let (_, _, blocked_thumb) = decode_thumbnail_with_budget(
            outer_with_double_gz_embed.as_bytes(),
            Some("svg"),
            32,
            DecodeBudget::default(),
        )
        .unwrap();
        assert!(
            !blocked_thumb
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] > 10),
            "double-gzipped embedded SVG must NOT be re-decompressed in thumbnail path"
        );
    }

    #[test]
    fn jxl_rust_fallback_checks_header_and_alloc_tracker_before_rendering() {
        // Minimal valid 44-byte JPEG XL codestream (from jxl-oxide test fixture)
        const SAMPLE_JXL: &[u8] = &[
            0xff, 0x0a, 0x30, 0x54, 0x10, 0x09, 0x08, 0x06, 0x01, 0x00, 0x78, 0x00, 0x4b, 0x38,
            0x41, 0x3c, 0xb6, 0x3a, 0x51, 0xfe, 0x00, 0x47, 0x1e, 0xa0, 0x85, 0xb8, 0x27, 0x1a,
            0x48, 0x45, 0x84, 0x1b, 0x71, 0x4f, 0xa8, 0x3e, 0x8e, 0x30, 0x03, 0x92, 0x84, 0x01,
        ];

        // Normal budget decodes cleanly
        let (w, h, rgba) =
            extra_formats::decode_jxl_rust(SAMPLE_JXL, DecodeBudget::default()).unwrap();
        assert!(w > 0 && h > 0);
        assert_eq!(rgba.len(), (w * h * 4) as usize);

        // Tight dimension budget rejects right after incremental header parse
        let tight = DecodeBudget {
            max_dimension: 1,
            max_pixels: 1,
            max_rgba_bytes: 4,
            ..DecodeBudget::default()
        };
        assert!(matches!(
            extra_formats::decode_jxl_rust(SAMPLE_JXL, tight),
            Err(DecodeError::BudgetExceeded(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn imageio_enforces_per_frame_dimension_and_cumulative_anim_budgets() {
        use image::{Delay, Frame, codecs::gif::GifEncoder};

        let frames: Vec<Frame> = (0..4u8)
            .map(|i| {
                Frame::from_parts(
                    ImageBuffer::from_pixel(32, 32, Rgba([i * 50, 100, 200, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(60, 1),
                )
            })
            .collect();
        let mut gif_bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut gif_bytes);
            enc.encode_frames(frames).unwrap();
        }

        // Tight single-frame dimension budget -> BudgetExceeded before creating CGImage
        let tight_dim = DecodeBudget {
            max_dimension: 16,
            ..DecodeBudget::default()
        };
        assert!(matches!(
            macos_imageio::decode_with_imageio(&gif_bytes, true, None, tight_dim),
            Err(DecodeError::BudgetExceeded(_))
        ));

        // Cumulative anim budget allowing only 2 frames (2 * 32 * 32 * 4 = 8192 bytes)
        let two_frame_budget = DecodeBudget {
            max_anim_bytes: 32 * 32 * 4 * 2,
            ..DecodeBudget::default()
        };
        let dec =
            macos_imageio::decode_with_imageio(&gif_bytes, true, None, two_frame_budget).unwrap();
        assert_eq!(1 + dec.extra_frames.len(), 2);
    }
}
