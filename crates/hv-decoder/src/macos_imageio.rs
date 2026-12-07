//! Apple Silicon native hardware-accelerated decoding via macOS `ImageIO` (`CGImageSource`).
//! Handles still & animated formats:
//! - Still: HEIC/HEIF/HIF, AVIF, JXL (macOS 14+), and hundreds of Camera RAW formats
//! - Animated: Animated AVIF/AVIS, Animated GIF, Animated WebP, APNG, HEICS

use hv_core::{AnimationFrame, ExifOrientation};
use objc2_core_foundation::{
    CFData, CFDictionary, CFGetTypeID, CFNumber, CFNumberType, CFString, CGPoint, CGRect, CGSize,
    ConcreteType,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapInfo, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, kCGColorSpaceSRGB,
};
use objc2_image_io::{CGImageSource, kCGImagePropertyOrientation};
use std::ffi::c_void;

const MAX_ANIM_FRAMES: usize = 300;
const MAX_ANIM_BYTES: usize = 180 * 1024 * 1024;

pub struct ImageIoDecoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub orientation: ExifOrientation,
    pub format_name: &'static str,
    pub color_profile_name: Option<String>,
    pub frame0_delay_ms: u32,
    pub extra_frames: Vec<AnimationFrame>,
}

/// Decodes raw image bytes into straight RGBA8 using macOS `ImageIO`.
/// When `target_icc` is provided, CoreGraphics hardware-converts pixels directly from the
/// image's embedded color space into the active monitor's ICC color space.
/// When `decode_animation` is true and the source contains multiple frames,
/// decodes all frames (up to safety limits) along with per-frame delay timings.
pub fn decode_with_imageio(
    bytes: &[u8],
    decode_animation: bool,
    target_icc: Option<&[u8]>,
) -> Result<ImageIoDecoded, String> {
    if bytes.is_empty() {
        return Err("empty input".to_string());
    }

    let cf_data = CFData::from_bytes(bytes);
    let source = unsafe { CGImageSource::with_data(&cf_data, None) }
        .ok_or_else(|| "CGImageSourceCreateWithData failed".to_string())?;

    let count = unsafe { source.count() };
    if count == 0 {
        return Err("ImageIO found 0 images in data".to_string());
    }

    let base_format = unsafe { source.r#type() }
        .map(|uti| uti_to_format_label(&uti.to_string()))
        .unwrap_or("IMAGE");

    let orientation = read_orientation(&source).unwrap_or(ExifOrientation::Normal);

    let target_cs = target_icc
        .filter(|icc| !icc.is_empty())
        .and_then(|icc| {
            let icc_cf = CFData::from_bytes(icc);
            unsafe { CGColorSpace::with_icc_data(Some(icc_cf.as_ref())) }
        });

    let color_space = target_cs
        .or_else(|| unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) })
        .or_else(CGColorSpace::new_device_rgb)
        .ok_or_else(|| "failed to create target CGColorSpace".to_string())?;

    let (width, height, frame0_rgba, color_profile_name) =
        render_frame_to_rgba8(&source, 0, &color_space, None)?;

    let mut frame0_delay_ms = 0u32;
    let mut extra_frames = Vec::new();

    if decode_animation && count > 1 {
        frame0_delay_ms = read_frame_delay_ms(&source, 0);
        let frame_bytes = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        let max_by_mem = if frame_bytes > 0 {
            (MAX_ANIM_BYTES / frame_bytes).max(1)
        } else {
            1
        };
        let target_frames = count.min(MAX_ANIM_FRAMES).min(max_by_mem);

        extra_frames.reserve(target_frames.saturating_sub(1));
        for idx in 1..target_frames {
            if let Ok((_, _, rgba, _)) =
                render_frame_to_rgba8(&source, idx, &color_space, Some((width, height)))
            {
                let delay_ms = read_frame_delay_ms(&source, idx);
                extra_frames.push(AnimationFrame { rgba, delay_ms });
            }
        }
    }

    let format_name = if !extra_frames.is_empty() {
        match base_format {
            "PNG" => "APNG",
            "AVIF" => "AVIF (Anim)",
            "WebP" => "WebP (Anim)",
            "GIF" => "GIF (Anim)",
            other => other,
        }
    } else {
        base_format
    };

    Ok(ImageIoDecoded {
        width,
        height,
        rgba: frame0_rgba,
        orientation,
        format_name,
        color_profile_name,
        frame0_delay_ms,
        extra_frames,
    })
}

fn render_frame_to_rgba8(
    source: &CGImageSource,
    index: usize,
    color_space: &CGColorSpace,
    expected_dims: Option<(u32, u32)>,
) -> Result<(u32, u32, Vec<u8>, Option<String>), String> {
    let cg_image = unsafe { source.image_at_index(index, None) }
        .ok_or_else(|| format!("CGImageSourceCreateImageAtIndex({index}) failed"))?;

    let source_profile_name = if index == 0 {
        CGImage::color_space(Some(&cg_image)).and_then(|cs| {
            CGColorSpace::icc_data(Some(&cs))
                .and_then(|data| crate::color_profile::icc_profile_description(&data.to_vec()))
                .or_else(|| CGColorSpace::name(Some(&cs)).map(|n| clean_cg_profile_name(&n.to_string())))
        })
    } else {
        None
    };

    let raw_w = CGImage::width(Some(&cg_image));
    let raw_h = CGImage::height(Some(&cg_image));
    if raw_w == 0 || raw_h == 0 {
        return Err("ImageIO returned 0x0 image".to_string());
    }

    let (width, height) = match expected_dims {
        Some((ew, eh)) => (ew as usize, eh as usize),
        None => (raw_w, raw_h),
    };

    let bytes_per_row = width
        .checked_mul(4)
        .ok_or_else(|| "width overflow".to_string())?;
    let total_bytes = bytes_per_row
        .checked_mul(height)
        .ok_or_else(|| "buffer size overflow".to_string())?;

    let mut rgba = vec![0u8; total_bytes];

    let bitmap_info =
        CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;

    let ctx = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr() as *mut c_void,
            width,
            height,
            8,
            bytes_per_row,
            Some(color_space),
            bitmap_info,
        )
    }
    .ok_or_else(|| "CGBitmapContextCreate failed".to_string())?;

    let rect = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&ctx), rect, Some(&cg_image));
    drop(ctx);

    unpremultiply_rgba8(&mut rgba);
    Ok((width as u32, height as u32, rgba, source_profile_name))
}

