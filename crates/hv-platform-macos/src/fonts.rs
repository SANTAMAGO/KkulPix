//! macOS Core Text dynamic system font discovery and language-aware CJK cascade resolution.
//!
//! Uses Apple's official `CTFontCopyDefaultCascadeListForLanguages` and
//! `CTFontManagerCreateFontDescriptorsFromURL` APIs so KkulPix discovers exact system font
//! paths (including macOS MobileAsset `PingFang.ttc`) and exact TTC face indices for
//! Korean (`ko`), Japanese (`ja`), Simplified Chinese (`zh-Hans`), and Traditional Chinese
//! (`zh-Hant`) without bundling proprietary Apple fonts.

use std::path::PathBuf;

/// A resolved macOS system font file with its exact PostScript name and TTC face index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSystemFont {
    pub postscript_name: String,
    pub path: PathBuf,
    pub ttc_index: u32,
}

/// Resolved CJK font cascade sets for Sans-serif, Serif, and Monospace UI / TXT rendering.
#[derive(Debug, Clone, Default)]
pub struct CjkFontSet {
    /// Ordered Sans-serif CJK fonts (starting with the active regional language preference).
    pub sans: Vec<ResolvedSystemFont>,
    /// Ordered Serif CJK fonts (starting with the active regional language preference).
    pub serif: Vec<ResolvedSystemFont>,
    /// Extra CJK punctuation / symbol fallback fonts (e.g. `CJKSymbolsFallback.ttc`).
    pub symbols: Vec<ResolvedSystemFont>,
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{CjkFontSet, ResolvedSystemFont};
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
        fn CTFontManagerCreateFontDescriptorsFromURL(file_url: CFURLRef) -> CFArrayRef;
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

