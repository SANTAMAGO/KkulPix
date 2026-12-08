//! Automatic encoding detection and decoding tailored for Korean web novels:
//! UTF-8 (with/without BOM), CP949 (Windows-949 / UHC), EUC-KR (KS X 1001), and UTF-16 LE/BE.

use hv_core::TextEncodingPreference;

/// Detected or explicitly selected text encoding for a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedEncoding {
    Utf8Bom,
    Utf8,
    Cp949,
    EucKr,
    Utf16Le,
    Utf16Be,
}

impl DetectedEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8Bom => "UTF-8 (BOM)",
            Self::Utf8 => "UTF-8",
            Self::Cp949 => "CP949",
            Self::EucKr => "EUC-KR",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
        }
    }

    pub fn from_preference(pref: TextEncodingPreference, sample: &[u8]) -> Self {
        match pref {
            TextEncodingPreference::Auto => detect_encoding(sample),
            TextEncodingPreference::Utf8 => {
                if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    Self::Utf8Bom
                } else {
                    Self::Utf8
                }
            }
            TextEncodingPreference::Cp949 => Self::Cp949,
            TextEncodingPreference::EucKr => Self::EucKr,
            TextEncodingPreference::Utf16Le => Self::Utf16Le,
            TextEncodingPreference::Utf16Be => Self::Utf16Be,
        }
    }

    /// Leading BOM byte length if present at offset 0 of `sample`.
    pub fn bom_len(self, sample: &[u8]) -> usize {
        match self {
            Self::Utf8Bom if sample.starts_with(&[0xEF, 0xBB, 0xBF]) => 3,
            Self::Utf16Le if sample.starts_with(&[0xFF, 0xFE]) => 2,
            Self::Utf16Be if sample.starts_with(&[0xFE, 0xFF]) => 2,
            _ => 0,
        }
    }

    pub fn is_utf16(self) -> bool {
        matches!(self, Self::Utf16Le | Self::Utf16Be)
    }
}

/// Automatically detects whether `sample` is UTF-8 (with/without BOM), CP949, EUC-KR, or UTF-16.
/// Handles truncated multibyte sequences at the end of a fixed-size sample buffer cleanly.
pub fn detect_encoding(sample: &[u8]) -> DetectedEncoding {
    if sample.is_empty() {
        return DetectedEncoding::Utf8;
    }

    // 1. Explicit BOM detection
    if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return DetectedEncoding::Utf8Bom;
    }
    if sample.starts_with(&[0xFF, 0xFE]) {
        return DetectedEncoding::Utf16Le;
    }
    if sample.starts_with(&[0xFE, 0xFF]) {
        return DetectedEncoding::Utf16Be;
    }

    // 2. BOM-less UTF-16 heuristic (NUL-byte parity)
    if sample.len() >= 4 {
        let pairs = sample.len() / 2;
        let mut even_zeros = 0usize;
        let mut odd_zeros = 0usize;
        for i in 0..pairs {
            if sample[i * 2] == 0 {
                even_zeros += 1;
            }
            if sample[i * 2 + 1] == 0 {
                odd_zeros += 1;
            }
        }
        if odd_zeros * 10 > pairs * 3 && even_zeros * 20 < pairs {
            return DetectedEncoding::Utf16Le;
        }
        if even_zeros * 10 > pairs * 3 && odd_zeros * 20 < pairs {
            return DetectedEncoding::Utf16Be;
        }
    }

    // 3. Check strict UTF-8 validity (trimming up to 3 incomplete trailing bytes from sample cut)
    let utf8_trimmed = trim_trailing_incomplete_utf8(sample);
    if let Ok(utf8_str) = std::str::from_utf8(utf8_trimmed) {
        if !utf8_trimmed.iter().any(|&b| b >= 0x80) {
            return DetectedEncoding::Utf8;
        }
        if utf8_str.chars().any(is_hangul_or_cjk) {
            return DetectedEncoding::Utf8;
        }
        // Guard against the rare short EUC-KR/CP949 byte stream that happens to be valid 2-byte UTF-8
        // (e.g. `C2 A1` is both UTF-8 `¡` and EUC-KR `창`).
        let cp949_decoded = decode_bytes(utf8_trimmed, DetectedEncoding::Cp949);
        let cp949_non_ascii = cp949_decoded.chars().filter(|c| !c.is_ascii()).count();
        let cp949_hangul = cp949_decoded.chars().filter(|&c| is_hangul_syllable(c)).count();
        let cp949_repl = cp949_decoded.chars().filter(|&c| c == '\u{FFFD}').count();
        if cp949_repl == 0 && cp949_hangul >= 2 && cp949_hangul * 10 >= cp949_non_ascii * 7 {
            return classify_euckr_vs_cp949(utf8_trimmed);
        }
        return DetectedEncoding::Utf8;
    }

    // 4. Not valid UTF-8 -> distinguish EUC-KR (KS X 1001) vs CP949 (UHC superset)
    classify_euckr_vs_cp949(sample)
}

