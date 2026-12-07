//! Parses AI image generation metadata from PNG chunks (`tEXt`, `iTXt`, `zTXt`)
//! and JPEG/WebP EXIF `UserComment` (Tag 0x9286).
//!
//! Supported formats:
//! - Stable Diffusion WebUI (Automatic1111, Forge, SD.Next, InvokeAI `parameters`)
//! - ComfyUI (`prompt` / `workflow` JSON graphs)
//! - NovelAI (`Software: NovelAI`, `Description`, `Comment` JSON)

use exif::{In, Tag, Value};
use flate2::read::ZlibDecoder;
use hv_core::AiGenerationInfo;
use std::collections::HashMap;
use std::io::{Cursor, Read};

/// Extracts AI generation prompt metadata from raw image bytes (PNG, JPEG, WebP, etc.).
pub fn parse_ai_metadata(bytes: &[u8]) -> Option<AiGenerationInfo> {
    // 1. PNG text chunks (`tEXt`, `iTXt`, `zTXt`)
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let chunks = extract_png_text_chunks(bytes);
        if let Some(info) = parse_from_png_chunks(&chunks) {
            return Some(info);
        }
    }

    // 2. EXIF UserComment (used by A1111/Forge when saving JPEG or WebP)
    if let Some(comment) = extract_exif_user_comment(bytes)
        && let Some(info) = parse_text_payload(&comment)
    {
        return Some(info);
    }

    None
}

/// Maximum PNG text chunk keyword length per the W3C PNG specification (1–79 bytes).
const MAX_PNG_KEYWORD_BYTES: usize = 79;
/// Maximum final stored UTF-8 bytes (`key.len() + val.len()`) accepted for a single PNG metadata chunk (4 MiB).
const MAX_TEXT_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total final stored UTF-8 metadata bytes accumulated across all PNG text chunks (8 MiB).
const MAX_TOTAL_METADATA_BYTES: usize = 8 * 1024 * 1024;

fn extract_png_text_chunks(bytes: &[u8]) -> HashMap<String, String> {
    extract_png_text_chunks_with_limits(bytes, MAX_TEXT_CHUNK_BYTES, MAX_TOTAL_METADATA_BYTES)
}

fn extract_png_text_chunks_with_limits(
    bytes: &[u8],
    max_chunk_bytes: usize,
    max_total_bytes: usize,
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut pos = 8usize;
    let mut total_bytes = 0usize;

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            break;
        };
        if data_end + 4 > bytes.len() {
            break;
        }
        let data = &bytes[data_start..data_end];
        let remaining = max_total_bytes.saturating_sub(total_bytes);
        let chunk_budget = max_chunk_bytes.min(remaining);

        match chunk_type {
            b"tEXt" if chunk_budget > 0 => {
                if let Some((key, val)) = parse_text_chunk(data, chunk_budget) {
                    let stored = key.len().saturating_add(val.len());
                    if stored <= chunk_budget {
                        total_bytes = total_bytes.saturating_add(stored);
                        map.insert(key, val);
                    }
                }
            }
            b"zTXt" if chunk_budget > 0 => {
                if let Some((key, val)) = parse_ztxt_chunk(data, chunk_budget) {
                    let stored = key.len().saturating_add(val.len());
                    if stored <= chunk_budget {
                        total_bytes = total_bytes.saturating_add(stored);
                        map.insert(key, val);
                    }
                }
            }
            b"iTXt" if chunk_budget > 0 => {
                if let Some((key, val)) = parse_itxt_chunk(data, chunk_budget) {
                    let stored = key.len().saturating_add(val.len());
                    if stored <= chunk_budget {
                        total_bytes = total_bytes.saturating_add(stored);
                        map.insert(key, val);
                    }
                }
            }
            b"IEND" => break,
            _ => {}
        }

        pos = data_end + 4; // skip CRC
    }

    map
}

/// Validates PNG keyword length (`1..=79` bytes) BEFORE allocating and checks it fits `chunk_budget`.
fn parse_png_keyword(raw_key: &[u8], chunk_budget: usize) -> Option<String> {
    if raw_key.is_empty() || raw_key.len() > MAX_PNG_KEYWORD_BYTES {
        return None;
    }
    decode_latin1_or_utf8_bounded(raw_key, chunk_budget)
}

