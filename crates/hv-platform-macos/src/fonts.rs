//! macOS Core Text dynamic system font discovery and file-verified CJK cascade resolution.
//!
//! Uses Apple's official `CTFontCopyDefaultCascadeListForLanguages` to discover system font
//! candidates and file paths (including macOS MobileAsset `PingFang.ttc` or reserved
//! `PingFangUI.ttc`), then opens the actual `.ttc` / `.ttf` / `.otf` container directly via
//! `skrifa` to verify the exact real face index by PostScript name (including `fvar` named
//! instances for variable font collections).
//!
//! Never trusts Core Text's expanded variation-descriptor array index as a TTC face index,
//! never substitutes an arbitrary in-bounds index when a PostScript name cannot be matched,
//! and never bundles proprietary Apple fonts.

use skrifa::MetadataProvider as _;
use skrifa::raw::{FileRef, FontRef, TableProvider as _};
use skrifa::string::StringId;
use std::path::{Path, PathBuf};

/// A resolved macOS system font file with its verified PostScript name and real file face index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSystemFont {
    pub postscript_name: String,
    pub path: PathBuf,
    pub ttc_index: u32,
}

/// Resolved CJK font cascade sets for Sans-serif, Serif, and Monospace UI / TXT rendering.
#[derive(Debug, Clone, Default)]
pub struct CjkFontSet {
    /// Primary verified Sans-serif CJK fonts (first valid face per language slot).
    pub sans: Vec<ResolvedSystemFont>,
    /// Primary verified Serif CJK fonts (first valid face per language slot).
    pub serif: Vec<ResolvedSystemFont>,
    /// Ordered per-language fallback chains for Sans-serif (so the renderer can transparently
    /// advance to the next candidate in the same regional slot if candidate #1 fails validation).
    pub sans_slots: Vec<Vec<ResolvedSystemFont>>,
    /// Ordered per-language fallback chains for Serif.
    pub serif_slots: Vec<Vec<ResolvedSystemFont>>,
    /// Extra CJK punctuation / symbol fallback fonts (e.g. `CJKSymbolsFallback.ttc`).
    pub symbols: Vec<ResolvedSystemFont>,
}

/// Returns `true` if face `ttc_index` in `bytes` has renderer-drawable standard outlines
/// (`glyf`, `CFF`, or `CFF2`) that `skrifa` / `egui` can rasterize.
///
/// Rejects Apple-proprietary `hvgl`-only fonts such as `PingFangUI.ttc` whose `cmap` claims to
/// support CJK characters but produces blank invisible glyphs in `skrifa`.
pub fn font_has_drawable_outlines(bytes: &[u8], ttc_index: u32) -> bool {
    let Ok(font) = FontRef::from_index(bytes, ttc_index) else {
        return false;
    };
    font.outline_glyphs().format().is_some()
}

/// Returns the actual number of font faces stored in `bytes` (`1` for a single `.ttf`/`.otf`,
/// `ttc.len()` for a TrueType Collection `.ttc`), or `None` if `bytes` is not a valid container.
pub fn font_face_count(bytes: &[u8]) -> Option<u32> {
    match FileRef::new(bytes).ok()? {
        FileRef::Font(_) => Some(1),
        FileRef::Collection(ttc) => Some(ttc.len()),
    }
}

fn font_has_string_id_eq(font: &FontRef<'_>, id: StringId, target: &str) -> bool {
    font.localized_strings(id)
        .any(|s| s.chars().eq(target.chars()))
}

fn face_matches_exact_postscript_name(font: &FontRef<'_>, target_ps_name: &str) -> bool {
    font_has_string_id_eq(font, StringId::POSTSCRIPT_NAME, target_ps_name)
}

fn face_matches_fvar_instance_postscript_name(font: &FontRef<'_>, target_ps_name: &str) -> bool {
    let Ok(fvar) = font.fvar() else {
        return false;
    };
    let Ok(instances) = fvar.instances() else {
        return false;
    };
    for instance in instances.iter().flatten() {
        if let Some(ps_id) = instance.post_script_name_id
            && font_has_string_id_eq(font, ps_id, target_ps_name)
        {
            return true;
        }
    }
    false
}