fn trim_trailing_incomplete_utf8(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    if len == 0 {
        return bytes;
    }
    // Walk back at most 3 bytes to see if the sample cut off a valid multi-byte UTF-8 sequence
    for back in 1..=3.min(len) {
        let idx = len - back;
        let b = bytes[idx];
        let expected_len = if b < 0x80 {
            1
        } else if (0xC2..=0xDF).contains(&b) {
            2
        } else if (0xE0..=0xEF).contains(&b) {
            3
        } else if (0xF0..=0xF4).contains(&b) {
            4
        } else {
            // Continuation byte (`0x80..=0xBF`) or invalid lead -> keep scanning backward
            continue;
        };
        if expected_len > back {
            return &bytes[..idx];
        }
        break;
    }
    bytes
}

#[inline]
fn is_hangul_syllable(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

#[inline]
fn is_hangul_or_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{AC00}'..='\u{D7A3}'
            | '\u{3131}'..='\u{318E}'
            | '\u{1100}'..='\u{11FF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{3040}'..='\u{30FF}'
    )
}

#[inline]
fn is_cp949_trail(b: u8) -> bool {
    matches!(b, 0x41..=0x5A | 0x61..=0x7A | 0x81..=0xFE)
}

#[inline]
fn is_cp949_ext_trail(b: u8) -> bool {
    matches!(b, 0x41..=0x5A | 0x61..=0x7A | 0x81..=0xA0)
}