fn parse_text_chunk(data: &[u8], chunk_budget: usize) -> Option<(String, String)> {
    let nul = data.iter().position(|&b| b == 0)?;
    let key = parse_png_keyword(&data[..nul], chunk_budget)?;
    let val_budget = chunk_budget.checked_sub(key.len())?;
    let val = decode_latin1_or_utf8_bounded(&data[nul + 1..], val_budget)?;
    Some((key, val))
}

fn parse_ztxt_chunk(data: &[u8], chunk_budget: usize) -> Option<(String, String)> {
    let nul = data.iter().position(|&b| b == 0)?;
    if nul + 2 > data.len() || data[nul + 1] != 0 {
        return None;
    }
    let key = parse_png_keyword(&data[..nul], chunk_budget)?;
    let val_budget = chunk_budget.checked_sub(key.len())?;
    let raw = zlib_decompress_bounded(&data[nul + 2..], val_budget)?;
    let val = decode_latin1_or_utf8_bounded(&raw, val_budget)?;
    Some((key, val))
}

fn parse_itxt_chunk(data: &[u8], chunk_budget: usize) -> Option<(String, String)> {
    let nul1 = data.iter().position(|&b| b == 0)?;
    if nul1 + 3 > data.len() {
        return None;
    }
    let key = parse_png_keyword(&data[..nul1], chunk_budget)?;
    let val_budget = chunk_budget.checked_sub(key.len())?;
    let comp_flag = data[nul1 + 1];
    let comp_method = data[nul1 + 2];
    let rest = &data[nul1 + 3..];
    let nul2 = rest.iter().position(|&b| b == 0)?; // language tag
    let rest = &rest[nul2 + 1..];
    let nul3 = rest.iter().position(|&b| b == 0)?; // translated keyword
    let text_bytes = &rest[nul3 + 1..];

    let val = if comp_flag == 1 && comp_method == 0 {
        let raw = zlib_decompress_bounded(text_bytes, val_budget)?;
        decode_utf8_lossy_bounded(&raw, val_budget)?
    } else if comp_flag == 0 {
        decode_utf8_lossy_bounded(text_bytes, val_budget)?
    } else {
        return None;
    };
    Some((key, val))
}

fn zlib_decompress_bounded(compressed: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(compressed).take((max_bytes as u64).saturating_add(1));
    let mut buf = Vec::new();
    decoder.read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

/// Decodes valid UTF-8 or Latin-1 into a `String`, validating the FINAL UTF-8 byte length against
/// `max_utf8_bytes` BEFORE allocating (accounting for Latin-1 `0x80..=0xFF` expanding to 2 bytes).
fn decode_latin1_or_utf8_bounded(bytes: &[u8], max_utf8_bytes: usize) -> Option<String> {
    if bytes.len() > max_utf8_bytes {
        return None;
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Some(s.to_owned());
    }
    let mut utf8_len = 0usize;
    for &b in bytes {
        utf8_len = utf8_len.saturating_add(if b < 0x80 { 1 } else { 2 });
        if utf8_len > max_utf8_bytes {
            return None;
        }
    }
    let mut out = String::with_capacity(utf8_len);
    for &b in bytes {
        out.push(b as char);
    }
    Some(out)
}

/// Decodes lossy UTF-8 into a `String`, validating the FINAL UTF-8 byte length (including 3-byte
/// `U+FFFD` replacement characters) against `max_utf8_bytes` BEFORE allocating.
fn decode_utf8_lossy_bounded(bytes: &[u8], max_utf8_bytes: usize) -> Option<String> {
    if bytes.len() > max_utf8_bytes {
        return None;
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Some(s.to_owned());
    }
    let mut utf8_len = 0usize;
    for chunk in bytes.utf8_chunks() {
        utf8_len = utf8_len.saturating_add(chunk.valid().len());
        if !chunk.invalid().is_empty() {
            utf8_len = utf8_len.saturating_add(3);
        }
        if utf8_len > max_utf8_bytes {
            return None;
        }
    }
    let mut out = String::with_capacity(utf8_len);
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            out.push('\u{FFFD}');
        }
    }
    Some(out)
}

