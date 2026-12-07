//! Embedded ICC profile extraction, ICC profile description parsing,
//! and fast SIMD ICC-to-monitor-ICC color conversion via `moxcms`.

use flate2::read::ZlibDecoder;
use moxcms::{ColorProfile, Layout, TransformOptions};
use std::io::Read;

/// Maximum allowed size of an embedded ICC color profile (4 MiB).
pub const MAX_ICC_PROFILE_BYTES: usize = 4 * 1024 * 1024;

/// Extracts an embedded ICC color profile from JPEG (`APP2`), PNG (`iCCP`), or WebP (`ICCP`)
/// using the default `MAX_ICC_PROFILE_BYTES` limit.
pub fn extract_embedded_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    extract_embedded_icc_with_limit(bytes, MAX_ICC_PROFILE_BYTES)
}

/// Extracts an embedded ICC color profile while strictly capping decompressed/reassembled bytes.
pub fn extract_embedded_icc_with_limit(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if max_bytes < 128 {
        return None;
    }
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return extract_png_iccp(bytes, max_bytes);
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return extract_jpeg_icc(bytes, max_bytes);
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return extract_webp_iccp(bytes, max_bytes);
    }
    None
}

fn extract_png_iccp(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end + 4 > bytes.len() {
            break;
        }

        if chunk_type == b"iCCP" {
            let data = &bytes[data_start..data_end];
            let nul = data.iter().position(|&b| b == 0)?;
            if nul + 2 >= data.len() {
                return None;
            }
            // Compression method 0 = zlib/deflate
            if data[nul + 1] != 0 {
                return None;
            }
            let compressed = &data[nul + 2..];
            let mut decoder = ZlibDecoder::new(compressed).take((max_bytes as u64).saturating_add(1));
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            if out.len() > max_bytes || out.len() < 128 {
                return None;
            }
            return Some(out);
        }

        if chunk_type == b"IDAT" || chunk_type == b"IEND" {
            break;
        }
        pos = data_end + 4;
    }
    None
}

fn extract_jpeg_icc(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    const HEADER: &[u8; 12] = b"ICC_PROFILE\0";

    let mut pos = 2usize;
    let mut expected_total: Option<u8> = None;
    let mut chunks: Vec<(u8, &[u8])> = Vec::new();

    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        // Skip fill 0xFF bytes
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        // SOS (0xDA) or EOI (0xD9) -> stop scanning headers
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // Standalone markers without length
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }

        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[pos + 2..pos + seg_len];

        // APP2 marker = 0xE2
        if marker == 0xE2 && payload.len() > 14 && &payload[..12] == HEADER {
            let seq = payload[12];
            let total = payload[13];
            if seq >= 1 && total >= 1 && seq <= total {
                expected_total = Some(total);
                chunks.push((seq, &payload[14..]));
            }
        }

        pos += seg_len;
    }

    let total = expected_total? as usize;
    if chunks.is_empty() {
        return None;
    }

    let mut ordered: Vec<Option<&[u8]>> = vec![None; total];
    for (seq, data) in chunks {
        let idx = (seq - 1) as usize;
        if idx < total && ordered[idx].is_none() {
            ordered[idx] = Some(data);
        }
    }

    if ordered.iter().any(|c| c.is_none()) {
        return None;
    }

    let total_len: usize = ordered
        .iter()
        .flatten()
        .try_fold(0usize, |acc, c| acc.checked_add(c.len()))?;
    if total_len < 128 || total_len > max_bytes {
        return None;
    }
    let mut icc = Vec::with_capacity(total_len);
    for part in ordered.into_iter().flatten() {
        icc.extend_from_slice(part);
    }
    Some(icc)
}

fn extract_webp_iccp(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;
        let data_end = data_start.checked_add(chunk_len)?;
        if data_end > bytes.len() {
            break;
        }
        if fourcc == b"ICCP" {
            if chunk_len >= 128 && chunk_len <= max_bytes {
                return Some(bytes[data_start..data_end].to_vec());
            }
            return None;
        }
        // Chunks in RIFF are padded to even byte boundaries
        pos = data_end + (chunk_len & 1);
    }
    None
}