fn clean_cg_profile_name(raw: &str) -> String {
    raw.strip_prefix("kCGColorSpace")
        .unwrap_or(raw)
        .to_string()
}

fn read_orientation(source: &CGImageSource) -> Option<ExifOrientation> {
    let props = unsafe { source.properties_at_index(0, None) }?;
    let key_ptr: *const CFString = unsafe { kCGImagePropertyOrientation };
    let val_ptr = unsafe { props.value(key_ptr as *const c_void) };
    if val_ptr.is_null() {
        return None;
    }
    let cf_type_id = unsafe { CFGetTypeID(Some(&*(val_ptr as *const _))) };
    if cf_type_id != CFNumber::type_id() {
        return None;
    }
    let num: &CFNumber = unsafe { &*(val_ptr as *const CFNumber) };
    let mut orient_val: i32 = 1;
    let ok = unsafe {
        num.value(
            CFNumberType::SInt32Type,
            &mut orient_val as *mut i32 as *mut c_void,
        )
    };
    if ok && (1..=8).contains(&orient_val) {
        Some(ExifOrientation::from_u16(orient_val as u16))
    } else {
        None
    }
}

/// Reads per-frame delay time (in milliseconds) from ImageIO's format-specific sub-dictionaries
/// (`{GIF}`, `{PNG}`, `{WebP}`, `{HEICS}`, `{AVIS}`, `{AVIF}`).
fn read_frame_delay_ms(source: &CGImageSource, index: usize) -> u32 {
    let Some(props) = (unsafe { source.properties_at_index(index, None) }) else {
        return 100;
    };

    let dict_keys = ["{GIF}", "{PNG}", "{WebP}", "{HEICS}", "{AVIS}", "{AVIF}"];
    let delay_keys = ["UnclampedDelayTime", "DelayTime"];

    for dict_name in dict_keys {
        let cf_dict_key = CFString::from_str(dict_name);
        let sub_ptr = unsafe { props.value(cf_dict_key.as_ref() as *const CFString as *const c_void) };
        if sub_ptr.is_null() {
            continue;
        }
        let sub_type = unsafe { CFGetTypeID(Some(&*(sub_ptr as *const _))) };
        if sub_type != CFDictionary::type_id() {
            continue;
        }
        let sub_dict: &CFDictionary = unsafe { &*(sub_ptr as *const CFDictionary) };

        for delay_key in delay_keys {
            let cf_delay_key = CFString::from_str(delay_key);
            let num_ptr =
                unsafe { sub_dict.value(cf_delay_key.as_ref() as *const CFString as *const c_void) };
            if num_ptr.is_null() {
                continue;
            }
            let num_type = unsafe { CFGetTypeID(Some(&*(num_ptr as *const _))) };
            if num_type != CFNumber::type_id() {
                continue;
            }
            let num: &CFNumber = unsafe { &*(num_ptr as *const CFNumber) };
            let mut seconds: f64 = 0.0;
            let ok = unsafe {
                num.value(
                    CFNumberType::Float64Type,
                    &mut seconds as *mut f64 as *mut c_void,
                )
            };
            if ok && seconds.is_finite() && seconds > 0.001 {
                return ((seconds * 1000.0).round() as u32).clamp(16, 10_000);
            }
        }
    }

    100
}

fn unpremultiply_rgba8(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = a as u32;
            px[0] = (((px[0] as u32) * 255 + af / 2) / af).min(255) as u8;
            px[1] = (((px[1] as u32) * 255 + af / 2) / af).min(255) as u8;
            px[2] = (((px[2] as u32) * 255 + af / 2) / af).min(255) as u8;
        }
    }
}

fn uti_to_format_label(uti: &str) -> &'static str {
    let lower = uti.to_ascii_lowercase();
    if lower.contains("heic") || lower.contains("heif") {
        "HEIC"
    } else if lower.contains("avif") || lower.contains("avis") {
        "AVIF"
    } else if lower.contains("jxl") || lower.contains("jpeg-xl") {
        "JXL"
    } else if lower.contains("raw")
        || lower.contains("dng")
        || lower.contains("cr2")
        || lower.contains("cr3")
        || lower.contains("nef")
        || lower.contains("arw")
        || lower.contains("orf")
        || lower.contains("raf")
        || lower.contains("rw2")
        || lower.contains("pef")
    {
        "RAW"
    } else if lower.contains("photoshop") || lower.contains("psd") {
        "PSD"
    } else if lower.contains("exr") {
        "EXR"
    } else if lower.contains("jpeg") {
        "JPEG"
    } else if lower.contains("png") {
        "PNG"
    } else if lower.contains("webp") {
        "WebP"
    } else if lower.contains("gif") {
        "GIF"
    } else if lower.contains("tiff") {
        "TIFF"
    } else {
        "IMAGE"
    }
}

#[allow(dead_code)]
fn _assert_bitmap_info(_: CGBitmapInfo) {}