fn extract_exif_user_comment(bytes: &[u8]) -> Option<String> {
    let mut cursor = Cursor::new(bytes);
    let exif = exif::Reader::new().read_from_container(&mut cursor).ok()?;
    let field = exif.get_field(Tag::UserComment, In::PRIMARY)?;

    let raw = match &field.value {
        Value::Undefined(v, _) => v.as_slice(),
        Value::Ascii(v) => v.first()?.as_slice(),
        _ => return None,
    };

    if raw.len() >= 8 && &raw[..8] == b"UNICODE\0" {
        return decode_utf16_auto(&raw[8..]);
    }
    if raw.len() >= 8 && &raw[..5] == b"ASCII" {
        return Some(String::from_utf8_lossy(&raw[8..]).trim_matches('\0').to_string());
    }
    Some(String::from_utf8_lossy(raw).trim_matches('\0').to_string())
}

fn decode_utf16_auto(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 2 {
        return None;
    }
    // Heuristic: A1111 writes UTF-16BE (`0x00, ascii`); check whether even or odd bytes are mostly 0
    let pairs = bytes.len() / 2;
    let sample = pairs.min(32);
    let mut even_zeros = 0usize;
    let mut odd_zeros = 0usize;
    for i in 0..sample {
        if bytes[i * 2] == 0 {
            even_zeros += 1;
        }
        if bytes[i * 2 + 1] == 0 {
            odd_zeros += 1;
        }
    }
    let big_endian = even_zeros >= odd_zeros;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            if big_endian {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    let decoded = String::from_utf16_lossy(&units);
    let trimmed = decoded.trim_matches('\0').trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_from_png_chunks(chunks: &HashMap<String, String>) -> Option<AiGenerationInfo> {
    // 1. Automatic1111 / Forge / SD.Next (`parameters` chunk)
    if let Some(params) = chunks.get("parameters")
        && let Some(info) = parse_a1111_parameters(params)
    {
        return Some(info);
    }

    // 2. NovelAI (`Software: NovelAI` + `Description` + `Comment` JSON)
    if chunks
        .get("Software")
        .is_some_and(|s| s.to_ascii_lowercase().contains("novelai"))
    {
        let positive = chunks
            .get("Description")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let comment = chunks.get("Comment").cloned().unwrap_or_default();
        let negative = extract_json_string_field(&comment, "uc");
        let mut parameters = Vec::new();
        for (json_key, label) in [
            ("steps", "Steps"),
            ("sampler", "Sampler"),
            ("scale", "CFG Scale"),
            ("seed", "Seed"),
            ("strength", "Strength"),
        ] {
            if let Some(val) = extract_json_scalar_field(&comment, json_key) {
                parameters.push((label.to_string(), val));
            }
        }
        if let Some(src) = chunks.get("Source") {
            parameters.push(("Source".to_string(), src.clone()));
        }

        let mut raw_text = String::new();
        if let Some(ref p) = positive {
            raw_text.push_str(p);
        }
        if let Some(ref n) = negative {
            raw_text.push_str("\nNegative prompt: ");
            raw_text.push_str(n);
        }
        if !comment.is_empty() {
            raw_text.push('\n');
            raw_text.push_str(&comment);
        }

        return Some(AiGenerationInfo {
            generator: "NovelAI".to_string(),
            positive_prompt: positive,
            negative_prompt: negative,
            parameters,
            raw_text,
        });
    }

    // 3. ComfyUI (`prompt` JSON chunk)
    if let Some(prompt_json) = chunks.get("prompt")
        && let Some(info) = parse_comfyui_json(prompt_json)
    {
        return Some(info);
    }

    // 4. Generic `Description` if it looks like A1111 parameters
    if let Some(desc) = chunks.get("Description")
        && desc.contains("Steps:")
    {
        return parse_a1111_parameters(desc);
    }

    None
}

fn parse_text_payload(text: &str) -> Option<AiGenerationInfo> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') && trimmed.contains("\"class_type\"") {
        return parse_comfyui_json(trimmed);
    }
    if trimmed.contains("Steps:") || trimmed.contains("Negative prompt:") {
        return parse_a1111_parameters(trimmed);
    }
    None
}