/// Resolves the REAL file-level font face index for `target_ps_name` by inspecting `bytes`
/// directly (distinguishing single sfnt files from TrueType Collections).
///
/// - Pass 1: exact `name` table PostScript name (`nameID = 6`) match across all real faces.
/// - Pass 2: exact `fvar` named-instance PostScript name match (handles variable font collections
///   such as macOS `PingFangUI.ttc`, where `PingFangSC-Regular` is a named instance of face `20`
///   `PingFangSC-Medium` and `PingFangTC-Regular` is a named instance of face `21` `PingFangTC-Medium`).
/// - Returns `None` if `bytes` is invalid or `target_ps_name` cannot be stably matched — NEVER
///   substitutes index `0` or an arbitrary in-bounds face index.
pub fn resolve_ttc_index_in_bytes(bytes: &[u8], target_ps_name: &str) -> Option<u32> {
    if target_ps_name.is_empty() {
        return None;
    }
    match FileRef::new(bytes).ok()? {
        FileRef::Font(font) => {
            if face_matches_exact_postscript_name(&font, target_ps_name)
                || face_matches_fvar_instance_postscript_name(&font, target_ps_name)
            {
                Some(0)
            } else {
                None
            }
        }
        FileRef::Collection(ttc) => {
            let count = ttc.len();
            // Pass 1: exact face PostScript name match
            for idx in 0..count {
                if let Ok(font) = ttc.get(idx)
                    && face_matches_exact_postscript_name(&font, target_ps_name)
                {
                    return Some(idx);
                }
            }
            // Pass 2: variable font `fvar` named-instance PostScript name match
            for idx in 0..count {
                if let Ok(font) = ttc.get(idx)
                    && face_matches_fvar_instance_postscript_name(&font, target_ps_name)
                {
                    return Some(idx);
                }
            }
            None
        }
    }
}