fn classify_euckr_vs_cp949(sample: &[u8]) -> DetectedEncoding {
    let mut i = 0usize;
    let mut euckr_pairs = 0usize;
    let mut cp949_ext_pairs = 0usize;

    while i < sample.len() {
        let b = sample[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        if i + 1 >= sample.len() {
            // Trailing half-character at end of sample buffer
            break;
        }
        let next = sample[i + 1];
        if (0xA1..=0xFE).contains(&b) && (0xA1..=0xFE).contains(&next) {
            euckr_pairs += 1;
            i += 2;
        } else if ((0x81..=0xA0).contains(&b) && is_cp949_trail(next))
            || ((0xA1..=0xC6).contains(&b) && is_cp949_ext_trail(next))
        {
            cp949_ext_pairs += 1;
            i += 2;
        } else {
            i += 1;
        }
    }

    if cp949_ext_pairs > 0 {
        DetectedEncoding::Cp949
    } else if euckr_pairs > 0 {
        DetectedEncoding::EucKr
    } else {
        DetectedEncoding::Cp949
    }
}

/// Decodes raw bytes into a UTF-8 `String` using `encoding`.
/// Invalid byte sequences are cleanly replaced with `U+FFFD` without aborting the chapter.
pub fn decode_bytes(bytes: &[u8], encoding: DetectedEncoding) -> String {
    match encoding {
        DetectedEncoding::Utf8 | DetectedEncoding::Utf8Bom => {
            let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            String::from_utf8_lossy(trimmed).into_owned()
        }
        DetectedEncoding::Utf16Le => {
            let trimmed = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
            decode_utf16(trimmed, false)
        }
        DetectedEncoding::Utf16Be => {
            let trimmed = bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes);
            decode_utf16(trimmed, true)
        }
        // Per WHATWG standard, CP949 (UHC) is a strict superset of KS X 1001 (EUC-KR):
        // decoding both with CP949 preserves 100% EUC-KR fidelity while also handling any
        // extended Korean syllables appearing later in a file detected as EUC-KR from chunk 0.
        DetectedEncoding::Cp949 | DetectedEncoding::EucKr => decode_cp949_lossy(bytes),
    }
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| {
        if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    char::decode_utf16(units)
        .map(|res| res.unwrap_or('\u{FFFD}'))
        .collect()
}

#[cfg(target_os = "macos")]
mod iconv_ffi {
    use std::ffi::{CStr, c_char, c_int, c_void};

    type IconvT = *mut c_void;
    const ICONV_INVALID: IconvT = usize::MAX as IconvT;

    // Darwin / macOS POSIX errno values
    const E2BIG: i32 = 7;
    const EINVAL: i32 = 22;
    const EILSEQ: i32 = 92;

    #[link(name = "iconv")]
    unsafe extern "C" {
        fn iconv_open(tocode: *const c_char, fromcode: *const c_char) -> IconvT;
        fn iconv(
            cd: IconvT,
            inbuf: *mut *mut c_char,
            inbytesleft: *mut usize,
            outbuf: *mut *mut c_char,
            outbytesleft: *mut usize,
        ) -> usize;
        fn iconv_close(cd: IconvT) -> c_int;
    }

    struct IconvGuard(IconvT);

    impl IconvGuard {
        fn open(to: &CStr, from: &CStr) -> Option<Self> {
            let cd = unsafe { iconv_open(to.as_ptr(), from.as_ptr()) };
            if cd == ICONV_INVALID || cd.is_null() {
                None
            } else {
                Some(Self(cd))
            }
        }
    }

    impl Drop for IconvGuard {
        fn drop(&mut self) {
            if self.0 != ICONV_INVALID && !self.0.is_null() {
                unsafe {
                    iconv_close(self.0);
                }
            }
        }
    }

    pub fn convert_lossy(bytes: &[u8], to: &CStr, from: &CStr, replacement: &[u8]) -> Vec<u8> {
        if bytes.is_empty() {
            return Vec::new();
        }
        let Some(guard) = IconvGuard::open(to, from) else {
            return String::from_utf8_lossy(bytes).into_owned().into_bytes();
        };

        let mut out = Vec::with_capacity(bytes.len().saturating_add(bytes.len() / 2));
        let mut scratch = [0u8; 8192];
        let mut in_ptr = bytes.as_ptr() as *mut c_char;
        let mut in_left = bytes.len();

        // Hard progress bound so malformed input can never stall the loop
        let max_steps = bytes.len().saturating_mul(2).saturating_add(64);
        for _ in 0..max_steps {
            if in_left == 0 {
                break;
            }
            let mut out_ptr = scratch.as_mut_ptr() as *mut c_char;
            let mut out_left = scratch.len();

            let rc = unsafe {
                iconv(
                    guard.0,
                    &mut in_ptr,
                    &mut in_left,
                    &mut out_ptr,
                    &mut out_left,
                )
            };
            let produced = scratch.len() - out_left;
            if produced > 0 {
                out.extend_from_slice(&scratch[..produced]);
            }

            if rc != usize::MAX {
                break;
            }

            match std::io::Error::last_os_error().raw_os_error() {
                Some(E2BIG) => continue,
                Some(EILSEQ) | Some(EINVAL) => {
                    out.extend_from_slice(replacement);
                    if in_left > 0 {
                        in_ptr = unsafe { in_ptr.add(1) };
                        in_left -= 1;
                    }
                    // Reset iconv internal shift state after skipping invalid byte
                    unsafe {
                        iconv(
                            guard.0,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        );
                    }
                }
                _ => break,
            }
        }

        out
    }
}

#[cfg(target_os = "macos")]
fn decode_cp949_lossy(bytes: &[u8]) -> String {
    let utf8_bytes = iconv_ffi::convert_lossy(bytes, c"UTF-8", c"CP949", "\u{FFFD}".as_bytes());
    String::from_utf8(utf8_bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

#[cfg(not(target_os = "macos"))]
fn decode_cp949_lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Encodes a UTF-8 string into CP949 bytes on macOS (helper for tests and fixtures).
#[cfg(target_os = "macos")]
pub fn encode_for_test_cp949(text: &str) -> Vec<u8> {
    iconv_ffi::convert_lossy(text.as_bytes(), c"CP949", c"UTF-8", b"?")
}

#[cfg(not(target_os = "macos"))]
pub fn encode_for_test_cp949(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_utf8_and_utf8_bom_korean_web_novel() {
        let novel = "제1화. 탑의 시작\n\"여기가 어디지?\"\n차가운 바람이 불어왔다.\n";
        assert_eq!(detect_encoding(novel.as_bytes()), DetectedEncoding::Utf8);
        assert_eq!(decode_bytes(novel.as_bytes(), DetectedEncoding::Utf8), novel);

        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(novel.as_bytes());
        assert_eq!(detect_encoding(&with_bom), DetectedEncoding::Utf8Bom);
        assert_eq!(decode_bytes(&with_bom, DetectedEncoding::Utf8Bom), novel);
    }

    #[test]
    fn handles_utf8_sample_cut_mid_hangul_character() {
        // Cut right in the middle of a 3-byte UTF-8 Hangul character
        let text = "안녕하세요 웹소설 테스트입니다";
        let bytes = text.as_bytes();
        let cut = &bytes[..bytes.len() - 1];
        assert_eq!(detect_encoding(cut), DetectedEncoding::Utf8);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detects_and_decodes_euckr_and_cp949_extended_hangul() {
        // Pure KS X 1001 (EUC-KR) text
        let euckr_text = "제1화. 회귀한 마법사\n\"이번 생은 다르게 살겠다.\"\n";
        let euckr_bytes = encode_for_test_cp949(euckr_text);
        assert_eq!(detect_encoding(&euckr_bytes), DetectedEncoding::EucKr);
        assert_eq!(decode_bytes(&euckr_bytes, DetectedEncoding::EucKr), euckr_text);

        // CP949 extended UHC syllables not in KS X 1001 (`뷁`, `똠`, `좍`, `퀭`)
        let cp949_text = "제2화. 뷁과 똠방각하의 좍퀭한 모험!\n";
        let cp949_bytes = encode_for_test_cp949(cp949_text);
        assert_eq!(detect_encoding(&cp949_bytes), DetectedEncoding::Cp949);
        assert_eq!(decode_bytes(&cp949_bytes, DetectedEncoding::Cp949), cp949_text);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cp949_decoder_recovers_cleanly_from_corrupt_bytes() {
        let mut mixed = encode_for_test_cp949("앞부분 ");
        mixed.push(0xFF); // Invalid CP949 byte
        mixed.extend_from_slice(&encode_for_test_cp949(" 뒷부분"));
        let decoded = decode_bytes(&mixed, DetectedEncoding::Cp949);
        assert!(decoded.starts_with("앞부분 "));
        assert!(decoded.contains('\u{FFFD}'));
        assert!(decoded.ends_with(" 뒷부분"));
    }

    #[test]
    fn detects_and_decodes_utf16_le_and_be() {
        let sample = "제10화. 검성\n";
        let mut le = vec![0xFF, 0xFE];
        let mut be = vec![0xFE, 0xFF];
        for u in sample.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
            be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(detect_encoding(&le), DetectedEncoding::Utf16Le);
        assert_eq!(decode_bytes(&le, DetectedEncoding::Utf16Le), sample);
        assert_eq!(detect_encoding(&be), DetectedEncoding::Utf16Be);
        assert_eq!(decode_bytes(&be, DetectedEncoding::Utf16Be), sample);
    }
}