/// Reads the human-readable profile description (`desc` tag) from raw ICC profile bytes.
pub fn icc_profile_description(icc: &[u8]) -> Option<String> {
    if icc.len() < 132 {
        return None;
    }
    let tag_count = u32::from_be_bytes(icc[128..132].try_into().ok()?) as usize;
    let table_end = 132usize.checked_add(tag_count.checked_mul(12)?)?;
    if table_end > icc.len() {
        return None;
    }

    for i in 0..tag_count {
        let entry = 132 + i * 12;
        let sig = &icc[entry..entry + 4];
        if sig != b"desc" {
            continue;
        }
        let offset = u32::from_be_bytes(icc[entry + 4..entry + 8].try_into().ok()?) as usize;
        let size = u32::from_be_bytes(icc[entry + 8..entry + 12].try_into().ok()?) as usize;
        let end = offset.checked_add(size)?;
        if end > icc.len() || size < 12 {
            return None;
        }
        let tag = &icc[offset..end];
        let type_sig = &tag[0..4];

        // ICC v2 'desc' (ASCII description)
        if type_sig == b"desc" && tag.len() >= 12 {
            let ascii_len = u32::from_be_bytes(tag[8..12].try_into().ok()?) as usize;
            let str_end = 12usize.saturating_add(ascii_len).min(tag.len());
            let raw = &tag[12..str_end];
            let trimmed = raw
                .split(|&b| b == 0)
                .next()
                .unwrap_or(raw);
            let s = String::from_utf8_lossy(trimmed).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }

        // ICC v4 'mluc' (multiLocalizedUnicodeType, UTF-16BE)
        if type_sig == b"mluc" && tag.len() >= 28 {
            let rec_count = u32::from_be_bytes(tag[8..12].try_into().ok()?) as usize;
            if rec_count == 0 {
                return None;
            }
            let str_len = u32::from_be_bytes(tag[20..24].try_into().ok()?) as usize;
            let str_off = u32::from_be_bytes(tag[24..28].try_into().ok()?) as usize;
            let str_end = str_off.checked_add(str_len)?;
            if str_end <= tag.len() && str_len >= 2 {
                let u16s: Vec<u16> = tag[str_off..str_end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                let s = String::from_utf16_lossy(&u16s)
                    .trim_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }

    None
}

/// Converts RGBA8 pixels in-place from `src_icc` (defaults to sRGB if None)
/// into the active monitor's ICC profile `dst_icc` using `moxcms`.
pub fn convert_rgba8_to_monitor_icc(
    rgba: &mut [u8],
    src_icc: Option<&[u8]>,
    dst_icc: &[u8],
) -> Result<(), String> {
    if rgba.is_empty() || dst_icc.is_empty() {
        return Ok(());
    }
    if src_icc.is_some_and(|s| s == dst_icc) {
        return Ok(());
    }

    let src_profile = match src_icc {
        Some(bytes) => ColorProfile::new_from_slice(bytes).unwrap_or_else(|_| ColorProfile::new_srgb()),
        None => ColorProfile::new_srgb(),
    };
    let dst_profile = ColorProfile::new_from_slice(dst_icc)
        .map_err(|e| format!("invalid monitor ICC profile: {e:?}"))?;

    let transform = src_profile
        .create_transform_8bit(
            Layout::Rgba,
            &dst_profile,
            Layout::Rgba,
            TransformOptions::default(),
        )
        .map_err(|e| format!("failed to create ICC transform: {e:?}"))?;

    // Process in 64 KiB cache-friendly slices (16,384 RGBA pixels at a time)
    // so peak temporary RAM stays negligible even for 50MP+ images.
    const CHUNK_BYTES: usize = 16_384 * 4;
    let mut scratch = vec![0u8; rgba.len().min(CHUNK_BYTES)];
    for chunk in rgba.chunks_mut(CHUNK_BYTES) {
        let len = chunk.len();
        let dst_slice = &mut scratch[..len];
        transform
            .transform(chunk, dst_slice)
            .map_err(|e| format!("ICC transform execution failed: {e:?}"))?;
        chunk.copy_from_slice(dst_slice);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srgb_red_into_display_p3_preserving_alpha() {
        let p3 = ColorProfile::new_display_p3();
        let p3_icc = p3.encode().expect("encode Display P3 ICC");

        // Pure sRGB red with alpha 200
        let mut pixels = vec![255u8, 0, 0, 200, 0, 255, 0, 128];
        convert_rgba8_to_monitor_icc(&mut pixels, None, &p3_icc).unwrap();

        // In Display P3 (wider gamut), sRGB red maps to a slightly less saturated P3 red
        // (R < 255, G > 0) while alpha MUST remain untouched.
        assert!(pixels[0] < 250 && pixels[0] > 210, "unexpected P3 R: {}", pixels[0]);
        assert!(pixels[1] > 40 && pixels[1] < 100, "unexpected P3 G: {}", pixels[1]);
        assert_eq!(pixels[3], 200);
        assert_eq!(pixels[7], 128);
    }

    #[test]
    fn parses_icc_description_from_generated_profile() {
        let p3 = ColorProfile::new_display_p3();
        let p3_icc = p3.encode().expect("encode Display P3 ICC");
        let desc = icc_profile_description(&p3_icc);
        assert!(desc.is_some(), "expected description tag in encoded Display P3 ICC");
    }

    #[test]
    fn extracts_reassembled_jpeg_app2_icc() {
        // Synthetic JPEG SOI + two APP2 ICC_PROFILE chunks + EOI
        let payload_a = vec![0xAAu8; 80];
        let payload_b = vec![0xBBu8; 80];
        let mut jpeg = vec![0xFF, 0xD8];

        for (seq, part) in [(1u8, &payload_a), (2u8, &payload_b)] {
            let seg_len = (2 + 12 + 2 + part.len()) as u16;
            jpeg.push(0xFF);
            jpeg.push(0xE2);
            jpeg.extend_from_slice(&seg_len.to_be_bytes());
            jpeg.extend_from_slice(b"ICC_PROFILE\0");
            jpeg.push(seq);
            jpeg.push(2);
            jpeg.extend_from_slice(part);
        }
        jpeg.extend_from_slice(&[0xFF, 0xD9]);

        let extracted = extract_embedded_icc(&jpeg).expect("should extract JPEG ICC");
        assert_eq!(extracted.len(), 160);
        assert_eq!(&extracted[..80], payload_a.as_slice());
        assert_eq!(&extracted[80..], payload_b.as_slice());
    }

    #[test]
    fn png_iccp_decompression_enforces_byte_limit() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        // Highly compressible 16 KiB payload (simulates an iCCP zlib decompression bomb)
        let raw_icc = vec![0x55u8; 16_384];
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&raw_icc).unwrap();
        let compressed = enc.finish().unwrap();

        // Build minimal PNG with iCCP chunk
        let mut chunk_data = Vec::new();
        chunk_data.extend_from_slice(b"bomb\0");
        chunk_data.push(0); // zlib deflate
        chunk_data.extend_from_slice(&compressed);

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&(chunk_data.len() as u32).to_be_bytes());
        png.extend_from_slice(b"iCCP");
        png.extend_from_slice(&chunk_data);
        png.extend_from_slice(&[0u8; 4]); // CRC placeholder (not validated by parser)

        // Tight 1 KiB limit must reject the 16 KiB decompressed profile
        assert!(extract_embedded_icc_with_limit(&png, 1024).is_none());
        // Generous 32 KiB limit must succeed
        let ok = extract_embedded_icc_with_limit(&png, 32_768).unwrap();
        assert_eq!(ok.len(), 16_384);
    }
}