/// Reads `path` and resolves the real file-level face index matching `target_ps_name`.
/// Returns `None` if the file cannot be read, is corrupt, or does not contain `target_ps_name`.
pub fn resolve_ttc_index_in_file(path: &Path, target_ps_name: &str) -> Option<u32> {
    let bytes = std::fs::read(path).ok()?;
    resolve_ttc_index_in_bytes(&bytes, target_ps_name)
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{CjkFontSet, ResolvedSystemFont, resolve_ttc_index_in_file};
    use std::ffi::{CStr, c_char, c_void};
    use std::path::PathBuf;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFURLRef = *const c_void;
    type CTFontRef = *const c_void;
    type CTFontDescriptorRef = *const c_void;
    type CFIndex = isize;
    type CFStringEncoding = u32;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const K_CF_URL_POSIX_PATH_STYLE: CFIndex = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: bool,
        ) -> CFStringRef;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> bool;
        fn CFArrayCreate(
            alloc: CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            callbacks: *const c_void,
        ) -> CFArrayRef;
        fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> CFTypeRef;
        fn CFURLCopyFileSystemPath(an_url: CFURLRef, path_style: CFIndex) -> CFStringRef;
        static kCFTypeArrayCallBacks: c_void;
    }

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        static kCTFontNameAttribute: CFStringRef;
        static kCTFontURLAttribute: CFStringRef;
        fn CTFontCreateWithName(
            name: CFStringRef,
            size: f64,
            matrix: *const c_void,
        ) -> CTFontRef;
        fn CTFontCopyFontDescriptor(font: CTFontRef) -> CTFontDescriptorRef;
        fn CTFontCopyDefaultCascadeListForLanguages(
            font: CTFontRef,
            language_pref_list: CFArrayRef,
        ) -> CFArrayRef;
        fn CTFontDescriptorCopyAttribute(
            descriptor: CTFontDescriptorRef,
            attribute: CFStringRef,
        ) -> CFTypeRef;
    }

    struct CfOwned(CFTypeRef);

    impl CfOwned {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }
        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_string_from_str(s: &str) -> Option<CfOwned> {
        let ptr = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                false,
            )
        };
        CfOwned::new(ptr)
    }

    fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
        if cf_str.is_null() {
            return None;
        }
        unsafe {
            let len = CFStringGetLength(cf_str);
            let max_bytes = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
            if max_bytes <= 0 {
                return None;
            }
            let mut buf = vec![0u8; max_bytes as usize];
            if CFStringGetCString(
                cf_str,
                buf.as_mut_ptr() as *mut c_char,
                max_bytes,
                K_CF_STRING_ENCODING_UTF8,
            ) {
                let cstr = CStr::from_ptr(buf.as_ptr() as *const c_char);
                cstr.to_str().ok().map(str::to_owned)
            } else {
                None
            }
        }
    }

    fn resolve_descriptor(desc: CTFontDescriptorRef) -> Option<ResolvedSystemFont> {
        if desc.is_null() {
            return None;
        }
        let ps_owned = CfOwned::new(unsafe {
            CTFontDescriptorCopyAttribute(desc, kCTFontNameAttribute)
        })?;
        let ps_name = cf_string_to_rust(ps_owned.as_ptr())?;

        let url_owned = CfOwned::new(unsafe {
            CTFontDescriptorCopyAttribute(desc, kCTFontURLAttribute)
        })?;
        let path_cf = CfOwned::new(unsafe {
            CFURLCopyFileSystemPath(url_owned.as_ptr(), K_CF_URL_POSIX_PATH_STYLE)
        })?;
        let path_str = cf_string_to_rust(path_cf.as_ptr())?;
        let path = PathBuf::from(&path_str);
        if !path.is_file() {
            return None;
        }

        // Verify the real TTC / sfnt face index directly from the font file itself!
        // Never use Core Text's expanded variation-descriptor array position as a file index,
        // and skip the candidate completely if the PostScript name cannot be matched in the file.
        let Some(ttc_index) = resolve_ttc_index_in_file(&path, &ps_name) else {
            tracing::warn!(
                "Skipping Core Text font candidate '{}' at {}: PostScript name not found in actual font container",
                ps_name,
                path.display()
            );
            return None;
        };

        Some(ResolvedSystemFont {
            postscript_name: ps_name,
            path,
            ttc_index,
        })
    }

    pub fn resolve_font_by_postscript_name(ps_name: &str) -> Option<ResolvedSystemFont> {
        let cf_name = cf_string_from_str(ps_name)?;
        let font =
            CfOwned::new(unsafe { CTFontCreateWithName(cf_name.as_ptr(), 16.0, std::ptr::null()) })?;
        let desc = CfOwned::new(unsafe { CTFontCopyFontDescriptor(font.as_ptr()) })?;
        let resolved = resolve_descriptor(desc.as_ptr())?;
        // Guard against CoreText silently falling back to Helvetica for an unknown PostScript name
        if resolved.postscript_name != ps_name
            && !resolved
                .postscript_name
                .starts_with(ps_name.split('-').next().unwrap_or(ps_name))
        {
            return None;
        }
        Some(resolved)
    }

    pub fn resolve_cjk_cascade_for_language(bcp47: &str) -> Vec<ResolvedSystemFont> {
        let Some(base_name) = cf_string_from_str("HelveticaNeue") else {
            return Vec::new();
        };
        let Some(lang_str) = cf_string_from_str(bcp47) else {
            return Vec::new();
        };
        let Some(font) =
            CfOwned::new(unsafe { CTFontCreateWithName(base_name.as_ptr(), 16.0, std::ptr::null()) })
        else {
            return Vec::new();
        };

        let lang_ptr = lang_str.as_ptr();
        let Some(lang_arr) = CfOwned::new(unsafe {
            CFArrayCreate(
                std::ptr::null(),
                &lang_ptr as *const CFTypeRef,
                1,
                &kCFTypeArrayCallBacks as *const c_void,
            )
        }) else {
            return Vec::new();
        };

        let Some(cascade) = CfOwned::new(unsafe {
            CTFontCopyDefaultCascadeListForLanguages(font.as_ptr(), lang_arr.as_ptr())
        }) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        let count = unsafe { CFArrayGetCount(cascade.as_ptr()) };
        for i in 0..count {
            let desc = unsafe { CFArrayGetValueAtIndex(cascade.as_ptr(), i) };
            if let Some(resolved) = resolve_descriptor(desc) {
                let is_cjk = matches!(
                    resolved.postscript_name.as_str(),
                    s if s.contains("AppleSDGothicNeo")
                        || s.contains("AppleGothic")
                        || s.contains("Hiragino")
                        || s.contains("PingFang")
                        || s.contains("Heiti")
                        || s.contains("Songti")
                        || s.contains("Myungjo")
                );
                if is_cjk
                    && !out
                        .iter()
                        .any(|r: &ResolvedSystemFont| r.postscript_name == resolved.postscript_name)
                {
                    out.push(resolved);
                }
            }
        }
        out
    }

    fn collect_available_candidates(names: &[&str]) -> Vec<ResolvedSystemFont> {
        let mut slot = Vec::new();
        for &name in names {
            if let Some(f) = resolve_font_by_postscript_name(name)
                && !slot
                    .iter()
                    .any(|e: &ResolvedSystemFont| e.path == f.path && e.ttc_index == f.ttc_index)
            {
                slot.push(f);
            }
        }
        slot
    }

    fn push_slot(
        slots: &mut Vec<Vec<ResolvedSystemFont>>,
        primary_list: &mut Vec<ResolvedSystemFont>,
        names: &[&str],
    ) {
        let candidates = collect_available_candidates(names);
        // Pick the first candidate with actual drawable outlines (`glyf`/`CFF`/`CFF2`) for the
        // convenience `primary_list` so `PingFangUI.ttc` (`hvgl`-only) never shadows drawable fallbacks.
        let best_drawable = candidates
            .iter()
            .find(|c| {
                std::fs::read(&c.path)
                    .ok()
                    .is_some_and(|b| super::font_has_drawable_outlines(&b, c.ttc_index))
            })
            .or_else(|| candidates.first());
        if let Some(first) = best_drawable
            && !primary_list
                .iter()
                .any(|f| f.path == first.path && f.ttc_index == first.ttc_index)
        {
            primary_list.push(first.clone());
        }
        if !candidates.is_empty() {
            slots.push(candidates);
        }
    }

    /// Resolves a memory-conscious, file-verified, language-ordered CJK system font set (Sans,
    /// Serif, Symbols) for `primary_bcp47` (`"ko"`, `"ja"`, `"zh-Hans"`, `"zh-Hant"`).
    ///
    /// Every returned candidate has had its exact `.ttc`/`.ttf` face index verified directly
    /// against the font file's real face table, and each language slot carries an ordered fallback
    /// chain (`sans_slots` / `serif_slots`) so `hv-app` can transparently fall back if any single
    /// candidate fails renderer/shaper validation.
    pub fn resolve_cjk_font_set(primary_bcp47: &str) -> CjkFontSet {
        let mut set = CjkFontSet::default();

        // Discover primary regional Sans via Core Text cascade too
        let cascade = resolve_cjk_cascade_for_language(primary_bcp47);

        let ko_sans = &["AppleSDGothicNeo-Regular", "AppleGothic", "ArialUnicodeMS"];
        let ja_sans = &[
            "HiraginoSans-W3",
            "HiraginoSans-W4",
            "HiraginoSansGB-W3",
            "ArialUnicodeMS",
        ];
        let zh_sc_sans = &[
            "PingFangSC-Regular",
            "PingFangSC-Medium",
            "STHeitiSC-Light",
            "HiraginoSansGB-W3",
            "ArialUnicodeMS",
        ];
        let zh_tc_sans = &[
            "PingFangTC-Regular",
            "PingFangTC-Medium",
            "STHeitiTC-Light",
            "STSongti-TC-Regular",
            "ArialUnicodeMS",
        ];

        let ko_serif = &["AppleMyungjo", "AppleSDGothicNeo-Regular", "AppleGothic"];
        let ja_serif = &["HiraMinProN-W3", "HiraMinProN-W6", "HiraginoSans-W3"];
        let zh_sc_serif = &[
            "STSongti-SC-Regular",
            "SongtiSC-Regular",
            "PingFangSC-Regular",
            "STHeitiSC-Light",
        ];
        let zh_tc_serif = &[
            "STSongti-TC-Regular",
            "SongtiTC-Regular",
            "PingFangTC-Regular",
            "STHeitiTC-Light",
        ];

        match primary_bcp47 {
            "ja" => {
                push_slot(&mut set.sans_slots, &mut set.sans, ja_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, ko_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, zh_sc_sans);

                // Serif uses Hiragino Mincho + AppleMyungjo; Chinese Hanzi in Serif falls back to
                // already-loaded PingFang/Heiti Sans so 65 MiB Songti.ttc is deferred unless Chinese is primary.
                push_slot(&mut set.serif_slots, &mut set.serif, ja_serif);
                push_slot(&mut set.serif_slots, &mut set.serif, ko_serif);
            }
            "zh-Hans" => {
                push_slot(&mut set.sans_slots, &mut set.sans, zh_sc_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, ja_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, ko_sans);

                push_slot(&mut set.serif_slots, &mut set.serif, zh_sc_serif);
                push_slot(&mut set.serif_slots, &mut set.serif, ja_serif);
                push_slot(&mut set.serif_slots, &mut set.serif, ko_serif);
            }
            "zh-Hant" => {
                push_slot(&mut set.sans_slots, &mut set.sans, zh_tc_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, ja_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, ko_sans);

                push_slot(&mut set.serif_slots, &mut set.serif, zh_tc_serif);
                push_slot(&mut set.serif_slots, &mut set.serif, ja_serif);
                push_slot(&mut set.serif_slots, &mut set.serif, ko_serif);
            }
            _ => {
                // Default Korean (`ko`) primary
                push_slot(&mut set.sans_slots, &mut set.sans, ko_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, ja_sans);
                push_slot(&mut set.sans_slots, &mut set.sans, zh_sc_sans);

                push_slot(&mut set.serif_slots, &mut set.serif, ko_serif);
                push_slot(&mut set.serif_slots, &mut set.serif, ja_serif);
            }
        }

        // Append any extra verified Core Text cascade fonts not already covered
        let mut extra_cascade = Vec::new();
        for c in cascade {
            if !set.sans.iter().any(|existing| existing.path == c.path) {
                set.sans.push(c.clone());
                extra_cascade.push(c);
            }
        }
        if !extra_cascade.is_empty() {
            set.sans_slots.push(extra_cascade);
        }

        // CJK punctuation / symbols lightweight fallback (~750 KiB), matching real TTC face index by name
        let cjk_symbols_path = PathBuf::from("/System/Library/Fonts/CJKSymbolsFallback.ttc");
        if cjk_symbols_path.is_file() {
            let preferred_sym_names: &[&str] = match primary_bcp47 {
                "ja" => &[".CJKSymbolsFallbackJA-Regular", ".CJKSymbolsFallbackSC-Regular"],
                "zh-Hans" => &[".CJKSymbolsFallbackSC-Regular", ".CJKSymbolsFallbackJA-Regular"],
                "zh-Hant" => &[".CJKSymbolsFallbackTC-Regular", ".CJKSymbolsFallbackHK-Regular"],
                _ => &[".CJKSymbolsFallbackKR-Regular", ".CJKSymbolsFallbackJA-Regular", ".CJKSymbolsFallbackSC-Regular"],
            };
            for &sym_ps in preferred_sym_names {
                if let Some(idx) = resolve_ttc_index_in_file(&cjk_symbols_path, sym_ps) {
                    set.symbols.push(ResolvedSystemFont {
                        postscript_name: sym_ps.to_string(),
                        path: cjk_symbols_path,
                        ttc_index: idx,
                    });
                    break;
                }
            }
        }

        set
    }
}

