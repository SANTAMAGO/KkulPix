pub mod exif_parser;

use hv_core::DecodedImage;
use image::{ImageFormat, ImageReader};
use std::io::Cursor;
use std::time::Instant;
use thiserror::Error;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("Empty image buffer")]
    EmptyBuffer,
    #[error("Unsupported or unrecognized image format")]
    UnsupportedFormat,
    #[error("Image decode failed: {0}")]
    DecodeFailed(String),
}

/// Decodes raw image bytes into RGBA8 using a tiered pipeline:
/// - Tier 1 (Fast Path): `zune-jpeg` with ARM64 NEON SIMD directly to RGBA8
/// - Tier 2 (General): `image` crate for PNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM, QOI, DDS, and fallback JPEGs
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::EmptyBuffer);
    }

    let start = Instant::now();
    let (orientation, exif) = exif_parser::parse_exif(bytes);

    // Tier 1 Fast Path: JPEG magic bytes (SOI marker 0xFF 0xD8 0xFF)
    if is_jpeg(bytes)
        && let Ok((width, height, rgba)) = decode_jpeg_fast(bytes)
    {
        return Ok(DecodedImage {
            width,
            height,
            rgba,
            orientation,
            format_name: "JPEG",
            file_size: bytes.len() as u64,
            decode_ms: start.elapsed().as_secs_f32() * 1000.0,
            exif,
        });
    }

    // Tier 2 General Path via `image` crate
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;

    let format_name = format_label(reader.format());
    let dynamic = reader
        .decode()
        .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;

    let rgba_img = dynamic.to_rgba8();
    let (width, height) = rgba_img.dimensions();

    Ok(DecodedImage {
        width,
        height,
        rgba: rgba_img.into_raw(),
        orientation,
        format_name,
        file_size: bytes.len() as u64,
        decode_ms: start.elapsed().as_secs_f32() * 1000.0,
        exif,
    })
}

/// Decodes an image and generates a fast aspect-ratio-preserving RGBA8 thumbnail
/// with EXIF orientation already applied.
pub fn decode_thumbnail(bytes: &[u8], max_edge: u32) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let decoded = decode_image(bytes)?;
    let max_edge = max_edge.max(16);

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

    let resized = image::imageops::resize(
        &oriented,
        tw,
        th,
        image::imageops::FilterType::Triangle,
    );
    Ok((tw, th, resized.into_raw()))
}

fn apply_exif_orientation(
    img: image::RgbaImage,
    orientation: hv_core::ExifOrientation,
) -> image::RgbaImage {
    use hv_core::ExifOrientation;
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

fn decode_jpeg_fast(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(bytes, options);
    let pixels = decoder.decode().map_err(|e| format!("{e:?}"))?;
    let info = decoder.info().ok_or_else(|| "missing JPEG header info".to_string())?;
    let width = info.width as u32;
    let height = info.height as u32;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "image dimensions overflow".to_string())?;

    if pixels.len() != expected {
        return Err(format!(
            "unexpected RGBA buffer size: got {}, expected {}",
            pixels.len(),
            expected
        ));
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
}