/// Parses Automatic1111 / Forge `parameters` text format:
/// ```text
/// masterpiece, best quality, 1girl
/// Negative prompt: lowres, bad anatomy
/// Steps: 28, Sampler: Euler a, CFG scale: 7, Seed: 123456, Size: 832x1216, Model: ponyDiffusion
/// ```
pub fn parse_a1111_parameters(raw: &str) -> Option<AiGenerationInfo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Split off the trailing `Steps: ...` metadata line if present
    let (prompt_section, params_line) = if let Some(idx) = trimmed.rfind("\nSteps:") {
        (&trimmed[..idx], Some(&trimmed[idx + 1..]))
    } else if trimmed.starts_with("Steps:") {
        ("", Some(trimmed))
    } else {
        (trimmed, None)
    };

    let (positive_prompt, negative_prompt) =
        if let Some(neg_idx) = prompt_section.find("Negative prompt:") {
            let pos = prompt_section[..neg_idx].trim();
            let neg = prompt_section[neg_idx + "Negative prompt:".len()..].trim();
            (
                (!pos.is_empty()).then(|| pos.to_string()),
                (!neg.is_empty()).then(|| neg.to_string()),
            )
        } else {
            let pos = prompt_section.trim();
            ((!pos.is_empty()).then(|| pos.to_string()), None)
        };

    let mut parameters = Vec::new();
    if let Some(line) = params_line {
        for part in split_a1111_params(line) {
            if let Some((k, v)) = part.split_once(':') {
                let k = k.trim();
                let v = v.trim().trim_matches('"');
                if !k.is_empty() && !v.is_empty() {
                    parameters.push((k.to_string(), v.to_string()));
                }
            }
        }
    }

    if positive_prompt.is_none() && negative_prompt.is_none() && parameters.is_empty() {
        return None;
    }

    Some(AiGenerationInfo {
        generator: "Stable Diffusion (A1111/Forge)".to_string(),
        positive_prompt,
        negative_prompt,
        parameters,
        raw_text: trimmed.to_string(),
    })
}

/// Splits A1111 parameter pairs separated by `, ` while respecting quoted values (`"..."`).
fn split_a1111_params(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                parts.push(line[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < line.len() {
        parts.push(line[start..].trim());
    }
    parts
}

/// Lightweight parser for ComfyUI `prompt` JSON graph (extracts CLIPTextEncode texts and KSampler params).
fn parse_comfyui_json(json: &str) -> Option<AiGenerationInfo> {
    if !json.contains("\"class_type\"") && !json.contains("\"inputs\"") {
        return None;
    }

    let mut text_prompts = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = json[search_from..].find("\"text\"") {
        let abs = search_from + rel;
        if let Some(val) = extract_json_string_after(&json[abs + 6..]) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !text_prompts.iter().any(|p| p == trimmed) {
                text_prompts.push(trimmed.to_string());
            }
        }
        search_from = abs + 6;
    }

    let positive_prompt = text_prompts.first().cloned();
    let negative_prompt = text_prompts.get(1).cloned();

    let mut parameters = Vec::new();
    for (key, label) in [
        ("ckpt_name", "Checkpoint"),
        ("unet_name", "Model"),
        ("steps", "Steps"),
        ("cfg", "CFG"),
        ("sampler_name", "Sampler"),
        ("scheduler", "Scheduler"),
        ("seed", "Seed"),
        ("noise_seed", "Seed"),
    ] {
        if let Some(val) = extract_json_scalar_field(json, key)
            && !parameters.iter().any(|(k, _)| k == label)
        {
            parameters.push((label.to_string(), val));
        }
    }

    Some(AiGenerationInfo {
        generator: "ComfyUI".to_string(),
        positive_prompt,
        negative_prompt,
        parameters,
        raw_text: json.to_string(),
    })
}

fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    extract_json_string_after(&json[idx + needle.len()..])
}