#[cfg(target_os = "macos")]
pub use mac::{
    resolve_cjk_cascade_for_language, resolve_cjk_font_set, resolve_font_by_postscript_name,
};

#[cfg(not(target_os = "macos"))]
pub fn resolve_font_by_postscript_name(_ps_name: &str) -> Option<ResolvedSystemFont> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn resolve_cjk_cascade_for_language(_bcp47: &str) -> Vec<ResolvedSystemFont> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
pub fn resolve_cjk_font_set(_primary_bcp47: &str) -> CjkFontSet {
    CjkFontSet::default()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn core_text_resolves_cjk_fonts_and_file_verified_ttc_indices_for_all_four_languages() {
        for lang in ["ko", "ja", "zh-Hans", "zh-Hant"] {
            let cascade = resolve_cjk_cascade_for_language(lang);
            assert!(
                !cascade.is_empty(),
                "Core Text cascade must resolve CJK fonts for {lang}"
            );

            let set = resolve_cjk_font_set(lang);
            assert!(
                set.sans.len() >= 2,
                "CJK sans font set for {lang} should cover ko/ja/zh: {:?}",
                set.sans
            );
            assert!(
                !set.serif.is_empty(),
                "CJK serif font set for {lang} should not be empty"
            );
            for f in set.sans.iter().chain(set.serif.iter()).chain(set.symbols.iter()) {
                assert!(
                    f.path.is_file(),
                    "Resolved font path does not exist: {:?}",
                    f
                );
                let bytes = std::fs::read(&f.path).unwrap();
                let count = font_face_count(&bytes).expect("resolved font must be parseable");
                assert!(
                    f.ttc_index < count,
                    "TTC index {} out of range (face_count={count}) for {:?}",
                    f.ttc_index,
                    f
                );
                assert_eq!(
                    resolve_ttc_index_in_bytes(&bytes, &f.postscript_name),
                    Some(f.ttc_index),
                    "resolved index must match file-level PostScript lookup for {:?}",
                    f
                );
            }
        }

        // Verify zh-Hans and zh-Hant pick distinct regional primary faces
        let sc = resolve_cjk_font_set("zh-Hans");
        let tc = resolve_cjk_font_set("zh-Hant");
        assert_ne!(
            (sc.sans[0].postscript_name.as_str(), sc.sans[0].ttc_index),
            (tc.sans[0].postscript_name.as_str(), tc.sans[0].ttc_index),
            "zh-Hans and zh-Hant must select distinct regional faces"
        );
    }

    #[test]
    fn ttc_file_resolver_handles_pingfang_ui_variable_ttc_and_rejects_unmatched_or_corrupt() {
        // 1. Corrupted bytes must return None without panicking
        assert_eq!(font_face_count(b"not a font"), None);
        assert_eq!(
            resolve_ttc_index_in_bytes(b"ttcf\x00\x01\x00\x00\xFF\xFF", "PingFangSC-Regular"),
            None
        );

        // 2. Variable font collection PingFangUI.ttc (32 faces where PingFangSC-Regular /
        //    PingFangTC-Regular are named fvar instances, NOT Core Text descriptor #180/#186!)
        let pingfang_ui = Path::new(
            "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc",
        );
        if pingfang_ui.is_file() {
            let bytes = std::fs::read(pingfang_ui).unwrap();
            let face_count = font_face_count(&bytes).unwrap();
            assert_eq!(face_count, 32);

            let sc_idx = resolve_ttc_index_in_bytes(&bytes, "PingFangSC-Regular")
                .expect("PingFangSC-Regular must resolve via fvar instance in PingFangUI.ttc");
            let tc_idx = resolve_ttc_index_in_bytes(&bytes, "PingFangTC-Regular")
                .expect("PingFangTC-Regular must resolve via fvar instance in PingFangUI.ttc");
            assert!(sc_idx < face_count, "sc_idx={sc_idx} >= {face_count}");
            assert!(tc_idx < face_count, "tc_idx={tc_idx} >= {face_count}");
            assert_ne!(sc_idx, tc_idx, "SC and TC must resolve to distinct faces");

            // Unmatched PostScript name MUST return None (never arbitrary index 0!)
            assert_eq!(
                resolve_ttc_index_in_bytes(&bytes, "NonExistent-RegionalFont-999"),
                None
            );
        }

        // 3. Standard AppleSDGothicNeo.ttc: exact match + unmatched returns None
        let sd_gothic = Path::new("/System/Library/Fonts/AppleSDGothicNeo.ttc");
        if sd_gothic.is_file() {
            let bytes = std::fs::read(sd_gothic).unwrap();
            let idx = resolve_ttc_index_in_bytes(&bytes, "AppleSDGothicNeo-Regular").unwrap();
            assert!(idx < font_face_count(&bytes).unwrap());
            assert_eq!(resolve_ttc_index_in_bytes(&bytes, "FakeFont-Missing"), None);
        }
    }
}