        // Determine exact TTC face index by matching PostScript name in CTFontManager descriptors
        let mut ttc_index = 0u32;
        if let Some(arr) = CfOwned::new(unsafe {
            CTFontManagerCreateFontDescriptorsFromURL(url_owned.as_ptr())
        }) {
            let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
            for i in 0..count {
                let face_desc = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), i) };
                if let Some(face_ps) = CfOwned::new(unsafe {
                    CTFontDescriptorCopyAttribute(face_desc, kCTFontNameAttribute)
                }) && let Some(name) = cf_string_to_rust(face_ps.as_ptr())
                    && name == ps_name
                {
                    ttc_index = i as u32;
                    break;
                }
            }
        }

        Some(ResolvedSystemFont {
            postscript_name: ps_name,
            path,
            ttc_index,
        })
    }

    pub fn resolve_font_by_postscript_name(ps_name: &str) -> Option<ResolvedSystemFont> {
        let cf_name = cf_string_from_str(ps_name)?;
        let font = CfOwned::new(unsafe { CTFontCreateWithName(cf_name.as_ptr(), 16.0, std::ptr::null()) })?;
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

    fn push_unique(list: &mut Vec<ResolvedSystemFont>, candidate: Option<ResolvedSystemFont>) {
        if let Some(font) = candidate
            && !list
                .iter()
                .any(|f| f.path == font.path && f.ttc_index == font.ttc_index)
        {
            list.push(font);
        }
    }

    fn push_first_available(list: &mut Vec<ResolvedSystemFont>, names: &[&str]) {
        for &name in names {
            if let Some(f) = resolve_font_by_postscript_name(name) {
                push_unique(list, Some(f));
                return;
            }
        }
    }

    /// Resolves a memory-conscious, language-ordered CJK system font set (Sans, Serif, Symbols)
    /// for `primary_bcp47` (`"ko"`, `"ja"`, `"zh-Hans"`, `"zh-Hant"`).
    ///
    /// To avoid duplicating large multi-face `.ttc` files (e.g. `PingFang.ttc` ~76 MiB, `Songti.ttc`
    /// ~65 MiB) in RAM, picks ONE regional face per shared TTC according to `primary_bcp47` while
    /// keeping complete Korean + Japanese + Simplified Chinese + Traditional Chinese glyph coverage.
    pub fn resolve_cjk_font_set(primary_bcp47: &str) -> CjkFontSet {
        let mut set = CjkFontSet::default();

        // Discover primary regional Sans via Core Text cascade first
        let cascade = resolve_cjk_cascade_for_language(primary_bcp47);

        let ko_sans = &["AppleSDGothicNeo-Regular", "AppleGothic"];
        let ja_sans = &["HiraginoSans-W3", "HiraginoSans-W4", "HiraginoSansGB-W3"];
        let zh_sc_sans = &["PingFangSC-Regular", "STHeitiSC-Light", "HiraginoSansGB-W3"];
        let zh_tc_sans = &["PingFangTC-Regular", "STHeitiTC-Light"];

        let ko_serif = &["AppleMyungjo"];
        let ja_serif = &["HiraMinProN-W3", "HiraMinProN-W6"];
        let zh_sc_serif = &["STSongti-SC-Regular", "SongtiSC-Regular"];
        let zh_tc_serif = &["STSongti-TC-Regular", "SongtiTC-Regular"];

        match primary_bcp47 {
            "ja" => {
                push_first_available(&mut set.sans, ja_sans);
                push_first_available(&mut set.sans, ko_sans);
                push_first_available(&mut set.sans, zh_sc_sans);

                // Serif uses Hiragino Mincho + AppleMyungjo; Chinese Hanzi in Serif falls back to
                // already-loaded PingFang Sans so 65 MiB Songti.ttc is not loaded unless Chinese is primary.
                push_first_available(&mut set.serif, ja_serif);
                push_first_available(&mut set.serif, ko_serif);
            }
            "zh-Hans" => {
                push_first_available(&mut set.sans, zh_sc_sans);
                push_first_available(&mut set.sans, ja_sans);
                push_first_available(&mut set.sans, ko_sans);

                push_first_available(&mut set.serif, zh_sc_serif);
                push_first_available(&mut set.serif, ja_serif);
                push_first_available(&mut set.serif, ko_serif);
            }
            "zh-Hant" => {
                push_first_available(&mut set.sans, zh_tc_sans);
                push_first_available(&mut set.sans, ja_sans);
                push_first_available(&mut set.sans, ko_sans);

                push_first_available(&mut set.serif, zh_tc_serif);
                push_first_available(&mut set.serif, ja_serif);
                push_first_available(&mut set.serif, ko_serif);
            }
            _ => {
                // Default Korean (`ko`) primary
                push_first_available(&mut set.sans, ko_sans);
                push_first_available(&mut set.sans, ja_sans);
                push_first_available(&mut set.sans, zh_sc_sans);

                // Serif uses AppleMyungjo + Hiragino Mincho; Chinese Hanzi falls back to already-loaded PingFang.
                push_first_available(&mut set.serif, ko_serif);
                push_first_available(&mut set.serif, ja_serif);
            }
        }

        // If any primary font failed to resolve, append Core Text cascade entries without duplicating TTC files
        for c in cascade {
            if !set.sans.iter().any(|existing| existing.path == c.path) {
                set.sans.push(c);
            }
        }

        // CJK punctuation / symbols lightweight fallback (~750 KiB)
        let cjk_symbols_path = PathBuf::from("/System/Library/Fonts/CJKSymbolsFallback.ttc");
        if cjk_symbols_path.is_file() {
            set.symbols.push(ResolvedSystemFont {
                postscript_name: "CJKSymbolsFallback".to_string(),
                path: cjk_symbols_path,
                ttc_index: 0,
            });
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
    fn core_text_resolves_cjk_fonts_and_ttc_indices_for_all_four_languages() {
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
            for f in set.sans.iter().chain(set.serif.iter()) {
                assert!(
                    f.path.is_file(),
                    "Resolved font path does not exist: {:?}",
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
}