fn extract_json_string_after(slice: &str) -> Option<String> {
    let colon = slice.find(':')?;
    let after = slice[colon + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = after[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn extract_json_scalar_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    let after_key = &json[idx + needle.len()..];
    let colon = after_key.find(':')?;
    let after = after_key[colon + 1..].trim_start();
    if after.starts_with('"') {
        return extract_json_string_after(after_key);
    }
    // Number or boolean literal
    let end = after
        .find([',', '}', ']', '\n', '\r', ' '])
        .unwrap_or(after.len());
    let token = after[..end].trim();
    if token.is_empty() || token.starts_with('[') || token.starts_with('{') {
        None
    } else {
        Some(token.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a1111_stable_diffusion_parameters() {
        let raw = "masterpiece, best quality, sunset over mountains\nNegative prompt: lowres, blurry\nSteps: 30, Sampler: DPM++ 2M Karras, CFG scale: 7.5, Seed: 424242, Size: 1024x1024, Model: flux1-dev";
        let info = parse_a1111_parameters(raw).unwrap();
        assert_eq!(info.generator, "Stable Diffusion (A1111/Forge)");
        assert_eq!(
            info.positive_prompt.as_deref(),
            Some("masterpiece, best quality, sunset over mountains")
        );
        assert_eq!(info.negative_prompt.as_deref(), Some("lowres, blurry"));
        assert!(info
            .parameters
            .contains(&("Steps".to_string(), "30".to_string())));
        assert!(info
            .parameters
            .contains(&("Model".to_string(), "flux1-dev".to_string())));
    }

    #[test]
    fn parses_comfyui_json_prompt() {
        let json = r#"{"3":{"class_type":"KSampler","inputs":{"seed":999,"steps":20,"cfg":6.5,"sampler_name":"euler"}},"6":{"class_type":"CLIPTextEncode","inputs":{"text":"cyberpunk neon city"}},"7":{"class_type":"CLIPTextEncode","inputs":{"text":"watermark, ugly"}}}"#;
        let info = parse_comfyui_json(json).unwrap();
        assert_eq!(info.generator, "ComfyUI");
        assert_eq!(
            info.positive_prompt.as_deref(),
            Some("cyberpunk neon city")
        );
        assert_eq!(info.negative_prompt.as_deref(), Some("watermark, ugly"));
        assert!(info
            .parameters
            .contains(&("Steps".to_string(), "20".to_string())));
    }

    fn append_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        out.extend_from_slice(&0u32.to_be_bytes()); // CRC placeholder (not checked by chunk scanner)
    }

    fn zlib_compress(raw: &[u8]) -> Vec<u8> {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
        enc.write_all(raw).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn png_text_chunks_enforce_keyword_length_1_to_79_bytes() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();

        // Empty keyword (0 bytes) -> rejected
        append_png_chunk(&mut png, b"tEXt", b"\0value");
        // Oversized keyword (80 bytes > 79) -> rejected across tEXt, zTXt, iTXt
        let mut key80_text = vec![b'k'; 80];
        key80_text.push(0);
        key80_text.extend_from_slice(b"value");
        append_png_chunk(&mut png, b"tEXt", &key80_text);

        let mut key80_ztxt = vec![b'z'; 80];
        key80_ztxt.extend_from_slice(&[0, 0]);
        key80_ztxt.extend_from_slice(&zlib_compress(b"value"));
        append_png_chunk(&mut png, b"zTXt", &key80_ztxt);

        let mut key80_itxt = vec![b'i'; 80];
        key80_itxt.extend_from_slice(&[0, 0, 0, 0, 0]);
        key80_itxt.extend_from_slice(b"value");
        append_png_chunk(&mut png, b"iTXt", &key80_itxt);

        // Exactly 79-byte keyword -> accepted
        let key79_str = "a".repeat(79);
        let mut key79_text = key79_str.as_bytes().to_vec();
        key79_text.push(0);
        key79_text.extend_from_slice(b"ok");
        append_png_chunk(&mut png, b"tEXt", &key79_text);

        append_png_chunk(&mut png, b"IEND", &[]);

        let map = extract_png_text_chunks_with_limits(&png, 1024, 4096);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&key79_str).map(String::as_str), Some("ok"));
    }

    #[test]
    fn png_text_chunks_enforce_final_utf8_key_plus_value_and_cumulative_budgets() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();

        // 1. Key (20B) + Value (20B) = 40B > chunk limit (32B), even though value alone <= 32B -> skip
        let mut kv_over = b"01234567890123456789\0".to_vec();
        kv_over.extend_from_slice(b"abcdefghijklmnopqrst");
        append_png_chunk(&mut png, b"tEXt", &kv_over);

        // 2. Latin-1 2x UTF-8 expansion: key "lat" (3B) + 20 bytes of 0xFF -> 3 + 40 = 43B UTF-8 > 32B -> skip
        let mut latin1_text = b"lat\0".to_vec();
        latin1_text.extend_from_slice(&[0xFF; 20]);
        append_png_chunk(&mut png, b"tEXt", &latin1_text);

        // 3. zTXt Latin-1 2x UTF-8 expansion: key "zlat" (4B) + compressed 20x 0xE9 -> 4 + 40 = 44B > 32B -> skip
        let mut latin1_ztxt = b"zlat\0\0".to_vec();
        latin1_ztxt.extend_from_slice(&zlib_compress(&[0xE9; 20]));
        append_png_chunk(&mut png, b"zTXt", &latin1_ztxt);

        // 4. iTXt lossy UTF-8 3x expansion: key "ibad" (4B) + 12 invalid bytes -> 4 + 36 = 40B > 32B -> skip
        let mut lossy_itxt = b"ibad\0\0\0\0\0".to_vec();
        lossy_itxt.extend_from_slice(&[0x80; 12]);
        append_png_chunk(&mut png, b"iTXt", &lossy_itxt);

        // 5. Multi-chunk cumulative cap (total limit = 48B):
        //    "k1" + 22B = 24B (accepted, total=24)
        //    "k2" + 22B = 24B (accepted, total=48)
        //    "k3" + 4B  = 6B  (would be 54B > 48B -> skipped)
        let mut ok1 = b"k1\0".to_vec();
        ok1.extend_from_slice(&[b'1'; 22]);
        append_png_chunk(&mut png, b"tEXt", &ok1);

        let mut ok2 = b"k2\0".to_vec();
        ok2.extend_from_slice(&[b'2'; 22]);
        append_png_chunk(&mut png, b"tEXt", &ok2);

        append_png_chunk(&mut png, b"tEXt", b"k3\0abcd");
        append_png_chunk(&mut png, b"IEND", &[]);

        let map = extract_png_text_chunks_with_limits(&png, 32, 48);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("k1").map(String::len), Some(22));
        assert_eq!(map.get("k2").map(String::len), Some(22));
        assert!(!map.contains_key("k3"));
        assert!(!map.contains_key("lat"));
        assert!(!map.contains_key("zlat"));
        assert!(!map.contains_key("ibad"));
    }

    #[test]
    fn png_with_oversized_text_skips_metadata_but_decodes_pixels_cleanly() {
        let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([42, 84, 126, 255]));
        let mut base_png = Vec::new();
        img.write_to(&mut Cursor::new(&mut base_png), image::ImageFormat::Png)
            .unwrap();

        fn append_valid_crc_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
            let mut crc_hasher = flate2::Crc::new();
            crc_hasher.update(chunk_type);
            crc_hasher.update(payload);
            out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            out.extend_from_slice(chunk_type);
            out.extend_from_slice(payload);
            out.extend_from_slice(&crc_hasher.sum().to_be_bytes());
        }

        // Inject (1) an oversized >4 MiB zTXt bomb chunk, (2) an invalid 100-byte keyword tEXt chunk,
        // and (3) a normal A1111 `parameters` chunk right before IEND.
        let iend_pos = base_png.len() - 12;
        let mut with_meta = base_png[..iend_pos].to_vec();

        let mut bomb_ztxt = b"huge\0\0".to_vec();
        bomb_ztxt.extend_from_slice(&zlib_compress(&vec![b'A'; MAX_TEXT_CHUNK_BYTES + 1024]));
        append_valid_crc_chunk(&mut with_meta, b"zTXt", &bomb_ztxt);

        let mut bad_kw = vec![b'x'; 100];
        bad_kw.push(0);
        bad_kw.extend_from_slice(b"ignored");
        append_valid_crc_chunk(&mut with_meta, b"tEXt", &bad_kw);

        let params = b"parameters\0masterpiece, sunny sky\nSteps: 20, Sampler: Euler";
        append_valid_crc_chunk(&mut with_meta, b"tEXt", params);
        with_meta.extend_from_slice(&base_png[iend_pos..]);

        let decoded = crate::decode_image_with_ext(&with_meta, Some("png")).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 16));
        let ai = decoded
            .ai_info
            .expect("normal A1111 PNG metadata must still parse after skipping oversized chunks");
        assert_eq!(ai.positive_prompt.as_deref(), Some("masterpiece, sunny sky"));
    }
}
