use crate::browser::{BrowserAction, FileBrowserState};
use crate::keymap::map_key_event;
use crate::overlays::{
    BookmarkPanelAction, BookmarksPanelState, ImageListAction, ImageListState,
};
use crate::pdf_viewer::{PdfViewerAction, PdfViewerState};
use crate::text_viewer::{TextPosition, TextViewerAction, TextViewerState};
use crate::ui::{OverlayContext, ToastMessage, build_overlay_ui};
use hv_cache::{CacheKey, CacheLookup, ImageCacheManager};
use hv_core::{
    AppAction, AppConfig, ArchiveFilenameEncoding, BookmarkEntry, BookmarkStore,
    CjkFontPreference, ContainerKind, DecodedImage, FitMode, PageLayoutMode, PdfDisplayMode,
    PdfFitMode, TextReadingMode, ViewState, WheelBehavior,
};
use hv_platform_macos::{
    MonitorColorProfile, NativePdfController, PdfDestinationPos, PdfOpenOutcome,
};
use hv_renderer::{
    FrameStatus, GpuRenderer, ImageDrawLayout, ImageSlot, QuadSlot, TextureKey,
};
use hv_vfs::{
    ArchiveContainer, ContainerDirection, FolderContainer, ImageContainer,
    find_adjacent_container_with_encoding, is_supported_archive, is_supported_pdf,
    is_supported_text,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Theme, Window, WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Browser,
    Viewer,
    TextViewer,
    PdfViewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastViewerKind {
    Image,
    Text,
    Pdf,
}

#[derive(Debug, Clone)]
pub enum UserEvent {
    ImageDecoded(CacheKey),
    ThumbnailReady {
        generation: u64,
        path: PathBuf,
        width: u32,
        height: u32,
        rgba: Option<Vec<u8>>,
    },
    /// Delivered from Apple PDFKit callbacks (async search matches, page/scale changes).
    PdfUpdate,
    /// Delivered from macOS Finder "Open With" (`application:openURLs:` / `application:openFile:`).
    OpenFile(PathBuf),
}

/// Loads native macOS system fonts dynamically via Core Text (`CTFontCopyDefaultCascadeListForLanguages`)
/// with exact `.ttc` face indices — NEVER bundling proprietary Apple fonts inside the app!
///
/// Covers Latin (SF Pro / SF Mono), Korean (`ko`), Japanese (`ja`), Simplified Chinese (`zh-Hans`),
/// Traditional Chinese (`zh-Hant`), and CJK punctuation/symbols (`CJKSymbolsFallback.ttc`) across
/// UI Proportional, UI Monospace, and Text Viewer Sans/Serif/Mono families according to `cjk_pref`.
#[derive(Debug, Clone)]
struct FontCandidate {
    key_prefix: String,
    path: PathBuf,
    /// When `Some`, the face's actual PostScript name (or `fvar` named instance) in the file MUST
    /// match this name at `ttc_index`; mismatches are rejected instead of silently picking a wrong face.
    expected_postscript_name: Option<String>,
    ttc_index: u32,
}

#[derive(Debug, Clone, Default)]
struct SystemFontPlan {
    latin_sans: Vec<FontCandidate>,
    latin_mono: Vec<FontCandidate>,
    symbols: Vec<FontCandidate>,
    cjk_sans_slots: Vec<Vec<FontCandidate>>,
    cjk_serif_slots: Vec<Vec<FontCandidate>>,
    cjk_symbols: Vec<FontCandidate>,
}

struct ValidatedFontBundle {
    defs: egui::FontDefinitions,
    cjk_sans_loaded: usize,
    loaded_faces: Vec<(String, PathBuf, u32)>,
}

type SharedFontBlob = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Representative visible (non-whitespace) characters spanning Latin, Korean, Japanese (Kana +
/// Kanji), Simplified Chinese, Traditional Chinese, common Han, and CJK punctuation.
/// Used once during font registration to confirm that any glyph a face's `cmap` claims to support
/// actually draws non-empty outlines in `skrifa`/`egui` (rejecting Apple `hvgl`-only fonts such
/// as `PingFangUI.ttc` that report `has_glyph=true` yet rasterize blank invisible rectangles).
const PROBE_VISIBLE_CHARS: &[char] = &[
    'A', '0', '한', '글', '가', '読', 'あ', 'カ', '令', '简', '汉', '阅', '读', '龙', '繁', '體',
    '漢', '閱', '龍', '直', '骨', '海', '—', '。', '、', '：',
];

#[derive(Default)]
struct CountingOutlinePen {
    segments: usize,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    has_point: bool,
}

impl CountingOutlinePen {
    fn record_pt(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        if !self.has_point {
            self.min_x = x;
            self.max_x = x;
            self.min_y = y;
            self.max_y = y;
            self.has_point = true;
        } else {
            self.min_x = self.min_x.min(x);
            self.max_x = self.max_x.max(x);
            self.min_y = self.min_y.min(y);
            self.max_y = self.max_y.max(y);
        }
    }

    fn has_drawable_area(&self) -> bool {
        self.has_point && self.segments > 0 && self.max_x > self.min_x && self.max_y > self.min_y
    }
}

impl skrifa::outline::OutlinePen for CountingOutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.record_pt(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.segments += 1;
        self.record_pt(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.segments += 1;
        self.record_pt(cx0, cy0);
        self.record_pt(x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.segments += 1;
        self.record_pt(cx0, cy0);
        self.record_pt(cx1, cy1);
        self.record_pt(x, y);
    }

    fn close(&mut self) {}
}

/// Validates that `(bytes, ttc_index)` is an in-bounds, renderer-parseable, AND actually drawable
/// font face using the EXACT `skrifa` + `harfrust` parsers that `egui`/`epaint` uses.
///
/// Rejects:
/// - out-of-bounds TTC indices or corrupted containers (preventing `harfrust`/`egui` panics),
/// - PostScript name mismatches (preventing silent regional glyph substitution),
/// - outline-less / Apple `hvgl`-only fonts (such as `PingFangUI.ttc`) whose `cmap` claims to
///   support visible CJK characters yet produces zero drawn pixels in `skrifa`/`egui`.
fn validate_font_face_for_renderer(
    bytes: &SharedFontBlob,
    ttc_index: u32,
    expected_ps_name: Option<&str>,
) -> Result<(), String> {
    let slice: &[u8] = (**bytes).as_ref();
    let face_count = hv_platform_macos::font_face_count(slice)
        .ok_or_else(|| "not a valid TrueType/OpenType font or TTC container".to_string())?;
    if ttc_index >= face_count {
        return Err(format!(
            "TTC face index {ttc_index} out of bounds (file contains {face_count} faces)"
        ));
    }
    if let Some(ps_name) = expected_ps_name {
        let matched_idx = hv_platform_macos::resolve_ttc_index_in_bytes(slice, ps_name);
        if matched_idx != Some(ttc_index) {
            return Err(format!(
                "PostScript name '{ps_name}' does not match face index {ttc_index} (file lookup returned {matched_idx:?})"
            ));
        }
    }

    // Exact shaper parse performed by `epaint::text::FontFace::new`
    let blob = harfrust::font::Blob::from(Arc::clone(bytes));
    if harfrust::Font::new(blob, ttc_index).is_none() {
        return Err(format!("harfrust failed to parse face index {ttc_index}"));
    }

    // Exact outline/charmap parse performed by `epaint::text::FontFace::new`
    let skrifa_font = skrifa::FontRef::from_index(slice, ttc_index)
        .map_err(|err| format!("skrifa failed to parse face index {ttc_index}: {err}"))?;
    let charmap = skrifa::MetadataProvider::charmap(&skrifa_font);
    let outline_glyphs = skrifa::MetadataProvider::outline_glyphs(&skrifa_font);
    if outline_glyphs.format().is_none() {
        return Err(format!(
            "face index {ttc_index} has no renderer-drawable glyf/CFF/CFF2 outlines (e.g. Apple hvgl-only)"
        ));
    }

    // Verify that representative visible characters mapped by this face actually draw non-empty
    // outline bounds in `skrifa` (never probing whitespace/newlines).
    let mut probed_mapped = 0usize;
    let mut undrawable_chars = Vec::new();
    for &ch in PROBE_VISIBLE_CHARS {
        if ch.is_whitespace() {
            continue;
        }
        if let Some(gid) = charmap.map(ch) {
            probed_mapped += 1;
            let mut pen = CountingOutlinePen::default();
            let draw_settings = skrifa::outline::DrawSettings::unhinted(
                skrifa::instance::Size::new(18.0),
                skrifa::instance::LocationRef::default(),
            );
            let drew_ok = outline_glyphs
                .get(gid)
                .is_some_and(|g| g.draw(draw_settings, &mut pen).is_ok() && pen.has_drawable_area());
            if !drew_ok {
                undrawable_chars.push(ch);
            }
        }
    }
    if probed_mapped > 0 && !undrawable_chars.is_empty() {
        return Err(format!(
            "face index {ttc_index} maps visible character(s) {undrawable_chars:?} in cmap but skrifa drew empty outlines"
        ));
    }

    Ok(())
}

fn direct_file_candidate(key_prefix: &str, path: &str, ps_name: &str) -> Option<FontCandidate> {
    let p = PathBuf::from(path);
    if !p.is_file() {
        return None;
    }
    let idx = hv_platform_macos::resolve_ttc_index_in_file(&p, ps_name)?;
    Some(FontCandidate {
        key_prefix: format!("{key_prefix}_{ps_name}"),
        path: p,
        expected_postscript_name: Some(ps_name.to_string()),
        ttc_index: idx,
    })
}

fn append_direct_regional_fallbacks(
    slots: &mut Vec<Vec<FontCandidate>>,
    cjk_pref: CjkFontPreference,
) {
    let ko_direct = [
        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", "AppleSDGothicNeo-Regular"),
        ("/System/Library/Fonts/Supplemental/AppleGothic.ttf", "AppleGothic"),
    ];
    let ja_direct = [
        ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", "HiraginoSans-W3"),
        ("/System/Library/Fonts/Hiragino Sans GB.ttc", "HiraginoSansGB-W3"),
    ];
    let zh_sc_direct = [
        ("/System/Library/Fonts/STHeiti Light.ttc", "STHeitiSC-Light"),
        ("/System/Library/Fonts/Hiragino Sans GB.ttc", "HiraginoSansGB-W3"),
        ("/System/Library/Fonts/Supplemental/Songti.ttc", "STSongti-SC-Regular"),
    ];
    let zh_tc_direct = [
        ("/System/Library/Fonts/STHeiti Light.ttc", "STHeitiTC-Light"),
        ("/System/Library/Fonts/Supplemental/Songti.ttc", "STSongti-TC-Regular"),
    ];

    let ordered_groups: [&[(&str, &str)]; 3] = match cjk_pref {
        CjkFontPreference::Japanese => [&ja_direct, &ko_direct, &zh_sc_direct],
        CjkFontPreference::SimplifiedChinese => [&zh_sc_direct, &ja_direct, &ko_direct],
        CjkFontPreference::TraditionalChinese => [&zh_tc_direct, &ja_direct, &ko_direct],
        CjkFontPreference::Korean => [&ko_direct, &ja_direct, &zh_sc_direct],
    };

    for (slot_idx, group) in ordered_groups.iter().enumerate() {
        if slot_idx >= slots.len() {
            slots.push(Vec::new());
        }
        for &(path, ps) in *group {
            if let Some(cand) = direct_file_candidate(&format!("cjk_direct_{slot_idx}"), path, ps)
                && !slots[slot_idx]
                    .iter()
                    .any(|e| e.path == cand.path && e.ttc_index == cand.ttc_index)
            {
                slots[slot_idx].push(cand);
            }
        }
    }
}

fn build_system_font_plan(cjk_pref: CjkFontPreference) -> SystemFontPlan {
    let cjk_set = hv_platform_macos::resolve_cjk_font_set(cjk_pref.bcp47());

    let to_candidate = |prefix: &str, f: &hv_platform_macos::ResolvedSystemFont| FontCandidate {
        key_prefix: format!("{prefix}_{}", f.postscript_name),
        path: f.path.clone(),
        expected_postscript_name: Some(f.postscript_name.clone()),
        ttc_index: f.ttc_index,
    };

    let mut cjk_sans_slots: Vec<Vec<FontCandidate>> = cjk_set
        .sans_slots
        .iter()
        .enumerate()
        .map(|(slot_idx, slot)| {
            slot.iter()
                .map(|f| to_candidate(&format!("cjk_sans_{slot_idx}"), f))
                .collect()
        })
        .collect();

    if cjk_sans_slots.is_empty() && !cjk_set.sans.is_empty() {
        cjk_sans_slots = cjk_set
            .sans
            .iter()
            .enumerate()
            .map(|(idx, f)| vec![to_candidate(&format!("cjk_sans_{idx}"), f)])
            .collect();
    }

    // Ensure every regional slot has direct built-in macOS drawable fallbacks (e.g. STHeiti Light,
    // Hiragino Sans GB, Songti) even if Core Text returns hvgl-only PingFangUI.ttc under a sandbox.
    append_direct_regional_fallbacks(&mut cjk_sans_slots, cjk_pref);

    let mut cjk_serif_slots: Vec<Vec<FontCandidate>> = cjk_set
        .serif_slots
        .iter()
        .enumerate()
        .map(|(slot_idx, slot)| {
            slot.iter()
                .map(|f| to_candidate(&format!("cjk_serif_{slot_idx}"), f))
                .collect()
        })
        .collect();

    if cjk_serif_slots.is_empty() && !cjk_set.serif.is_empty() {
        cjk_serif_slots = cjk_set
            .serif
            .iter()
            .enumerate()
            .map(|(idx, f)| vec![to_candidate(&format!("cjk_serif_{idx}"), f)])
            .collect();
    }

    let cjk_symbols: Vec<FontCandidate> = cjk_set
        .symbols
        .iter()
        .enumerate()
        .map(|(idx, f)| to_candidate(&format!("cjk_sym_{idx}"), f))
        .collect();

    SystemFontPlan {
        latin_sans: vec![
            FontCandidate {
                key_prefix: "sf_pro".to_string(),
                path: PathBuf::from("/System/Library/Fonts/SFNS.ttf"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "helvetica_neue".to_string(),
                path: PathBuf::from("/System/Library/Fonts/HelveticaNeue.ttc"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
        ],
        latin_mono: vec![
            FontCandidate {
                key_prefix: "sf_mono".to_string(),
                path: PathBuf::from("/System/Library/Fonts/SFNSMono.ttf"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "monaco".to_string(),
                path: PathBuf::from("/System/Library/Fonts/Monaco.ttf"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "menlo".to_string(),
                path: PathBuf::from("/System/Library/Fonts/Menlo.ttc"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
        ],
        symbols: vec![FontCandidate {
            key_prefix: "apple_symbols".to_string(),
            path: PathBuf::from("/System/Library/Fonts/Apple Symbols.ttf"),
            expected_postscript_name: None,
            ttc_index: 0,
        }],
        cjk_sans_slots,
        cjk_serif_slots,
        cjk_symbols,
    }
}

/// Builds a complete, renderer-validated `egui::FontDefinitions` from `plan`.
/// Every single candidate is checked for file readability, TTC index bounds, PostScript name
/// consistency, `harfrust` shaping parse, and `skrifa` outline parse before registration.
/// Failing candidates are logged and skipped without ever crashing the app.
fn build_validated_font_definitions(plan: &SystemFontPlan) -> ValidatedFontBundle {
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded_by_key: HashMap<(PathBuf, u32), String> = HashMap::new();
    let mut shared_blobs: HashMap<PathBuf, SharedFontBlob> = HashMap::new();
    let mut loaded_faces: Vec<(String, PathBuf, u32)> = Vec::new();

    let mut try_register = |cand: &FontCandidate| -> Option<String> {
        let key = (cand.path.clone(), cand.ttc_index);
        if let Some(existing) = loaded_by_key.get(&key) {
            return Some(existing.clone());
        }
        let bytes: SharedFontBlob = if let Some(cached) = shared_blobs.get(&cand.path) {
            Arc::clone(cached)
        } else {
            match std::fs::read(&cand.path) {
                Ok(raw) => {
                    let arc: SharedFontBlob = Arc::new(raw);
                    shared_blobs.insert(cand.path.clone(), Arc::clone(&arc));
                    arc
                }
                Err(err) => {
                    tracing::warn!(
                        "Skipping font candidate '{}' ({}, index={}): read failed: {err}",
                        cand.expected_postscript_name
                            .as_deref()
                            .unwrap_or(&cand.key_prefix),
                        cand.path.display(),
                        cand.ttc_index
                    );
                    return None;
                }
            }
        };

        if let Err(reason) = validate_font_face_for_renderer(
            &bytes,
            cand.ttc_index,
            cand.expected_postscript_name.as_deref(),
        ) {
            tracing::warn!(
                "Skipping invalid font candidate '{}' ({}, index={}): {reason}",
                cand.expected_postscript_name
                    .as_deref()
                    .unwrap_or(&cand.key_prefix),
                cand.path.display(),
                cand.ttc_index
            );
            return None;
        }

        let name = cand.key_prefix.clone();
        let data = egui::FontData::from_blob(Arc::clone(&bytes), cand.ttc_index);
        fonts.font_data.insert(name.clone(), Arc::new(data));
        loaded_by_key.insert(key, name.clone());
        loaded_faces.push((
            cand.expected_postscript_name
                .clone()
                .unwrap_or_else(|| name.clone()),
            cand.path.clone(),
            cand.ttc_index,
        ));
        Some(name)
    };

    let sf_pro = plan.latin_sans.iter().find_map(&mut try_register);
    let apple_symbols = plan.symbols.iter().find_map(&mut try_register);
    let mono_primary = plan.latin_mono.iter().find_map(&mut try_register);

    let mut cjk_sans_names: Vec<String> = Vec::new();
    for slot in &plan.cjk_sans_slots {
        if let Some(name) = slot.iter().find_map(&mut try_register)
            && !cjk_sans_names.contains(&name)
        {
            cjk_sans_names.push(name);
        }
    }

    // Last-resort direct macOS built-in CJK fallbacks if all Core Text slots failed validation
    if cjk_sans_names.is_empty() {
        let emergency_cjk = [
            FontCandidate {
                key_prefix: "fallback_sd_gothic".to_string(),
                path: PathBuf::from("/System/Library/Fonts/AppleSDGothicNeo.ttc"),
                expected_postscript_name: Some("AppleSDGothicNeo-Regular".to_string()),
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "fallback_apple_gothic".to_string(),
                path: PathBuf::from("/System/Library/Fonts/Supplemental/AppleGothic.ttf"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "fallback_hiragino_gb".to_string(),
                path: PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "fallback_stheiti".to_string(),
                path: PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
            FontCandidate {
                key_prefix: "fallback_arial_unicode".to_string(),
                path: PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"),
                expected_postscript_name: None,
                ttc_index: 0,
            },
        ];
        for cand in &emergency_cjk {
            if let Some(name) = try_register(cand)
                && !cjk_sans_names.contains(&name)
            {
                cjk_sans_names.push(name);
            }
        }
    }

    let mut cjk_serif_names: Vec<String> = Vec::new();
    for slot in &plan.cjk_serif_slots {
        if let Some(name) = slot.iter().find_map(&mut try_register)
            && !cjk_serif_names.contains(&name)
        {
            cjk_serif_names.push(name);
        }
    }
    if cjk_serif_names.is_empty() {
        let emergency_serif = FontCandidate {
            key_prefix: "fallback_apple_myungjo".to_string(),
            path: PathBuf::from("/System/Library/Fonts/Supplemental/AppleMyungjo.ttf"),
            expected_postscript_name: None,
            ttc_index: 0,
        };
        if let Some(name) = try_register(&emergency_serif) {
            cjk_serif_names.push(name);
        }
    }

    let mut cjk_symbol_names: Vec<String> = Vec::new();
    for cand in &plan.cjk_symbols {
        if let Some(name) = try_register(cand)
            && !cjk_symbol_names.contains(&name)
        {
            cjk_symbol_names.push(name);
        }
    }

    // Helper to push unique font names
    let push_unique = |list: &mut Vec<String>, name: &str| {
        if !list.iter().any(|existing| existing == name) {
            list.push(name.to_owned());
        }
    };

    // 1. Default UI Proportional family (PDF titles, TOC, search snippets, bookmarks, filenames)
    let mut prop_list = Vec::new();
    if let Some(ref sf) = sf_pro {
        push_unique(&mut prop_list, sf);
    }
    for f in &cjk_sans_names {
        push_unique(&mut prop_list, f);
    }
    for f in &cjk_symbol_names {
        push_unique(&mut prop_list, f);
    }
    if let Some(ref sym) = apple_symbols {
        push_unique(&mut prop_list, sym);
    }

    // 2. Default UI Monospace family
    let mut mono_list = Vec::new();
    if let Some(ref m) = mono_primary {
        push_unique(&mut mono_list, m);
    }
    for f in &prop_list {
        push_unique(&mut mono_list, f);
    }

    if !prop_list.is_empty() {
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .splice(0..0, prop_list.clone());
    }
    if !mono_list.is_empty() {
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .splice(0..0, mono_list.clone());
    }

    // 3. Dedicated Text Viewer Font Families: Gothic (`text_sans`), Serif (`text_serif`), Mono (`text_mono`)
    let mut text_sans = Vec::new();
    for f in &cjk_sans_names {
        push_unique(&mut text_sans, f);
    }
    if let Some(ref sf) = sf_pro {
        push_unique(&mut text_sans, sf);
    }
    for f in &cjk_symbol_names {
        push_unique(&mut text_sans, f);
    }
    if let Some(ref sym) = apple_symbols {
        push_unique(&mut text_sans, sym);
    }
    if let Some(default_prop) = fonts.families.get(&egui::FontFamily::Proportional) {
        for f in default_prop {
            push_unique(&mut text_sans, f);
        }
    }

    let mut text_serif = Vec::new();
    for f in &cjk_serif_names {
        push_unique(&mut text_serif, f);
    }
    for f in &text_sans {
        push_unique(&mut text_serif, f);
    }

    let mut text_mono = Vec::new();
    if let Some(ref m) = mono_primary {
        push_unique(&mut text_mono, m);
    }
    for f in &text_sans {
        push_unique(&mut text_mono, f);
    }

    fonts
        .families
        .insert(egui::FontFamily::Name("text_sans".into()), text_sans);
    fonts
        .families
        .insert(egui::FontFamily::Name("text_serif".into()), text_serif);
    fonts
        .families
        .insert(egui::FontFamily::Name("text_mono".into()), text_mono);

    ValidatedFontBundle {
        defs: fonts,
        cjk_sans_loaded: cjk_sans_names.len(),
        loaded_faces,
    }
}

/// Prepares and applies a validated macOS system font bundle for `cjk_pref`.
/// Falls back to the default Korean verified set (or egui's built-in defaults) if the requested
/// regional font set yields zero usable CJK faces, guaranteeing startup & switching never panic.
fn configure_system_fonts(ctx: &egui::Context, cjk_pref: CjkFontPreference) -> bool {
    let plan = build_system_font_plan(cjk_pref);
    let bundle = build_validated_font_definitions(&plan);
    if bundle.cjk_sans_loaded > 0 {
        tracing::info!(
            "Configured validated system fonts for {}: {:?}",
            cjk_pref.bcp47(),
            bundle
                .loaded_faces
                .iter()
                .map(|(ps, p, idx)| format!(
                    "{ps}@{}#{idx}",
                    p.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                ))
                .collect::<Vec<_>>()
        );
        ctx.set_fonts(bundle.defs);
        return true;
    }

    if cjk_pref != CjkFontPreference::Korean {
        let fallback_plan = build_system_font_plan(CjkFontPreference::Korean);
        let fallback_bundle = build_validated_font_definitions(&fallback_plan);
        if fallback_bundle.cjk_sans_loaded > 0 {
            tracing::warn!(
                "No usable CJK system fonts for {}; fell back to default Korean verified font set",
                cjk_pref.bcp47()
            );
            ctx.set_fonts(fallback_bundle.defs);
            return false;
        }
    }

    // Apply whatever validated non-CJK defaults we have so the app still opens cleanly
    ctx.set_fonts(bundle.defs);
    false
}

/// Applies a cohesive, high-contrast Dark Studio theme (Honeyview / Lightroom style)
/// so all buttons, breadcrumbs, sidebar labels, and overlays remain razor-sharp
/// regardless of macOS Light/Dark system appearance.
fn configure_studio_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();

    visuals.dark_mode = true;
    visuals.override_text_color = None;

    // Surfaces
    visuals.panel_fill = egui::Color32::from_rgb(24, 25, 30);
    visuals.window_fill = egui::Color32::from_rgb(26, 27, 33);
    visuals.extreme_bg_color = egui::Color32::from_rgb(16, 17, 21);
    visuals.faint_bg_color = egui::Color32::from_rgb(32, 34, 42);

    // Borders & strokes
    visuals.window_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(56, 60, 72));
    visuals.window_corner_radius = egui::CornerRadius::same(10);

    // Selection (Honeyview warm gold accent)
    visuals.selection.bg_fill = egui::Color32::from_rgb(66, 56, 28);
    visuals.selection.stroke = egui::Stroke::new(1.2, egui::Color32::from_rgb(245, 204, 84));

    // Widgets: Non-interactive (labels, separators)
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(24, 25, 30);
    visuals.widgets.noninteractive.weak_bg_fill = egui::Color32::from_rgb(24, 25, 30);
    visuals.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(48, 51, 62));
    visuals.widgets.noninteractive.fg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(228, 232, 240));
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Inactive (resting buttons, combo boxes)
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(42, 45, 55);
    visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(38, 41, 50);
    visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(64, 68, 82));
    visuals.widgets.inactive.fg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(236, 239, 246));
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Hovered
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(56, 60, 74);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(50, 54, 66);
    visuals.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(108, 114, 134));
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Active (pressed)
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(72, 77, 94);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(64, 69, 85);
    visuals.widgets.active.bg_stroke =
        egui::Stroke::new(1.2, egui::Color32::from_rgb(245, 204, 84));
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);

    // Widgets: Open (dropdown open)
    visuals.widgets.open.bg_fill = egui::Color32::from_rgb(52, 56, 68);
    visuals.widgets.open.weak_bg_fill = egui::Color32::from_rgb(46, 50, 62);
    visuals.widgets.open.bg_stroke =
        egui::Stroke::new(1.0, egui::Color32::from_rgb(245, 204, 84));
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    visuals.widgets.open.corner_radius = egui::CornerRadius::same(6);

    visuals.hyperlink_color = egui::Color32::from_rgb(122, 192, 255);

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);

    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.item_spacing = egui::vec2(7.0, 6.0);
        });
    }
}

struct PendingArchivePicker {
    container: Arc<dyn ImageContainer>,
    is_text: bool,
    counterpart_count: usize,
    title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BookmarkResolveOutcome {
    /// Unambiguous entry match; `upgraded_entry_id` is `Some` when a legacy ZIP bookmark
    /// (lacking `entry_id`) was resolved to a single unique ZIP entry and can now be upgraded.
    Matched {
        index: usize,
        pos: TextPosition,
        upgraded_entry_id: Option<String>,
    },
    /// Saved `entry_id` was not found in the ZIP (archive replaced on disk, even if same filename):
    /// open index 0 with `TextPosition::default()` without transferring old offsets.
    ArchiveReplaced,
    /// Legacy bookmark (`entry_id == None`) had 0 or 2+ matching entries: cannot safely identify
    /// the original chapter/image, so preserve the existing bookmark and let the user pick.
    AmbiguousOrMissing { candidate_count: usize },
}

pub struct KkulPixApp {
    config: AppConfig,
    bookmarks: BookmarkStore,
    initial_path: Option<PathBuf>,
    proxy: EventLoopProxy<UserEvent>,
    mode: AppMode,
    browser: FileBrowserState,
    text_viewer: TextViewerState,
    pdf_viewer: PdfViewerState,
    native_pdf: Option<NativePdfController>,
    pending_pdf_restore_dest: Option<PdfDestinationPos>,
    last_viewer_kind: LastViewerKind,
    image_list: ImageListState,
    pending_archive_picker: Option<PendingArchivePicker>,
    bookmarks_panel: BookmarksPanelState,

    window: Option<Arc<Window>>,
    renderer: Option<GpuRenderer>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,

    container: Option<Arc<dyn ImageContainer>>,
    image_counterpart_text_count: usize,
    current_index: usize,
    active_decoded: Option<Arc<DecodedImage>>,
    secondary_decoded: Option<Arc<DecodedImage>>,
    active_error: Option<String>,
    cache: ImageCacheManager,

    view_state: ViewState,
    modifiers: ModifiersState,
    cursor_physical: Option<(f32, f32)>,
    is_dragging: bool,
    last_drag_pos: Option<(f32, f32)>,
    last_left_click: Option<Instant>,
    wheel_accum: f32,
    webtoon_scroll_y: f32,
    webtoon_width_ratio: f32,
    anim_frame_index: usize,
    anim_playing: bool,
    anim_next_frame_at: Option<Instant>,
    monitor_profile: Option<MonitorColorProfile>,
    last_bookmark_save_at: Option<Instant>,
    toast: Option<ToastMessage>,
}

/// Decides the default initial view when an archive contains BOTH images and text files:
/// - Equal counts (e.g. `표지.png` + `소설.txt`) or more texts than images -> open Text Viewer first
/// - More images than texts (e.g. comic with a readme) -> open Image Viewer first
///
/// In all mixed cases, both viewers expose the `V` shortcut & top-bar button to switch freely.
fn choose_mixed_archive_prefers_text(image_count: usize, text_count: usize) -> bool {
    text_count > 0 && text_count >= image_count
}

/// Resolves which entry index and text reading position to restore from a saved bookmark.
///
/// - When the bookmark carries a stable ZIP `entry_id` and `container` provides stable IDs:
///   - Matches strictly by `entry_id`; if absent (archive replaced on disk, even with the same
///     inner filename), returns `ArchiveReplaced` so stale offsets are NEVER transferred.
/// - When the bookmark is a legacy ZIP bookmark (`entry_id == None`):
///   - Checks the current display name AND all supported legacy ZIP filename encodings (`Auto`,
///     `CP949`, `CP437`), deduplicating candidates by stable ZIP entry ID.
///   - Exactly 1 unique candidate -> `Matched` with `upgraded_entry_id = Some(stable_id)` so the
///     bookmark can be upgraded cleanly.
///   - 0 or 2+ unique candidates -> `AmbiguousOrMissing` so the caller preserves the legacy
///     bookmark, avoids applying stale offsets to another chapter, and lets the user pick.
/// - For non-ZIP containers (folders, RAR/7Z/TAR), matches by `entry_name`.
fn resolve_bookmark_target(
    container: &dyn ImageContainer,
    bm: &BookmarkEntry,
) -> BookmarkResolveOutcome {
    let saved_pos = TextPosition {
        byte_offset: bm.text_byte_offset,
        row_offset: bm.text_row_offset,
        char_offset: bm.text_char_offset,
    };
    let supports_stable_ids = container.stable_entry_id(0).is_some();

    if let Some(ref stable_id) = bm.entry_id
        && supports_stable_ids
    {
        return match container.index_of_stable_entry_id(stable_id) {
            Some(index) => BookmarkResolveOutcome::Matched {
                index,
                pos: saved_pos,
                upgraded_entry_id: None,
            },
            None => BookmarkResolveOutcome::ArchiveReplaced,
        };
    }

    if supports_stable_ids {
        let candidates = container.find_legacy_entry_candidates(&bm.entry_name);
        if candidates.len() == 1 {
            let (index, stable_id) = candidates.into_iter().next().unwrap();
            return BookmarkResolveOutcome::Matched {
                index,
                pos: saved_pos,
                upgraded_entry_id: Some(stable_id),
            };
        }
        return BookmarkResolveOutcome::AmbiguousOrMissing {
            candidate_count: candidates.len(),
        };
    }

    if let Some(index) = container.entries().iter().position(|e| e.name == bm.entry_name) {
        return BookmarkResolveOutcome::Matched {
            index,
            pos: saved_pos,
            upgraded_entry_id: None,
        };
    }

    BookmarkResolveOutcome::AmbiguousOrMissing { candidate_count: 0 }
}

/// Finds the matching entry index after reopening an archive with a different ZIP filename encoding.
///
/// - When `prev_stable_id` is present and `reloaded` supports stable IDs (ZIP), matches STRICTLY
///   by stable ID so a replaced ZIP on disk (even one containing an entry with the exact same
///   filename!) NEVER inherits the previous archive's paragraph/byte offset.
/// - Filename matching is used ONLY when no stable ID is available.
fn resolve_reopened_entry_target(
    reloaded: &dyn ImageContainer,
    prev_stable_id: Option<&str>,
    prev_entry_name: Option<&str>,
    prev_pos: TextPosition,
) -> (usize, TextPosition, bool) {
    let supports_stable_ids = reloaded.stable_entry_id(0).is_some();
    if let Some(id) = prev_stable_id
        && supports_stable_ids
    {
        if let Some(idx) = reloaded.index_of_stable_entry_id(id) {
            return (idx, prev_pos, true);
        }
        return (0, TextPosition::default(), false);
    }
    if let Some(name) = prev_entry_name
        && let Some(idx) = reloaded.entries().iter().position(|e| e.name == name)
    {
        return (idx, prev_pos, true);
    }
    (0, TextPosition::default(), false)
}

fn build_text_bookmark_entry(
    text_viewer: &TextViewerState,
    layout_mode: PageLayoutMode,
) -> Option<BookmarkEntry> {
    let container = text_viewer.container.as_ref()?;
    let entry = container.entries().get(text_viewer.current_index)?;
    let pos = text_viewer.current_position();
    Some(BookmarkEntry {
        container_path: container.root_path().to_path_buf(),
        container_kind: container.kind(),
        display_name: container.display_name(),
        entry_name: entry.name.clone(),
        page_index: text_viewer.current_index,
        total_pages: container.len(),
        layout_mode,
        saved_at_unix: BookmarkEntry::now_unix(),
        is_text: true,
        text_byte_offset: pos.byte_offset,
        text_row_offset: pos.row_offset,
        text_char_offset: pos.char_offset,
        entry_id: container
            .stable_entry_id(text_viewer.current_index)
            .map(str::to_owned),
        is_pdf: false,
        has_pdf_dest: false,
        pdf_dest_x_tenth: 0,
        pdf_dest_y_tenth: 0,
    })
}

/// Core archive-reopen + auto-bookmark path executed by `apply_archive_filename_encoding` in
/// Text Viewer mode: preserves the exact same ZIP entry and reading position across encoding
/// switches, and resets to `(0, TextPosition::default())` if the ZIP on disk was replaced.
fn reload_text_archive_for_filename_encoding(
    text_viewer: &mut TextViewerState,
    bookmarks: &mut BookmarkStore,
    layout_mode: PageLayoutMode,
    txt_enc: hv_core::TextEncodingPreference,
    next: ArchiveFilenameEncoding,
) -> Result<bool, String> {
    let Some(ref container) = text_viewer.container else {
        return Ok(false);
    };
    if container.kind() != ContainerKind::Archive {
        return Ok(false);
    }
    let root = container.root_path().to_path_buf();
    let prev_idx = text_viewer.current_index;
    let prev_stable_id = container.stable_entry_id(prev_idx).map(str::to_owned);
    let prev_name = container.entries().get(prev_idx).map(|e| e.name.clone());
    let prev_pos = text_viewer.current_position();

    let reloaded = ArchiveContainer::open_texts_with_filename_encoding(&root, next)
        .map_err(|e| e.to_string())?;
    let counterpart_images = ArchiveContainer::open_with_filename_encoding(&root, next)
        .map(|i| i.len())
        .unwrap_or(0);
    let (target, restore_pos, _) = resolve_reopened_entry_target(
        &reloaded,
        prev_stable_id.as_deref(),
        prev_name.as_deref(),
        prev_pos,
    );
    text_viewer.counterpart_image_count = counterpart_images;
    text_viewer.set_container(Arc::new(reloaded), target, restore_pos, txt_enc);
    if let Some(bm) = build_text_bookmark_entry(text_viewer, layout_mode) {
        bookmarks.record_last_position(bm);
    }
    Ok(true)
}

fn default_browser_dir() -> PathBuf {
    if let Some(dirs) = directories::UserDirs::new() {
        if let Some(dl) = dirs.download_dir()
            && dl.exists()
        {
            return dl.to_path_buf();
        }
        return dirs.home_dir().to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

impl KkulPixApp {
    pub fn new(
        config: AppConfig,
        initial_path: Option<PathBuf>,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let wake_proxy = proxy.clone();
        let cache = ImageCacheManager::new(
            config.cache_memory_mb,
            config.prefetch_ahead,
            config.prefetch_behind,
            Arc::new(move |key| {
                let _ = wake_proxy.send_event(UserEvent::ImageDecoded(key));
            }),
        );

        let view_state = ViewState {
            layout_mode: config.default_layout_mode,
            last_double_direction: if config.last_double_direction.is_double() {
                config.last_double_direction
            } else {
                PageLayoutMode::DoubleLeftToRight
            },
            cover_single: config.cover_single,
            fit_mode: config.default_fit_mode,
            filter_mode: config.default_filter_mode,
            auto_rotate_exif: config.auto_rotate_exif,
            use_monitor_icc: config.use_monitor_icc,
            ..ViewState::default()
        };

        let egui_ctx = egui::Context::default();
        configure_system_fonts(&egui_ctx, config.cjk_font_preference);
        configure_studio_theme(&egui_ctx);

        let start_dir = initial_path
            .as_ref()
            .and_then(|p| {
                if p.is_dir() {
                    Some(p.clone())
                } else {
                    p.parent().map(|parent| parent.to_path_buf())
                }
            })
            .unwrap_or_else(default_browser_dir);

        let browser = FileBrowserState::new(start_dir, proxy.clone());
        let bookmarks = BookmarkStore::load();

        Self {
            config,
            bookmarks,
            initial_path,
            proxy,
            mode: AppMode::Browser,
            browser,
            text_viewer: TextViewerState::default(),
            pdf_viewer: PdfViewerState::default(),
            native_pdf: None,
            pending_pdf_restore_dest: None,
            last_viewer_kind: LastViewerKind::Image,
            image_list: ImageListState::default(),
            pending_archive_picker: None,
            bookmarks_panel: BookmarksPanelState::default(),
            window: None,
            renderer: None,
            egui_ctx,
            egui_state: None,
            container: None,
            image_counterpart_text_count: 0,
            current_index: 0,
            active_decoded: None,
            secondary_decoded: None,
            active_error: None,
            cache,
            view_state,
            modifiers: ModifiersState::empty(),
            cursor_physical: None,
            is_dragging: false,
            last_drag_pos: None,
            last_left_click: None,
            wheel_accum: 0.0,
            webtoon_scroll_y: 0.0,
            webtoon_width_ratio: 0.78,
            anim_frame_index: 0,
            anim_playing: true,
            anim_next_frame_at: None,
            monitor_profile: None,
            last_bookmark_save_at: None,
            toast: None,
        }
    }

    /// Reads the active macOS monitor's ICC color profile and updates the decoder cache.
    /// If the display profile changed while viewing an image, reloads with the new profile.
    fn sync_monitor_color_profile(&mut self, reload_if_changed: bool) {
        let detected = self
            .window
            .as_ref()
            .and_then(|w| hv_platform_macos::current_monitor_color_profile(w.as_ref()));

        if let Some(ref prof) = detected {
            let changed_name = self
                .monitor_profile
                .as_ref()
                .map(|p| p.name.as_str() != prof.name.as_str())
                .unwrap_or(true);
            if changed_name {
                tracing::info!(
                    "Detected display ICC profile: {} ({} bytes)",
                    prof.name,
                    prof.icc_bytes.len()
                );
            }
            self.monitor_profile = Some(prof.clone());
        }

        let target_icc = if self.view_state.use_monitor_icc {
            self.monitor_profile
                .as_ref()
                .map(|p| Arc::new(p.icc_bytes.clone()))
        } else {
            None
        };

        let icc_changed = self.cache.set_monitor_icc(target_icc);
        if icc_changed && reload_if_changed && self.container.is_some() {
            self.cache.reset_generation();
            if let Some(ref mut r) = self.renderer {
                r.clear_vram_textures();
            }
            self.active_decoded = None;
            self.secondary_decoded = None;
            self.load_current_image(false);
            if let Some(ref prof) = self.monitor_profile
                && self.view_state.use_monitor_icc
            {
                self.show_toast(format!("Display ICC: {}", prof.name));
            }
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(ToastMessage {
            text: msg.into(),
            expires_at: Instant::now() + Duration::from_millis(1600),
        });
        self.request_redraw();
    }

    fn request_redraw(&self) {
        if let Some(ref w) = self.window {
            w.request_redraw();
        }
    }

    fn sync_native_pdf_visibility(&mut self, canvas_rect: Option<egui::Rect>) {
        let should_show = self.mode == AppMode::PdfViewer
            && !self.bookmarks_panel.open
            && !self.image_list.open
            && !self.pdf_viewer.has_modal_overlay()
            && self.pdf_viewer.has_document()
            && canvas_rect.is_some();

        let mut scale_sync_redraw = false;
        if let Some(ref mut pdf) = self.native_pdf {
            if should_show
                && let Some(rect) = canvas_rect
                && rect.width() >= 4.0
                && rect.height() >= 4.0
            {
                let frame_or_scale_changed = pdf.set_frame_logical(
                    rect.min.x as f64,
                    rect.min.y as f64,
                    rect.width() as f64,
                    rect.height() as f64,
                );
                pdf.set_visible(true);
                let actual_scale = pdf.scale_factor();
                if frame_or_scale_changed || (self.pdf_viewer.current_scale - actual_scale).abs() > 0.002 {
                    self.pdf_viewer.current_scale = actual_scale;
                    self.pdf_viewer.sync_page(pdf.current_page_index());
                    if frame_or_scale_changed {
                        scale_sync_redraw = true;
                    }
                }
            } else {
                pdf.set_visible(false);
            }
        }
        if scale_sync_redraw {
            self.request_redraw();
        }
    }

    fn apply_cjk_font_preference(&mut self, pref: CjkFontPreference) {
        if self.config.cjk_font_preference == pref {
            return;
        }
        // Prepare and validate the complete new font bundle BEFORE touching UI or saving config!
        let plan = build_system_font_plan(pref);
        let bundle = build_validated_font_definitions(&plan);
        if bundle.cjk_sans_loaded == 0 {
            tracing::warn!(
                "Keeping current working font set: no usable CJK fonts validated for {}",
                pref.bcp47()
            );
            self.show_toast(format!(
                "CJK 글꼴 전환 실패({}): 현재 글꼴 세트를 유지합니다",
                pref.label()
            ));
            return;
        }

        self.egui_ctx.set_fonts(bundle.defs);
        self.config.cjk_font_preference = pref;
        if let Err(err) = self.config.save() {
            tracing::warn!("Failed to save CJK font preference: {err}");
        }
        self.show_toast(format!("CJK 글꼴 우선순위: {}", pref.label()));
    }

    fn open_path(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.sync_native_pdf_visibility(None);
            self.browser.navigate_to(path, None);
            self.mode = AppMode::Browser;
            self.update_window_title();
            self.request_redraw();
            return;
        }
        if is_supported_pdf(&path) {
            self.open_pdf_file(path, None);
            return;
        }
        if is_supported_archive(&path) {
            self.open_archive_file(path);
            return;
        }
        if is_supported_text(&path) {
            self.open_text_file(path);
            return;
        }
        self.open_image_file(path);
    }

    fn open_pdf_file(&mut self, path: PathBuf, explicit_dest: Option<PdfDestinationPos>) {
        self.record_current_auto_bookmark();
        self.image_list.close();
        self.pending_archive_picker = None;
        self.bookmarks_panel.open = false;

        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let saved_dest = explicit_dest.or_else(|| {
            self.bookmarks
                .find_last_pdf_position(&canonical)
                .map(|bm| PdfDestinationPos {
                    page_index: bm.page_index,
                    x: if bm.has_pdf_dest {
                        (bm.pdf_dest_x_tenth as f64) / 10.0
                    } else {
                        0.0
                    },
                    y: if bm.has_pdf_dest {
                        (bm.pdf_dest_y_tenth as f64) / 10.0
                    } else {
                        0.0
                    },
                })
        });
        let has_exact_xy = explicit_dest.is_some()
            || self
                .bookmarks
                .find_last_pdf_position(&canonical)
                .is_some_and(|bm| bm.has_pdf_dest);

        let outcome = match self.native_pdf.as_mut() {
            Some(pdf) => pdf.open_url(&canonical),
            None => PdfOpenOutcome::Error("PDF 뷰어 초기화에 실패했습니다".to_string()),
        };

        self.mode = AppMode::PdfViewer;
        self.last_viewer_kind = LastViewerKind::Pdf;
        self.pending_pdf_restore_dest = None;

        match outcome {
            PdfOpenOutcome::Opened(info) => {
                self.finish_opening_pdf(info, saved_dest, has_exact_xy);
            }
            PdfOpenOutcome::Locked { path, display_name } => {
                self.pending_pdf_restore_dest = saved_dest;
                self.pdf_viewer.set_locked(path, display_name);
                self.sync_native_pdf_visibility(None);
                if let Some(ref pdf) = self.native_pdf {
                    pdf.focus_host_view();
                }
                self.update_window_title();
                self.request_redraw();
            }
            PdfOpenOutcome::Error(err) => {
                self.pdf_viewer.set_error(err.clone());
                self.sync_native_pdf_visibility(None);
                if let Some(ref pdf) = self.native_pdf {
                    pdf.focus_host_view();
                }
                self.update_window_title();
                self.show_toast(format!("PDF 열기 실패: {err}"));
            }
        }
    }

    fn finish_opening_pdf(
        &mut self,
        info: hv_platform_macos::PdfDocumentInfo,
        restore_dest: Option<PdfDestinationPos>,
        has_exact_xy: bool,
    ) {
        let display_mode = self.config.pdf_viewer.display_mode;
        let fit_mode = self.config.pdf_viewer.fit_mode;
        let zoom_scale = self.config.pdf_viewer.zoom_scale;

        let mut initial_page = 0usize;
        let mut resumed = false;
        let mut scale = zoom_scale;

        if let Some(ref mut pdf) = self.native_pdf {
            pdf.set_display_mode(display_mode);
            pdf.set_fit_mode(fit_mode, zoom_scale);
            if let Some(dest) = restore_dest {
                let clamped_page = dest.page_index.min(info.page_count.saturating_sub(1));
                if has_exact_xy {
                    pdf.go_to_destination(PdfDestinationPos {
                        page_index: clamped_page,
                        x: dest.x,
                        y: dest.y,
                    });
                } else {
                    pdf.go_to_page(clamped_page);
                }
                initial_page = clamped_page;
                resumed = clamped_page > 0 || (has_exact_xy && (dest.x.abs() > 0.5 || dest.y.abs() > 0.5));
            }
            scale = pdf.scale_factor();
        }

        let title = info.title.clone();
        let pages = info.page_count;
        let allows_copying = info.allows_copying;
        self.pdf_viewer.set_opened(info, initial_page, scale);
        self.update_window_title();
        self.record_current_auto_bookmark();

        if resumed {
            self.show_toast(format!("이어서 읽기: {title} [p. {}/{pages}]", initial_page + 1));
        } else if !allows_copying {
            self.show_toast(format!("PDF: {title} ({pages}쪽 · 복사 제한)"));
        } else {
            self.show_toast(format!("PDF: {title} ({pages}쪽)"));
        }
        self.request_redraw();
    }

    fn build_pdf_bookmark_entry(&self) -> Option<BookmarkEntry> {
        let info = self.pdf_viewer.doc_info.as_ref()?;
        let dest = self
            .native_pdf
            .as_ref()
            .and_then(|pdf| pdf.current_destination());
        let page_index = dest
            .map(|d| d.page_index)
            .unwrap_or(self.pdf_viewer.current_page)
            .min(info.page_count.saturating_sub(1));
        let (has_pdf_dest, pdf_dest_x_tenth, pdf_dest_y_tenth) = match dest {
            Some(d) => (
                true,
                (d.x * 10.0).round() as i32,
                (d.y * 10.0).round() as i32,
            ),
            None => (false, 0, 0),
        };
        Some(BookmarkEntry {
            container_path: info.path.clone(),
            container_kind: ContainerKind::Folder,
            display_name: info.title.clone(),
            entry_name: format!("p. {}", page_index + 1),
            page_index,
            total_pages: info.page_count,
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: BookmarkEntry::now_unix(),
            is_text: false,
            text_byte_offset: 0,
            text_row_offset: 0,
            text_char_offset: 0,
            entry_id: None,
            is_pdf: true,
            has_pdf_dest,
            pdf_dest_x_tenth,
            pdf_dest_y_tenth,
        })
    }

    fn open_image_file(&mut self, path: PathBuf) {
        self.sync_native_pdf_visibility(None);
        match FolderContainer::open_from_path(&path) {
            Ok((folder, start_index)) => {
                let counterpart_texts = FolderContainer::open_texts_from_path(folder.root_path())
                    .map(|(t, _)| t.len())
                    .unwrap_or(0);
                self.mode = AppMode::Viewer;
                self.last_viewer_kind = LastViewerKind::Image;
                self.image_counterpart_text_count = counterpart_texts;
                self.set_container(Arc::new(folder), start_index, false);
            }
            Err(err) => {
                tracing::warn!("Could not open {}: {err}", path.display());
                self.show_toast(format!("Cannot open: {err}"));
            }
        }
    }

    fn open_text_file(&mut self, path: PathBuf) {
        self.sync_native_pdf_visibility(None);
        match FolderContainer::open_texts_from_path(&path) {
            Ok((folder, start_index)) => {
                self.record_current_auto_bookmark();
                self.image_list.close();
                let target_name = folder
                    .entries()
                    .get(start_index)
                    .map(|e| e.name.clone())
                    .unwrap_or_default();
                let counterpart_images = FolderContainer::open_from_path(folder.root_path())
                    .map(|(i, _)| i.len())
                    .unwrap_or(0);
                let saved = self
                    .bookmarks
                    .find_last_position_for(folder.root_path(), true)
                    .cloned();
                let restore_pos = match saved {
                    Some(bm) if bm.entry_name == target_name => TextPosition {
                        byte_offset: bm.text_byte_offset,
                        row_offset: bm.text_row_offset,
                        char_offset: bm.text_char_offset,
                    },
                    _ => TextPosition::default(),
                };
                let chapter_count = folder.len();
                let enc_pref = self.config.text_viewer.encoding;
                self.text_viewer.counterpart_image_count = counterpart_images;
                self.text_viewer
                    .set_container(Arc::new(folder), start_index, restore_pos, enc_pref);
                self.mode = AppMode::TextViewer;
                self.last_viewer_kind = LastViewerKind::Text;
                self.update_window_title();
                if restore_pos.is_nonzero() {
                    self.show_toast(format!(
                        "이어서 읽기: {} ({:.1}%)",
                        target_name,
                        self.text_viewer.progress_percent()
                    ));
                } else if let Some(enc) = self.text_viewer.active_encoding() {
                    self.show_toast(format!(
                        "{target_name} ({chapter_count}개 파일 · {})",
                        enc.label()
                    ));
                }
                self.request_redraw();
            }
            Err(err) => {
                tracing::warn!("Could not open text {}: {err}", path.display());
                self.show_toast(format!("Cannot open text: {err}"));
            }
        }
    }

    fn open_text_archive_container(
        &mut self,
        archive: ArchiveContainer,
        counterpart_image_count: usize,
    ) {
        self.record_current_auto_bookmark();
        self.image_list.close();
        let saved = self
            .bookmarks
            .find_last_position_for(archive.root_path(), true)
            .cloned();
        let (start_index, restore_pos, resumed) = match saved {
            Some(ref bm) => match resolve_bookmark_target(&archive, bm) {
                BookmarkResolveOutcome::Matched {
                    index,
                    pos,
                    upgraded_entry_id,
                } => {
                    if let Some(ref new_id) = upgraded_entry_id
                        && self.bookmarks.upgrade_legacy_entry_id(
                            archive.root_path(),
                            true,
                            &bm.entry_name,
                            new_id,
                        )
                    {
                        let _ = self.bookmarks.save();
                    }
                    let is_resumed = index > 0 || pos.is_nonzero();
                    (index, pos, is_resumed)
                }
                BookmarkResolveOutcome::ArchiveReplaced
                | BookmarkResolveOutcome::AmbiguousOrMissing { .. } => {
                    (0, TextPosition::default(), false)
                }
            },
            None => (0, TextPosition::default(), false),
        };
        let name = archive.display_name();
        let count = archive.len();
        let enc_pref = self.config.text_viewer.encoding;
        self.sync_native_pdf_visibility(None);
        self.text_viewer.counterpart_image_count = counterpart_image_count;
        self.text_viewer
            .set_container(Arc::new(archive), start_index, restore_pos, enc_pref);
        self.mode = AppMode::TextViewer;
        self.last_viewer_kind = LastViewerKind::Text;
        self.update_window_title();
        if resumed {
            self.show_toast(format!(
                "이어서 읽기: {name} [{}/{}] ({:.1}%)",
                start_index + 1,
                count,
                self.text_viewer.progress_percent()
            ));
        } else {
            let enc = self
                .text_viewer
                .active_encoding()
                .map(|e| e.label())
                .unwrap_or("UTF-8");
            if counterpart_image_count > 0 {
                self.show_toast(format!(
                    "텍스트 압축파일: {name} ({count}화 · {enc} · V: 이미지 {counterpart_image_count}장)"
                ));
            } else {
                self.show_toast(format!("텍스트 압축파일: {name} ({count}화 · {enc})"));
            }
        }
        self.request_redraw();
    }

    fn open_image_archive_container(
        &mut self,
        archive: ArchiveContainer,
        counterpart_text_count: usize,
    ) {
        let saved = self
            .bookmarks
            .find_last_position_for(archive.root_path(), false)
            .cloned();
        let (start_index, resumed) = match saved {
            Some(ref bm) => match resolve_bookmark_target(&archive, bm) {
                BookmarkResolveOutcome::Matched {
                    index,
                    upgraded_entry_id,
                    ..
                } => {
                    if let Some(ref new_id) = upgraded_entry_id
                        && self.bookmarks.upgrade_legacy_entry_id(
                            archive.root_path(),
                            false,
                            &bm.entry_name,
                            new_id,
                        )
                    {
                        let _ = self.bookmarks.save();
                    }
                    (index, index > 0)
                }
                BookmarkResolveOutcome::ArchiveReplaced
                | BookmarkResolveOutcome::AmbiguousOrMissing { .. } => (0, false),
            },
            None => (0, false),
        };
        self.sync_native_pdf_visibility(None);
        let name = archive.display_name();
        let count = archive.len();
        self.mode = AppMode::Viewer;
        self.last_viewer_kind = LastViewerKind::Image;
        self.image_counterpart_text_count = counterpart_text_count;
        self.set_container(Arc::new(archive), start_index, false);
        if resumed {
            self.show_toast(format!(
                "Resumed {name} at [{}/{}]",
                start_index + 1,
                count
            ));
        } else if counterpart_text_count > 0 {
            self.show_toast(format!(
                "Archive: {name} ({count} images · V: 텍스트 {counterpart_text_count}개)"
            ));
        } else {
            self.show_toast(format!("Archive: {name} ({count} images)"));
        }
    }

    /// Switches between Image Viewer and Text Viewer for the currently open mixed archive or folder.
    fn switch_mixed_archive_mode(&mut self) {
        let zip_enc = self.config.archive_filename_encoding;
        match self.mode {
            AppMode::Viewer => {
                let Some(ref container) = self.container else {
                    return;
                };
                let root = container.root_path().to_path_buf();
                let kind = container.kind();
                let img_count = container.len();
                match kind {
                    ContainerKind::Archive => {
                        match ArchiveContainer::open_texts_with_filename_encoding(&root, zip_enc) {
                            Ok(txt_arc) => self.open_text_archive_container(txt_arc, img_count),
                            Err(_) => self.show_toast("이 압축파일에는 텍스트 파일이 없습니다"),
                        }
                    }
                    ContainerKind::Folder => match FolderContainer::open_texts_from_path(&root) {
                        Ok((txt_folder, _)) => {
                            let saved = self
                                .bookmarks
                                .find_last_position_for(txt_folder.root_path(), true)
                                .cloned();
                            let (idx, pos) = match saved {
                                Some(ref bm) => match resolve_bookmark_target(&txt_folder, bm) {
                                    BookmarkResolveOutcome::Matched { index, pos, .. } => {
                                        (index, pos)
                                    }
                                    BookmarkResolveOutcome::ArchiveReplaced
                                    | BookmarkResolveOutcome::AmbiguousOrMissing { .. } => {
                                        (0, TextPosition::default())
                                    }
                                },
                                None => (0, TextPosition::default()),
                            };
                            self.record_current_auto_bookmark();
                            self.image_list.close();
                            let enc = self.config.text_viewer.encoding;
                            self.text_viewer.counterpart_image_count = img_count;
                            self.text_viewer.set_container(Arc::new(txt_folder), idx, pos, enc);
                            self.mode = AppMode::TextViewer;
                            self.last_viewer_kind = LastViewerKind::Text;
                            self.update_window_title();
                            self.request_redraw();
                        }
                        Err(_) => self.show_toast("이 폴더에는 텍스트 파일이 없습니다"),
                    },
                }
            }
            AppMode::TextViewer => {
                let Some(ref container) = self.text_viewer.container else {
                    return;
                };
                let root = container.root_path().to_path_buf();
                let kind = container.kind();
                let txt_count = container.len();
                match kind {
                    ContainerKind::Archive => {
                        match ArchiveContainer::open_with_filename_encoding(&root, zip_enc) {
                            Ok(img_arc) => {
                                self.record_current_auto_bookmark();
                                self.open_image_archive_container(img_arc, txt_count);
                            }
                            Err(_) => self.show_toast("이 압축파일에는 이미지가 없습니다"),
                        }
                    }
                    ContainerKind::Folder => match FolderContainer::open_from_path(&root) {
                        Ok((img_folder, _)) => {
                            let saved = self
                                .bookmarks
                                .find_last_position_for(img_folder.root_path(), false)
                                .cloned();
                            let idx = saved
                                .map(|bm| {
                                    img_folder
                                        .entries()
                                        .iter()
                                        .position(|e| e.name == bm.entry_name)
                                        .unwrap_or_else(|| {
                                            bm.page_index.min(img_folder.len().saturating_sub(1))
                                        })
                                })
                                .unwrap_or(0);
                            self.record_current_auto_bookmark();
                            self.image_list.close();
                            self.mode = AppMode::Viewer;
                            self.last_viewer_kind = LastViewerKind::Image;
                            self.image_counterpart_text_count = txt_count;
                            self.set_container(Arc::new(img_folder), idx, false);
                            self.request_redraw();
                        }
                        Err(_) => self.show_toast("이 폴더에는 이미지가 없습니다"),
                    },
                }
            }
            AppMode::Browser | AppMode::PdfViewer => {}
        }
    }

    /// Applies a new legacy ZIP filename encoding mode (`Auto` / `CP949` / `CP437`), persisting
    /// config and immediately re-indexing the currently open archive while keeping the EXACT same
    /// chapter/image via its stable ZIP entry identity even when sort order flips.
    fn apply_archive_filename_encoding(&mut self, next: ArchiveFilenameEncoding) {
        self.config.archive_filename_encoding = next;
        if let Err(err) = self.config.save() {
            tracing::warn!("Failed to save archive filename encoding: {err}");
        }

        match self.mode {
            AppMode::TextViewer => {
                match reload_text_archive_for_filename_encoding(
                    &mut self.text_viewer,
                    &mut self.bookmarks,
                    self.view_state.layout_mode,
                    self.config.text_viewer.encoding,
                    next,
                ) {
                    Ok(true) => {
                        self.last_bookmark_save_at = Some(Instant::now());
                        if let Err(err) = self.bookmarks.save() {
                            tracing::warn!("Failed to save bookmarks: {err}");
                        }
                        self.update_window_title();
                        self.show_toast(format!("ZIP 파일명 인코딩: {}", next.label()));
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.show_toast(format!("ZIP 다시 열기 실패: {err}"));
                    }
                }
            }
            AppMode::Viewer => {
                let Some(ref container) = self.container else {
                    return;
                };
                if container.kind() != ContainerKind::Archive {
                    return;
                }
                let root = container.root_path().to_path_buf();
                let prev_idx = self.current_index;
                let prev_stable_id = container.stable_entry_id(prev_idx).map(str::to_owned);
                let prev_name = container.entries().get(prev_idx).map(|e| e.name.clone());

                match ArchiveContainer::open_with_filename_encoding(&root, next) {
                    Ok(reloaded) => {
                        let counterpart_texts =
                            ArchiveContainer::open_texts_with_filename_encoding(&root, next)
                                .map(|t| t.len())
                                .unwrap_or(0);
                        let (target, _, _) = resolve_reopened_entry_target(
                            &reloaded,
                            prev_stable_id.as_deref(),
                            prev_name.as_deref(),
                            TextPosition::default(),
                        );
                        self.image_counterpart_text_count = counterpart_texts;
                        self.set_container(Arc::new(reloaded), target, false);
                        self.record_current_auto_bookmark();
                        self.show_toast(format!("ZIP Filename Encoding: {}", next.label()));
                    }
                    Err(err) => {
                        self.show_toast(format!("Failed to reopen archive: {err}"));
                    }
                }
            }
            AppMode::Browser | AppMode::PdfViewer => {}
        }
    }

    fn current_bookmark_entry(&self) -> Option<BookmarkEntry> {
        if self.mode == AppMode::PdfViewer
            || (self.mode == AppMode::Browser
                && self.last_viewer_kind == LastViewerKind::Pdf
                && self.pdf_viewer.has_document())
        {
            return self.build_pdf_bookmark_entry();
        }
        if self.mode == AppMode::TextViewer
            || (self.mode == AppMode::Browser
                && self.last_viewer_kind == LastViewerKind::Text
                && self.text_viewer.has_document())
        {
            return build_text_bookmark_entry(&self.text_viewer, self.view_state.layout_mode);
        }
        let container = self.container.as_ref()?;
        let entry = container.entries().get(self.current_index)?;
        Some(BookmarkEntry {
            container_path: container.root_path().to_path_buf(),
            container_kind: container.kind(),
            display_name: container.display_name(),
            entry_name: entry.name.clone(),
            page_index: self.current_index,
            total_pages: container.len(),
            layout_mode: self.view_state.layout_mode,
            saved_at_unix: BookmarkEntry::now_unix(),
            is_text: false,
            text_byte_offset: 0,
            text_row_offset: 0,
            text_char_offset: 0,
            entry_id: container
                .stable_entry_id(self.current_index)
                .map(str::to_owned),
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        })
    }

    fn record_current_auto_bookmark(&mut self) {
        if let Some(entry) = self.current_bookmark_entry() {
            self.bookmarks.record_last_position(entry);
            self.last_bookmark_save_at = Some(Instant::now());
            if let Err(err) = self.bookmarks.save() {
                tracing::warn!("Failed to save bookmarks: {err}");
            }
        }
    }

    fn record_current_auto_bookmark_throttled(&mut self) {
        if let Some(entry) = self.current_bookmark_entry() {
            self.bookmarks.record_last_position(entry);
            let should_flush = self
                .last_bookmark_save_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(1500));
            if should_flush {
                self.last_bookmark_save_at = Some(Instant::now());
                if let Err(err) = self.bookmarks.save() {
                    tracing::warn!("Failed to save bookmarks: {err}");
                }
            }
        }
    }

    fn persist_window_size(&mut self) {
        let Some(ref window) = self.window else {
            return;
        };
        if window.fullscreen().is_some() {
            return;
        }
        let phys = window.inner_size();
        if phys.width == 0 || phys.height == 0 {
            return;
        }
        let scale = window.scale_factor().max(0.5);
        let logical_w = ((phys.width as f64) / scale).round() as u32;
        let logical_h = ((phys.height as f64) / scale).round() as u32;
        if logical_w >= 480 && logical_h >= 360 {
            self.config.window_width = logical_w;
            self.config.window_height = logical_h;
            if let Err(err) = self.config.save() {
                tracing::warn!("Failed to save config: {err}");
            }
        }
    }

    fn persist_view_preferences(&mut self) {
        self.config.default_layout_mode = self.view_state.layout_mode;
        self.config.last_double_direction = self.view_state.last_double_direction;
        self.config.cover_single = self.view_state.cover_single;
        self.config.use_monitor_icc = self.view_state.use_monitor_icc;
        if let Err(err) = self.config.save() {
            tracing::warn!("Failed to save view preferences: {err}");
        }
    }

    fn persist_state_on_exit(&mut self) {
        self.record_current_auto_bookmark();
        self.config.default_layout_mode = self.view_state.layout_mode;
        self.config.last_double_direction = self.view_state.last_double_direction;
        self.config.cover_single = self.view_state.cover_single;
        self.config.use_monitor_icc = self.view_state.use_monitor_icc;
        self.persist_window_size();
    }

    fn open_bookmark_entry(&mut self, bm: BookmarkEntry) {
        self.bookmarks_panel.open = false;
        self.image_list.close();
        self.pending_archive_picker = None;
        let zip_enc = self.config.archive_filename_encoding;

        if bm.is_pdf {
            let dest = Some(PdfDestinationPos {
                page_index: bm.page_index,
                x: if bm.has_pdf_dest {
                    (bm.pdf_dest_x_tenth as f64) / 10.0
                } else {
                    0.0
                },
                y: if bm.has_pdf_dest {
                    (bm.pdf_dest_y_tenth as f64) / 10.0
                } else {
                    0.0
                },
            });
            self.open_pdf_file(bm.container_path, dest);
            return;
        }

        self.sync_native_pdf_visibility(None);
        if bm.is_text {
            let enc_pref = self.config.text_viewer.encoding;
            match bm.container_kind {
                ContainerKind::Archive => {
                    match ArchiveContainer::open_texts_with_filename_encoding(
                        &bm.container_path,
                        zip_enc,
                    ) {
                        Ok(archive) => {
                            let counterpart_images = ArchiveContainer::open_with_filename_encoding(
                                &bm.container_path,
                                zip_enc,
                            )
                            .map(|i| i.len())
                            .unwrap_or(0);
                            let name = archive.display_name();
                            let total = archive.len();
                            match resolve_bookmark_target(&archive, &bm) {
                                BookmarkResolveOutcome::Matched {
                                    index: target,
                                    pos: restore_pos,
                                    upgraded_entry_id,
                                } => {
                                    self.record_current_auto_bookmark();
                                    if let Some(ref new_id) = upgraded_entry_id
                                        && self.bookmarks.upgrade_legacy_entry_id(
                                            &bm.container_path,
                                            true,
                                            &bm.entry_name,
                                            new_id,
                                        )
                                    {
                                        let _ = self.bookmarks.save();
                                    }
                                    self.text_viewer.counterpart_image_count = counterpart_images;
                                    self.text_viewer.set_container(
                                        Arc::new(archive),
                                        target,
                                        restore_pos,
                                        enc_pref,
                                    );
                                    self.mode = AppMode::TextViewer;
                                    self.last_viewer_kind = LastViewerKind::Text;
                                    self.update_window_title();
                                    self.show_toast(format!(
                                        "Resumed: {name} [{}/{}] ({:.1}%)",
                                        target + 1,
                                        total,
                                        self.text_viewer.progress_percent()
                                    ));
                                }
                                BookmarkResolveOutcome::ArchiveReplaced => {
                                    self.record_current_auto_bookmark();
                                    self.text_viewer.counterpart_image_count = counterpart_images;
                                    self.text_viewer.set_container(
                                        Arc::new(archive),
                                        0,
                                        TextPosition::default(),
                                        enc_pref,
                                    );
                                    self.mode = AppMode::TextViewer;
                                    self.last_viewer_kind = LastViewerKind::Text;
                                    self.update_window_title();
                                    self.show_toast(format!(
                                        "{name}: 압축파일이 변경되어 첫 회차부터 엽니다"
                                    ));
                                }
                                BookmarkResolveOutcome::AmbiguousOrMissing { candidate_count } => {
                                    // Preserve existing bookmark & do NOT apply stale offset to another chapter!
                                    let msg = if candidate_count > 1 {
                                        format!(
                                            "원래 회차 '{}'의 후보가 {}개여서 확정할 수 없습니다 — 목록에서 회차를 선택하세요",
                                            bm.entry_name, candidate_count
                                        )
                                    } else {
                                        format!(
                                            "원래 회차 '{}'을(를) 확인할 수 없습니다 — 목록에서 회차를 선택하세요",
                                            bm.entry_name
                                        )
                                    };
                                    self.pending_archive_picker = Some(PendingArchivePicker {
                                        container: Arc::new(archive),
                                        is_text: true,
                                        counterpart_count: counterpart_images,
                                        title: format!("{name} — 회차 선택 ({})", bm.entry_name),
                                    });
                                    self.image_list.open_at(0);
                                    self.show_toast(msg);
                                }
                            }
                        }
                        Err(err) => self.show_toast(format!("Cannot resume text archive: {err}")),
                    }
                }
                ContainerKind::Folder => {
                    match FolderContainer::open_texts_from_path(&bm.container_path) {
                        Ok((folder, _)) => {
                            let counterpart_images = FolderContainer::open_from_path(folder.root_path())
                                .map(|(i, _)| i.len())
                                .unwrap_or(0);
                            let name = folder.display_name();
                            let total = folder.len();
                            match resolve_bookmark_target(&folder, &bm) {
                                BookmarkResolveOutcome::Matched {
                                    index: target,
                                    pos: restore_pos,
                                    ..
                                } => {
                                    self.record_current_auto_bookmark();
                                    self.text_viewer.counterpart_image_count = counterpart_images;
                                    self.text_viewer.set_container(
                                        Arc::new(folder),
                                        target,
                                        restore_pos,
                                        enc_pref,
                                    );
                                    self.mode = AppMode::TextViewer;
                                    self.last_viewer_kind = LastViewerKind::Text;
                                    self.update_window_title();
                                    self.show_toast(format!(
                                        "Resumed: {name} [{}/{}] ({:.1}%)",
                                        target + 1,
                                        total,
                                        self.text_viewer.progress_percent()
                                    ));
                                }
                                BookmarkResolveOutcome::ArchiveReplaced
                                | BookmarkResolveOutcome::AmbiguousOrMissing { .. } => {
                                    self.pending_archive_picker = Some(PendingArchivePicker {
                                        container: Arc::new(folder),
                                        is_text: true,
                                        counterpart_count: counterpart_images,
                                        title: format!("{name} — 회차 선택 ({})", bm.entry_name),
                                    });
                                    self.image_list.open_at(0);
                                    self.show_toast(format!(
                                        "원래 회차 '{}'을(를) 찾을 수 없습니다 — 목록에서 선택하세요",
                                        bm.entry_name
                                    ));
                                }
                            }
                        }
                        Err(err) => self.show_toast(format!("Cannot resume text folder: {err}")),
                    }
                }
            }
            self.request_redraw();
            return;
        }

        match bm.container_kind {
            ContainerKind::Archive => {
                match ArchiveContainer::open_with_filename_encoding(&bm.container_path, zip_enc) {
                    Ok(archive) => {
                        let counterpart_texts = ArchiveContainer::open_texts_with_filename_encoding(
                            &bm.container_path,
                            zip_enc,
                        )
                        .map(|t| t.len())
                        .unwrap_or(0);
                        let name = archive.display_name();
                        let total = archive.len();
                        match resolve_bookmark_target(&archive, &bm) {
                            BookmarkResolveOutcome::Matched {
                                index: target,
                                upgraded_entry_id,
                                ..
                            } => {
                                if let Some(ref new_id) = upgraded_entry_id
                                    && self.bookmarks.upgrade_legacy_entry_id(
                                        &bm.container_path,
                                        false,
                                        &bm.entry_name,
                                        new_id,
                                    )
                                {
                                    let _ = self.bookmarks.save();
                                }
                                self.mode = AppMode::Viewer;
                                self.last_viewer_kind = LastViewerKind::Image;
                                self.image_counterpart_text_count = counterpart_texts;
                                self.set_container(Arc::new(archive), target, false);
                                self.show_toast(format!("Resumed: {name} [{}/{}]", target + 1, total));
                            }
                            BookmarkResolveOutcome::ArchiveReplaced => {
                                self.mode = AppMode::Viewer;
                                self.last_viewer_kind = LastViewerKind::Image;
                                self.image_counterpart_text_count = counterpart_texts;
                                self.set_container(Arc::new(archive), 0, false);
                                self.show_toast(format!(
                                    "{name}: 압축파일이 변경되어 첫 이미지부터 엽니다"
                                ));
                            }
                            BookmarkResolveOutcome::AmbiguousOrMissing { candidate_count } => {
                                let msg = if candidate_count > 1 {
                                    format!(
                                        "원래 이미지 '{}'의 후보가 {}개여서 확정할 수 없습니다 — 목록에서 선택하세요",
                                        bm.entry_name, candidate_count
                                    )
                                } else {
                                    format!(
                                        "원래 이미지 '{}'을(를) 확인할 수 없습니다 — 목록에서 선택하세요",
                                        bm.entry_name
                                    )
                                };
                                self.pending_archive_picker = Some(PendingArchivePicker {
                                    container: Arc::new(archive),
                                    is_text: false,
                                    counterpart_count: counterpart_texts,
                                    title: format!("{name} — 이미지 선택 ({})", bm.entry_name),
                                });
                                self.image_list.open_at(0);
                                self.show_toast(msg);
                            }
                        }
                    }
                    Err(err) => {
                        self.show_toast(format!("Cannot resume archive: {err}"));
                    }
                }
            }
            ContainerKind::Folder => match FolderContainer::open_from_path(&bm.container_path) {
                Ok((folder, _)) => {
                    let counterpart_texts = FolderContainer::open_texts_from_path(folder.root_path())
                        .map(|(t, _)| t.len())
                        .unwrap_or(0);
                    let target = folder
                        .entries()
                        .iter()
                        .position(|e| e.name == bm.entry_name)
                        .unwrap_or_else(|| bm.page_index.min(folder.len().saturating_sub(1)));
                    let name = folder.display_name();
                    let total = folder.len();
                    self.mode = AppMode::Viewer;
                    self.last_viewer_kind = LastViewerKind::Image;
                    self.image_counterpart_text_count = counterpart_texts;
                    self.set_container(Arc::new(folder), target, false);
                    self.show_toast(format!("Resumed: {name} [{}/{}]", target + 1, total));
                }
                Err(err) => {
                    self.show_toast(format!("Cannot resume folder: {err}"));
                }
            },
        }
    }

    fn open_archive_file(&mut self, path: PathBuf) {
        let zip_enc = self.config.archive_filename_encoding;
        let img_res = ArchiveContainer::open_with_filename_encoding(&path, zip_enc);
        let txt_res = ArchiveContainer::open_texts_with_filename_encoding(&path, zip_enc);

        match (img_res, txt_res) {
            (Ok(img_arc), Ok(txt_arc)) => {
                let img_count = img_arc.len();
                let txt_count = txt_arc.len();
                if choose_mixed_archive_prefers_text(img_count, txt_count) {
                    self.open_text_archive_container(txt_arc, img_count);
                } else {
                    self.open_image_archive_container(img_arc, txt_count);
                }
            }
            (Ok(archive), Err(_)) => {
                self.open_image_archive_container(archive, 0);
            }
            (Err(_), Ok(txt_arc)) => {
                self.open_text_archive_container(txt_arc, 0);
            }
            (Err(err), Err(_)) => {
                tracing::warn!("Could not open archive {}: {err}", path.display());
                self.show_toast(format!("Cannot open archive: {err}"));
            }
        }
    }

    fn toggle_browser(&mut self) {
        match self.mode {
            AppMode::Viewer => {
                if let Some(ref container) = self.container {
                    match container.kind() {
                        ContainerKind::Folder => {
                            let cur_path = container
                                .entries()
                                .get(self.current_index)
                                .map(|e| e.path.clone());
                            let dir = container.root_path().to_path_buf();
                            self.browser.navigate_to(dir, cur_path.as_deref());
                        }
                        ContainerKind::Archive => {
                            let archive_path = container.root_path().to_path_buf();
                            if let Some(parent) = archive_path.parent() {
                                self.browser
                                    .navigate_to(parent.to_path_buf(), Some(&archive_path));
                            }
                        }
                    }
                }
                self.mode = AppMode::Browser;
                self.is_dragging = false;
                self.last_drag_pos = None;
                self.update_window_title();
                self.request_redraw();
            }
            AppMode::TextViewer => {
                self.record_current_auto_bookmark();
                if let Some(ref container) = self.text_viewer.container {
                    match container.kind() {
                        ContainerKind::Folder => {
                            let cur_path = container
                                .entries()
                                .get(self.text_viewer.current_index)
                                .map(|e| e.path.clone());
                            let dir = container.root_path().to_path_buf();
                            self.browser.navigate_to(dir, cur_path.as_deref());
                        }
                        ContainerKind::Archive => {
                            let archive_path = container.root_path().to_path_buf();
                            if let Some(parent) = archive_path.parent() {
                                self.browser
                                    .navigate_to(parent.to_path_buf(), Some(&archive_path));
                            }
                        }
                    }
                }
                self.mode = AppMode::Browser;
                self.update_window_title();
                self.request_redraw();
            }
            AppMode::PdfViewer => {
                self.record_current_auto_bookmark();
                self.sync_native_pdf_visibility(None);
                if let Some(ref info) = self.pdf_viewer.doc_info
                    && let Some(parent) = info.path.parent()
                {
                    self.browser
                        .navigate_to(parent.to_path_buf(), Some(&info.path));
                } else if let Some(ref prompt) = self.pdf_viewer.locked_prompt
                    && let Some(parent) = prompt.path.parent()
                {
                    self.browser
                        .navigate_to(parent.to_path_buf(), Some(&prompt.path));
                }
                self.mode = AppMode::Browser;
                self.update_window_title();
                self.request_redraw();
            }
            AppMode::Browser => {
                if self.last_viewer_kind == LastViewerKind::Pdf && self.pdf_viewer.has_document() {
                    self.mode = AppMode::PdfViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.last_viewer_kind == LastViewerKind::Text
                    && self.text_viewer.has_document()
                {
                    self.mode = AppMode::TextViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.container.is_some() {
                    self.mode = AppMode::Viewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.text_viewer.has_document() {
                    self.mode = AppMode::TextViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.pdf_viewer.has_document() {
                    self.mode = AppMode::PdfViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if let Some(act) = self.browser.activate_selected() {
                    match act {
                        BrowserAction::OpenImage(img_path) => self.open_image_file(img_path),
                        BrowserAction::OpenText(txt_path) => self.open_text_file(txt_path),
                        BrowserAction::OpenPdf(pdf_path) => self.open_pdf_file(pdf_path, None),
                        BrowserAction::OpenArchive(arc_path) => self.open_archive_file(arc_path),
                        _ => {}
                    }
                }
            }
        }
    }

    fn handle_image_list_key_event(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let active_container = if let Some(ref pending) = self.pending_archive_picker {
            Some(&pending.container)
        } else {
            match self.mode {
                AppMode::TextViewer => self.text_viewer.container.as_ref(),
                _ => self.container.as_ref(),
            }
        };
        let Some(container) = active_container else {
            self.image_list.close();
            self.pending_archive_picker = None;
            return;
        };
        let entries = container.entries();

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.image_list.close();
                self.pending_archive_picker = None;
                self.request_redraw();
            }
            Key::Named(NamedKey::Enter) => {
                let target = self.image_list.selected_index;
                self.image_list.close();
                if let Some(pending) = self.pending_archive_picker.take() {
                    let clamped = target.min(pending.container.len().saturating_sub(1));
                    if pending.is_text {
                        let enc = self.config.text_viewer.encoding;
                        self.text_viewer.counterpart_image_count = pending.counterpart_count;
                        self.text_viewer.set_container(
                            pending.container,
                            clamped,
                            TextPosition::default(),
                            enc,
                        );
                        self.mode = AppMode::TextViewer;
                        self.last_viewer_kind = LastViewerKind::Text;
                        self.update_window_title();
                    } else {
                        self.mode = AppMode::Viewer;
                        self.last_viewer_kind = LastViewerKind::Image;
                        self.image_counterpart_text_count = pending.counterpart_count;
                        self.set_container(pending.container, clamped, false);
                    }
                } else if self.mode == AppMode::TextViewer {
                    let enc = self.config.text_viewer.encoding;
                    if self.text_viewer.go_to_chapter(target, TextPosition::default(), enc) {
                        self.record_current_auto_bookmark();
                        self.update_window_title();
                    }
                } else {
                    self.navigate_to(target);
                }
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.image_list.move_selection(entries, 1);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.image_list.move_selection(entries, -1);
                self.request_redraw();
            }
            Key::Named(NamedKey::PageDown) => {
                self.image_list.move_selection(entries, 12);
                self.request_redraw();
            }
            Key::Named(NamedKey::PageUp) => {
                self.image_list.move_selection(entries, -12);
                self.request_redraw();
            }
            Key::Named(NamedKey::Home) if !self.image_list.filter_focused => {
                self.image_list.select_edge(entries, false);
                self.request_redraw();
            }
            Key::Named(NamedKey::End) if !self.image_list.filter_focused => {
                self.image_list.select_edge(entries, true);
                self.request_redraw();
            }
            _ => {}
        }
    }

    fn handle_text_viewer_key_event(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        if event.state != ElementState::Pressed {
            return;
        }
        let cmd = self.modifiers.super_key();
        let shift = self.modifiers.shift_key();

        if let Key::Character(ref s) = event.logical_key {
            match s.to_ascii_lowercase().as_str() {
                "q" | "w" if cmd => {
                    self.persist_state_on_exit();
                    event_loop.exit();
                    return;
                }
                "o" if cmd => {
                    if let Some(path) = hv_platform_macos::open_image_dialog() {
                        self.open_path(path);
                    }
                    return;
                }
                "=" | "+" if cmd => {
                    self.config.text_viewer.font_size =
                        (self.config.text_viewer.font_size + 1.0).clamp(12.0, 36.0);
                    let _ = self.config.save();
                    self.show_toast(format!(
                        "글자 크기: {:.0} pt",
                        self.config.text_viewer.font_size
                    ));
                    return;
                }
                "-" if cmd => {
                    self.config.text_viewer.font_size =
                        (self.config.text_viewer.font_size - 1.0).clamp(12.0, 36.0);
                    let _ = self.config.save();
                    self.show_toast(format!(
                        "글자 크기: {:.0} pt",
                        self.config.text_viewer.font_size
                    ));
                    return;
                }
                "f" if !cmd => {
                    self.toggle_browser();
                    return;
                }
                "v" if !cmd => {
                    self.switch_mixed_archive_mode();
                    return;
                }
                "t" if !cmd => {
                    self.text_viewer.show_settings = !self.text_viewer.show_settings;
                    self.request_redraw();
                    return;
                }
                "m" if !cmd => {
                    self.config.text_viewer.reading_mode = match self.config.text_viewer.reading_mode
                    {
                        TextReadingMode::Paged => TextReadingMode::ContinuousScroll,
                        TextReadingMode::ContinuousScroll => TextReadingMode::Paged,
                    };
                    let cur_pos = self.text_viewer.current_position();
                    self.text_viewer.seek_to_position(cur_pos);
                    let _ = self.config.save();
                    self.show_toast(format!(
                        "읽기 방식: {}",
                        self.config.text_viewer.reading_mode.label_ko()
                    ));
                    return;
                }
                "h" if !cmd => {
                    self.text_viewer.ui_hidden = !self.text_viewer.ui_hidden;
                    self.request_redraw();
                    return;
                }
                "l" if !cmd => {
                    if self.text_viewer.has_document() {
                        if self.image_list.open {
                            self.image_list.close();
                        } else {
                            self.image_list.open_at(self.text_viewer.current_index);
                        }
                        self.request_redraw();
                    }
                    return;
                }
                "b" if !cmd => {
                    if let Some(bm) = self.current_bookmark_entry() {
                        let msg = format!(
                            "북마크 저장: {} [{}/{}] ({:.1}%)",
                            bm.entry_name,
                            bm.page_index + 1,
                            bm.total_pages,
                            self.text_viewer.progress_percent()
                        );
                        self.bookmarks.add_manual_bookmark(bm);
                        let _ = self.bookmarks.save();
                        self.show_toast(msg);
                    }
                    return;
                }
                "]" if !cmd => {
                    let enc = self.config.text_viewer.encoding;
                    if self.text_viewer.next_chapter(enc) {
                        self.record_current_auto_bookmark();
                        self.update_window_title();
                        self.request_redraw();
                    } else {
                        self.show_toast("마지막 회차입니다");
                    }
                    return;
                }
                "[" if !cmd => {
                    let enc = self.config.text_viewer.encoding;
                    if self.text_viewer.prev_chapter(enc) {
                        self.record_current_auto_bookmark();
                        self.update_window_title();
                        self.request_redraw();
                    } else {
                        self.show_toast("첫 번째 회차입니다");
                    }
                    return;
                }
                _ => {}
            }
        }

        match &event.logical_key {
            Key::Named(NamedKey::F3) => {
                self.bookmarks_panel.open = !self.bookmarks_panel.open;
                self.request_redraw();
            }
            Key::Named(NamedKey::Escape) => {
                if self.text_viewer.show_settings {
                    self.text_viewer.show_settings = false;
                    self.request_redraw();
                } else {
                    self.toggle_browser();
                }
            }
            Key::Named(NamedKey::Enter) => {
                self.text_viewer.ui_hidden = !self.text_viewer.ui_hidden;
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowRight) if shift => {
                let enc = self.config.text_viewer.encoding;
                if self.text_viewer.next_chapter(enc) {
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowLeft) if shift => {
                let enc = self.config.text_viewer.encoding;
                if self.text_viewer.prev_chapter(enc) {
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::Space | NamedKey::ArrowRight | NamedKey::PageDown) => {
                if self.text_viewer.page_forward(&self.config.text_viewer) {
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowLeft | NamedKey::PageUp | NamedKey::Backspace) => {
                if self.text_viewer.page_backward(&self.config.text_viewer) {
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                if self.config.text_viewer.reading_mode == TextReadingMode::ContinuousScroll {
                    let _ = self
                        .text_viewer
                        .scroll_by_pixels(90.0, &self.config.text_viewer);
                    self.request_redraw();
                } else if self.text_viewer.page_forward(&self.config.text_viewer) {
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::ArrowUp) => {
                if self.config.text_viewer.reading_mode == TextReadingMode::ContinuousScroll {
                    let _ = self
                        .text_viewer
                        .scroll_by_pixels(-90.0, &self.config.text_viewer);
                    self.request_redraw();
                } else if self.text_viewer.page_backward(&self.config.text_viewer) {
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::Home) => {
                self.text_viewer.seek_to_byte(0);
                self.record_current_auto_bookmark();
                self.update_window_title();
                self.request_redraw();
            }
            Key::Named(NamedKey::End) => {
                if let Some(total) = self.text_viewer.doc.as_ref().map(|d| d.total_bytes()) {
                    let near_end = total.saturating_sub(2048);
                    self.text_viewer.seek_to_byte(near_end);
                    self.record_current_auto_bookmark();
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn handle_browser_key_event(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        if event.state != ElementState::Pressed {
            return;
        }
        let cmd = self.modifiers.super_key();
        let shift = self.modifiers.shift_key();

        // Always allow Cmd shortcuts even while typing in the search filter
        if let Key::Character(ref s) = event.logical_key {
            match s.to_ascii_lowercase().as_str() {
                "q" | "w" if cmd => {
                    self.persist_state_on_exit();
                    event_loop.exit();
                    return;
                }
                "o" if cmd => {
                    if let Some(path) = hv_platform_macos::open_image_dialog() {
                        self.open_path(path);
                    }
                    return;
                }
                "r" if cmd && shift => {
                    self.browser.reveal_selected_in_finder();
                    return;
                }
                _ => {}
            }
        }

        // Let egui TextEdit consume typing when search box or rename dialog is active
        if self.browser.is_text_input_active() {
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                if self.browser.rename_dialog.is_some() {
                    self.browser.rename_dialog = None;
                } else {
                    self.browser.search_query.clear();
                }
                self.request_redraw();
            }
            return;
        }

        match &event.logical_key {
            Key::Named(NamedKey::F3) => {
                self.bookmarks_panel.open = !self.bookmarks_panel.open;
                self.request_redraw();
            }
            Key::Named(NamedKey::F2) => {
                self.browser.start_rename_selected();
                self.request_redraw();
            }
            Key::Named(NamedKey::Delete) => {
                if let Some(msg) = self.browser.trash_selected() {
                    self.show_toast(msg);
                }
            }
            Key::Named(NamedKey::Backspace) if cmd => {
                if let Some(msg) = self.browser.trash_selected() {
                    self.show_toast(msg);
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.browser.move_selection(1);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.browser.move_selection(-1);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                let step = self.browser.grid_columns.max(1) as isize;
                self.browser.move_selection(step);
                self.request_redraw();
            }
            Key::Named(NamedKey::ArrowUp) => {
                let step = self.browser.grid_columns.max(1) as isize;
                self.browser.move_selection(-step);
                self.request_redraw();
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                match self.browser.activate_selected() {
                    Some(BrowserAction::OpenImage(img_path)) => self.open_image_file(img_path),
                    Some(BrowserAction::OpenText(txt_path)) => self.open_text_file(txt_path),
                    Some(BrowserAction::OpenPdf(pdf_path)) => self.open_pdf_file(pdf_path, None),
                    Some(BrowserAction::OpenArchive(arc_path)) => self.open_archive_file(arc_path),
                    _ => {
                        self.update_window_title();
                        self.request_redraw();
                    }
                }
            }
            Key::Named(NamedKey::Backspace) => {
                self.browser.navigate_up();
                self.update_window_title();
                self.request_redraw();
            }
            Key::Named(NamedKey::Escape) => {
                if self.last_viewer_kind == LastViewerKind::Pdf && self.pdf_viewer.has_document() {
                    self.mode = AppMode::PdfViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.last_viewer_kind == LastViewerKind::Text
                    && self.text_viewer.has_document()
                {
                    self.mode = AppMode::TextViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.container.is_some() {
                    self.mode = AppMode::Viewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.text_viewer.has_document() {
                    self.mode = AppMode::TextViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else if self.pdf_viewer.has_document() {
                    self.mode = AppMode::PdfViewer;
                    self.update_window_title();
                    self.request_redraw();
                } else {
                    self.persist_state_on_exit();
                    event_loop.exit();
                }
            }
            Key::Character(s) if s.eq_ignore_ascii_case("f") && !cmd => {
                self.toggle_browser();
            }
            _ => {}
        }
    }

    fn handle_pdf_viewer_key_event(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        if event.state != ElementState::Pressed {
            return;
        }
        let cmd = self.modifiers.super_key();
        let shift = self.modifiers.shift_key();

        if let Key::Character(ref s) = event.logical_key {
            match s.to_ascii_lowercase().as_str() {
                "q" | "w" if cmd => {
                    self.persist_state_on_exit();
                    event_loop.exit();
                    return;
                }
                "o" if cmd => {
                    if let Some(path) = hv_platform_macos::open_image_dialog() {
                        self.open_path(path);
                    }
                    return;
                }
                "f" if cmd => {
                    self.pdf_viewer.open_search_bar();
                    if let Some(ref pdf) = self.native_pdf {
                        pdf.focus_host_view();
                    }
                    self.request_redraw();
                    return;
                }
                "g" if cmd && self.pdf_viewer.show_search => {
                    if shift {
                        self.handle_pdf_viewer_action(PdfViewerAction::PrevMatch, event_loop);
                    } else {
                        self.handle_pdf_viewer_action(PdfViewerAction::NextMatch, event_loop);
                    }
                    return;
                }
                "=" | "+" if cmd => {
                    self.handle_pdf_viewer_action(PdfViewerAction::ZoomIn, event_loop);
                    return;
                }
                "-" if cmd => {
                    self.handle_pdf_viewer_action(PdfViewerAction::ZoomOut, event_loop);
                    return;
                }
                "0" if cmd => {
                    self.handle_pdf_viewer_action(PdfViewerAction::ResetZoom, event_loop);
                    return;
                }
                "c" if cmd && !self.pdf_viewer.is_text_input_active() => {
                    self.handle_pdf_viewer_action(PdfViewerAction::CopySelection, event_loop);
                    return;
                }
                _ => {}
            }
        }

        // Let egui TextEdit consume typing while entering password, search query, or page number
        if self.pdf_viewer.is_text_input_active() {
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                if self.pdf_viewer.locked_prompt.is_some() {
                    self.handle_pdf_viewer_action(PdfViewerAction::CancelPassword, event_loop);
                } else if self.pdf_viewer.show_search {
                    self.pdf_viewer.show_search = false;
                    self.handle_pdf_viewer_action(PdfViewerAction::CancelSearch, event_loop);
                    self.handle_pdf_viewer_action(PdfViewerAction::FocusPdfView, event_loop);
                }
                self.request_redraw();
            }
            return;
        }

        if let Key::Character(ref s) = event.logical_key {
            match s.to_ascii_lowercase().as_str() {
                "f" if !cmd => {
                    self.toggle_browser();
                    return;
                }
                "b" if !cmd => {
                    self.handle_pdf_viewer_action(PdfViewerAction::AddBookmark, event_loop);
                    return;
                }
                "m" if !cmd => {
                    self.handle_pdf_viewer_action(PdfViewerAction::ToggleDisplayMode, event_loop);
                    return;
                }
                "h" if !cmd => {
                    self.pdf_viewer.ui_hidden = !self.pdf_viewer.ui_hidden;
                    self.request_redraw();
                    return;
                }
                _ => {}
            }
        }

        match &event.logical_key {
            Key::Named(NamedKey::F3) => {
                self.bookmarks_panel.open = !self.bookmarks_panel.open;
                if self.bookmarks_panel.open {
                    self.sync_native_pdf_visibility(None);
                }
                self.request_redraw();
            }
            Key::Named(NamedKey::Escape) => {
                if self.pdf_viewer.show_search {
                    self.pdf_viewer.show_search = false;
                    self.handle_pdf_viewer_action(PdfViewerAction::CancelSearch, event_loop);
                    self.handle_pdf_viewer_action(PdfViewerAction::FocusPdfView, event_loop);
                    self.request_redraw();
                } else {
                    self.toggle_browser();
                }
            }
            Key::Named(NamedKey::ArrowRight | NamedKey::PageDown | NamedKey::Space) => {
                self.handle_pdf_viewer_action(PdfViewerAction::NextPage, event_loop);
            }
            Key::Named(NamedKey::ArrowLeft | NamedKey::PageUp | NamedKey::Backspace) => {
                self.handle_pdf_viewer_action(PdfViewerAction::PrevPage, event_loop);
            }
            Key::Named(NamedKey::Home) => {
                self.handle_pdf_viewer_action(PdfViewerAction::FirstPage, event_loop);
            }
            Key::Named(NamedKey::End) => {
                self.handle_pdf_viewer_action(PdfViewerAction::LastPage, event_loop);
            }
            _ => {}
        }
    }

    fn handle_pdf_viewer_action(
        &mut self,
        action: PdfViewerAction,
        _event_loop: &ActiveEventLoop,
    ) {
        match action {
            PdfViewerAction::OpenBrowser => self.toggle_browser(),
            PdfViewerAction::OpenFileDialog => {
                if let Some(path) = hv_platform_macos::open_image_dialog() {
                    self.open_path(path);
                }
            }
            PdfViewerAction::PrevPage => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.prev_page();
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                self.record_current_auto_bookmark_throttled();
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::NextPage => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.next_page();
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                self.record_current_auto_bookmark_throttled();
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::FirstPage => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.first_page();
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                self.record_current_auto_bookmark_throttled();
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::LastPage => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.last_page();
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                self.record_current_auto_bookmark_throttled();
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::GoToPage(idx) => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.go_to_page(idx);
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                self.record_current_auto_bookmark();
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::GoToDestination(dest) => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.go_to_destination(dest);
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                self.record_current_auto_bookmark();
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::ToggleDisplayMode => {
                self.config.pdf_viewer.display_mode = match self.config.pdf_viewer.display_mode {
                    PdfDisplayMode::ContinuousScroll => PdfDisplayMode::Paged,
                    PdfDisplayMode::Paged => PdfDisplayMode::ContinuousScroll,
                };
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.set_display_mode(self.config.pdf_viewer.display_mode);
                    self.pdf_viewer.sync_page(pdf.current_page_index());
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                let _ = self.config.save();
                self.show_toast(format!(
                    "PDF 표시 방식: {}",
                    self.config.pdf_viewer.display_mode.label_ko()
                ));
                self.request_redraw();
            }
            PdfViewerAction::SetFitMode(mode) => {
                self.config.pdf_viewer.fit_mode = mode;
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.set_fit_mode(mode, self.config.pdf_viewer.zoom_scale);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                let _ = self.config.save();
                self.show_toast(format!("PDF 확대: {}", mode.label_ko()));
            }
            action @ (PdfViewerAction::ZoomIn | PdfViewerAction::ZoomOut) => {
                let factor = if matches!(action, PdfViewerAction::ZoomIn) {
                    1.15
                } else {
                    1.0 / 1.15
                };
                if let Some(ref mut pdf) = self.native_pdf
                    && let Some(scale) = pdf.zoom_by(factor)
                {
                    self.config.pdf_viewer.fit_mode = PdfFitMode::CustomZoom;
                    self.config.pdf_viewer.zoom_scale = scale;
                    self.pdf_viewer.current_scale = scale;
                    let _ = self.config.save();
                    self.request_redraw();
                }
            }
            PdfViewerAction::ResetZoom => {
                self.config.pdf_viewer.fit_mode = PdfFitMode::FitPage;
                self.config.pdf_viewer.zoom_scale = 1.0;
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.set_fit_mode(PdfFitMode::FitPage, 1.0);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                }
                let _ = self.config.save();
                self.show_toast("PDF 확대: 페이지 맞춤");
            }
            PdfViewerAction::StartSearch(query) => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.start_async_search(&query);
                    self.pdf_viewer.search_snapshot = pdf.poll_search_snapshot();
                }
                self.request_redraw();
            }
            PdfViewerAction::CancelSearch => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.cancel_search();
                    self.pdf_viewer.search_snapshot = pdf.poll_search_snapshot();
                }
                self.request_redraw();
            }
            PdfViewerAction::NextMatch => {
                let total = self.pdf_viewer.search_snapshot.matches.len();
                if total > 0 {
                    let next = self
                        .pdf_viewer
                        .search_snapshot
                        .current_match
                        .map(|i| (i + 1) % total)
                        .unwrap_or(0);
                    self.handle_pdf_viewer_action(PdfViewerAction::SelectMatch(next), _event_loop);
                }
            }
            PdfViewerAction::PrevMatch => {
                let total = self.pdf_viewer.search_snapshot.matches.len();
                if total > 0 {
                    let prev = self
                        .pdf_viewer
                        .search_snapshot
                        .current_match
                        .map(|i| (i + total - 1) % total)
                        .unwrap_or(total - 1);
                    self.handle_pdf_viewer_action(PdfViewerAction::SelectMatch(prev), _event_loop);
                }
            }
            PdfViewerAction::SelectMatch(idx) => {
                if let Some(ref mut pdf) = self.native_pdf
                    && pdf.go_to_search_match(idx)
                {
                    self.pdf_viewer.search_snapshot = pdf.poll_search_snapshot();
                    let p = pdf.current_page_index();
                    self.pdf_viewer.sync_page(p);
                    self.pdf_viewer.current_scale = pdf.scale_factor();
                    self.update_window_title();
                }
                self.request_redraw();
            }
            PdfViewerAction::CopySelection => {
                let copied = self
                    .native_pdf
                    .as_ref()
                    .is_some_and(|pdf| pdf.copy_selection());
                if copied {
                    self.show_toast("선택한 텍스트를 복사했습니다");
                } else {
                    self.show_toast("이 PDF는 권한 설정으로 텍스트 복사가 제한되어 있습니다");
                }
            }
            PdfViewerAction::SubmitPassword(password) => {
                let res = match self.native_pdf.as_mut() {
                    Some(pdf) => pdf.unlock_with_password(&password),
                    None => Err("PDF 뷰어 초기화에 실패했습니다".to_string()),
                };
                match res {
                    Ok(info) => {
                        let dest = self.pending_pdf_restore_dest.take();
                        let has_xy = dest.is_some();
                        self.finish_opening_pdf(info, dest, has_xy);
                    }
                    Err(err_msg) => {
                        if let Some(ref mut prompt) = self.pdf_viewer.locked_prompt {
                            prompt.error_message = Some(err_msg);
                            prompt.request_focus = true;
                        }
                        self.request_redraw();
                    }
                }
            }
            PdfViewerAction::CancelPassword => {
                if let Some(ref mut pdf) = self.native_pdf {
                    pdf.cancel_locked_prompt();
                }
                self.pending_pdf_restore_dest = None;
                self.pdf_viewer.locked_prompt = None;
                self.mode = AppMode::Browser;
                self.update_window_title();
                self.request_redraw();
            }
            PdfViewerAction::AddBookmark => {
                if let Some(bm) = self.build_pdf_bookmark_entry() {
                    let msg = format!(
                        "PDF 북마크 저장: {} [p. {}/{}]",
                        bm.display_name,
                        bm.page_index + 1,
                        bm.total_pages
                    );
                    self.bookmarks.add_manual_bookmark(bm);
                    let _ = self.bookmarks.save();
                    self.show_toast(msg);
                }
            }
            PdfViewerAction::OpenBookmarks => {
                self.bookmarks_panel.open = true;
                self.sync_native_pdf_visibility(None);
                self.request_redraw();
            }
            PdfViewerAction::CycleCjkFont => {
                let next = self.config.cjk_font_preference.next();
                self.apply_cjk_font_preference(next);
            }
            PdfViewerAction::FocusHostView => {
                if let Some(ref pdf) = self.native_pdf {
                    pdf.focus_host_view();
                }
            }
            PdfViewerAction::FocusPdfView => {
                if let Some(ref pdf) = self.native_pdf {
                    pdf.focus_pdf_view();
                }
            }
        }
    }

    fn set_container(
        &mut self,
        container: Arc<dyn ImageContainer>,
        start_index: usize,
        notify: bool,
    ) {
        // Auto-save reading position of the previous container before switching
        self.record_current_auto_bookmark();
        self.image_list.close();

        let name = container.display_name();
        let count = container.len();
        let kind_label = match container.kind() {
            ContainerKind::Folder => "Folder",
            ContainerKind::Archive => "Archive",
        };
        self.container = Some(container);
        self.current_index = start_index.min(count.saturating_sub(1));
        self.cache.reset_generation();
        if let Some(ref mut r) = self.renderer {
            r.clear_vram_textures();
        }
        self.active_decoded = None;
        self.secondary_decoded = None;
        self.active_error = None;
        self.webtoon_scroll_y = 0.0;
        self.load_current_image(true);
        if notify {
            self.show_toast(format!("{kind_label}: {name} ({count} images)"));
        }
    }

    fn load_current_image(&mut self, reset_view: bool) {
        let Some(ref container) = self.container else {
            self.update_window_title();
            return;
        };

        self.secondary_decoded = None;

        let container_dyn = Arc::clone(container);
        let lookup = self
            .cache
            .request_and_prefetch(&container_dyn, self.current_index);

        match lookup {
            CacheLookup::Hit(decoded) => {
                self.apply_active_decoded(decoded, reset_view);
            }
            CacheLookup::Loading => {
                self.active_decoded = None;
                self.active_error = None;
                self.update_window_title();
            }
            CacheLookup::Error(err) => {
                self.active_decoded = None;
                self.active_error = Some(err);
                self.update_window_title();
            }
        }
        self.request_redraw();
    }

    fn is_wide_image(&self, decoded: &DecodedImage) -> bool {
        let combined = self
            .view_state
            .transform
            .combined_matrix(decoded.orientation, self.view_state.auto_rotate_exif);
        let (w, h) = decoded.oriented_dimensions(combined);
        w > h
    }

    /// Returns true if two-page mode should attempt pairing `current_index` with `current_index + 1`.
    fn should_attempt_pair(&self) -> bool {
        if !self.view_state.layout_mode.is_double() {
            return false;
        }
        let Some(ref container) = self.container else {
            return false;
        };
        if self.current_index + 1 >= container.len() {
            return false;
        }
        if self.view_state.cover_single && self.current_index == 0 {
            return false;
        }
        if self.view_state.smart_wide_single
            && let Some(ref primary) = self.active_decoded
            && self.is_wide_image(primary)
        {
            return false;
        }
        true
    }

    /// Attempts to pair `current_index + 1` as the secondary page if decoded and not a wide spread.
    fn sync_secondary_page(&mut self, reset_view: bool) {
        if !self.should_attempt_pair() {
            self.secondary_decoded = None;
            return;
        }

        let sec_idx = self.current_index + 1;
        match self.cache.get(sec_idx) {
            CacheLookup::Hit(sec) => {
                if self.view_state.smart_wide_single && self.is_wide_image(&sec) {
                    self.secondary_decoded = None;
                    return;
                }
                let generation = self.cache.generation();
                let key = TextureKey {
                    generation,
                    index: sec_idx,
                };
                if let Some(ref mut renderer) = self.renderer {
                    let primary_key = TextureKey {
                        generation,
                        index: self.current_index,
                    };
                    let batch_res = if let Some(ref primary) = self.active_decoded {
                        renderer.prepare_display_batch(&[
                            (primary_key, primary.as_ref()),
                            (key, sec.as_ref()),
                        ])
                    } else {
                        renderer.prepare_display_batch(&[(key, sec.as_ref())])
                    };
                    if let Err(err) = batch_res {
                        self.secondary_decoded = None;
                        self.show_toast(format!("2P VRAM limit: {err}"));
                        return;
                    }
                }
                self.secondary_decoded = Some(sec);
                self.recompute_view_bounds(reset_view);
            }
            _ => {
                self.secondary_decoded = None;
            }
        }
    }

    fn recompute_view_bounds(&mut self, reset_view: bool) {
        let (dw, dh) = self.active_display_dims();
        let (vw, vh) = self.viewport_physical();
        if dw == 0 || dh == 0 {
            return;
        }
        if reset_view {
            self.view_state
                .on_image_changed(self.config.default_fit_mode, dw, dh, vw, vh);
        } else {
            self.view_state.clamp_pan(dw, dh, vw, vh);
        }
    }

    fn apply_active_decoded(&mut self, decoded: Arc<DecodedImage>, reset_view: bool) {
        let generation = self.cache.generation();
        let key = TextureKey {
            generation,
            index: self.current_index,
        };

        if reset_view {
            self.view_state.transform.reset();
        }
        self.active_error = None;
        self.active_decoded = Some(decoded);

        // If 2P mode can pair immediately, prepare BOTH pages in a single VRAM batch so a large
        // primary page is not uploaded at 1P size only to be shrunk right afterward for 2P.
        if self.should_attempt_pair()
            && matches!(self.cache.get(self.current_index + 1), CacheLookup::Hit(_))
        {
            self.sync_secondary_page(false);
        }
        if self.secondary_decoded.is_none()
            && let Some(ref primary) = self.active_decoded
            && let Some(ref mut renderer) = self.renderer
            && let Err(err) = renderer.prepare_display_batch(&[(key, primary.as_ref())])
        {
            self.active_error = Some(err.to_string());
            self.update_window_title();
            return;
        }

        self.reset_animation_for_active();
        self.recompute_view_bounds(reset_view);
        self.update_window_title();
        self.preupload_neighbors_to_vram();
    }

    fn reset_animation_for_active(&mut self) {
        self.anim_frame_index = 0;
        self.anim_playing = true;
        if let Some(ref dec) = self.active_decoded
            && dec.is_animated()
        {
            let key = TextureKey {
                generation: self.cache.generation(),
                index: self.current_index,
            };
            if let Some(ref mut r) = self.renderer {
                r.update_texture_pixels(key, dec.frame_rgba(0));
            }
            let delay = Duration::from_millis(dec.frame_delay_ms(0) as u64);
            self.anim_next_frame_at = Some(Instant::now() + delay);
        } else {
            self.anim_next_frame_at = None;
        }
    }

    fn step_animation_frame(&mut self, delta: isize, pause: bool) {
        let Some(ref dec) = self.active_decoded else {
            return;
        };
        if !dec.is_animated() {
            return;
        }
        let count = dec.frame_count() as isize;
        let next = (self.anim_frame_index as isize + delta).rem_euclid(count) as usize;
        self.anim_frame_index = next;

        let key = TextureKey {
            generation: self.cache.generation(),
            index: self.current_index,
        };
        if let Some(ref mut r) = self.renderer {
            r.update_texture_pixels(key, dec.frame_rgba(next));
        }

        if pause {
            self.anim_playing = false;
            self.anim_next_frame_at = None;
        } else if self.anim_playing {
            let delay = Duration::from_millis(dec.frame_delay_ms(next) as u64);
            self.anim_next_frame_at = Some(Instant::now() + delay);
        }
        self.request_redraw();
    }

    /// Uploads already-decoded neighbors (N+1, N+2, N+3, N-1) to Metal VRAM so next page flip is <1ms.
    fn preupload_neighbors_to_vram(&mut self) {
        if self.view_state.layout_mode.is_webtoon() {
            // Webtoon manages and protects up to 8 visible strip pages together in `build_webtoon_strip`.
            return;
        }
        let Some(ref folder) = self.container else {
            return;
        };
        let Some(ref mut renderer) = self.renderer else {
            return;
        };

        let generation = self.cache.generation();
        let mut protected = Vec::with_capacity(2);
        protected.push(TextureKey {
            generation,
            index: self.current_index,
        });
        if self.secondary_decoded.is_some() {
            protected.push(TextureKey {
                generation,
                index: self.current_index + 1,
            });
        }
        renderer.set_protected_textures(&protected);
        let total = folder.len();
        let mut neighbors = Vec::with_capacity(4);
        for d in 1..=3 {
            if self.current_index + d < total {
                neighbors.push(self.current_index + d);
            }
        }
        if self.current_index > 0 {
            neighbors.push(self.current_index - 1);
        }

        for idx in neighbors {
            let key = TextureKey {
                generation,
                index: idx,
            };
            if renderer.has_texture(key) {
                continue;
            }
            if let CacheLookup::Hit(img) = self.cache.get(idx) {
                let _ = renderer.try_ensure_texture_prefetch(key, &img);
            }
        }
    }

    fn active_display_dims(&self) -> (u32, u32) {
        let Some(ref dec) = self.active_decoded else {
            return (0, 0);
        };
        let combined = self
            .view_state
            .transform
            .combined_matrix(dec.orientation, self.view_state.auto_rotate_exif);
        let (pw, ph) = dec.oriented_dimensions(combined);

        if let Some(ref sec) = self.secondary_decoded {
            let sec_combined = self
                .view_state
                .transform
                .combined_matrix(sec.orientation, self.view_state.auto_rotate_exif);
            let (sw, sh) = sec.oriented_dimensions(sec_combined);
            let ref_h = (ph as f32).max(sh as f32).max(1.0);
            let p_virt_w = pw as f32 * (ref_h / (ph as f32).max(1.0));
            let s_virt_w = sw as f32 * (ref_h / (sh as f32).max(1.0));
            (
                (p_virt_w + s_virt_w).round().max(1.0) as u32,
                ref_h.round().max(1.0) as u32,
            )
        } else {
            (pw, ph)
        }
    }

    fn viewport_physical(&self) -> (u32, u32) {
        self.renderer
            .as_ref()
            .map(|r| r.viewport_size())
            .unwrap_or((1, 1))
    }

    fn update_window_title(&self) {
        let Some(ref window) = self.window else {
            return;
        };
        if self.mode == AppMode::Browser {
            let folder_name = self
                .browser
                .current_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| self.browser.current_dir.display().to_string());
            window.set_title(&format!("{folder_name} — KkulPix"));
            return;
        }
        if self.mode == AppMode::PdfViewer {
            if let Some(ref info) = self.pdf_viewer.doc_info {
                window.set_title(&format!(
                    "[{}/{}] {} — PDF — KkulPix",
                    self.pdf_viewer.current_page + 1,
                    info.page_count,
                    info.title
                ));
            } else if let Some(ref prompt) = self.pdf_viewer.locked_prompt {
                window.set_title(&format!("🔒 {} — PDF — KkulPix", prompt.display_name));
            } else {
                window.set_title("PDF Viewer — KkulPix");
            }
            return;
        }
        if self.mode == AppMode::TextViewer {
            if let Some(ref container) = self.text_viewer.container {
                let name = self.text_viewer.current_entry_name().unwrap_or("Text");
                let pct = self.text_viewer.progress_percent();
                let enc = self
                    .text_viewer
                    .active_encoding()
                    .map(|e| e.label())
                    .unwrap_or("UTF-8");
                if container.len() > 1 {
                    window.set_title(&format!(
                        "[{}/{}] {} ({:.1}%, {}) — KkulPix",
                        self.text_viewer.current_index + 1,
                        container.len(),
                        name,
                        pct,
                        enc
                    ));
                } else {
                    window.set_title(&format!("{name} ({pct:.1}%, {enc}) — KkulPix"));
                }
            } else {
                window.set_title("Text Viewer — KkulPix");
            }
            return;
        }
        let Some(ref folder) = self.container else {
            window.set_title("KkulPix");
            return;
        };
        let Some(entry) = folder.entries().get(self.current_index) else {
            window.set_title("KkulPix");
            return;
        };

        let sec_entry = if self.secondary_decoded.is_some() {
            folder.entries().get(self.current_index + 1)
        } else {
            None
        };

        let title = if let Some(ref dec) = self.active_decoded {
            let (dw, dh) = self.active_display_dims();
            let (vw, vh) = self.viewport_physical();
            let zoom_pct = self.view_state.effective_zoom(dw, dh, vw, vh) * 100.0;
            if let Some(sec) = sec_entry {
                let names = match self.view_state.layout_mode {
                    PageLayoutMode::DoubleRightToLeft => format!("{} | {}", sec.name, entry.name),
                    _ => format!("{} | {}", entry.name, sec.name),
                };
                format!(
                    "[{}-{}/{}] {} ({}, {:.0}%) — KkulPix",
                    self.current_index + 1,
                    self.current_index + 2,
                    folder.len(),
                    names,
                    self.view_state.layout_mode.label(),
                    zoom_pct
                )
            } else {
                format!(
                    "[{}/{}] {} ({}×{}, {:.0}%) — KkulPix",
                    self.current_index + 1,
                    folder.len(),
                    entry.name,
                    dec.width,
                    dec.height,
                    zoom_pct
                )
            }
        } else {
            format!(
                "[{}/{}] {} — KkulPix",
                self.current_index + 1,
                folder.len(),
                entry.name
            )
        };
        window.set_title(&title);
    }

    fn navigate_next(&mut self) {
        let step = if self.secondary_decoded.is_some() { 2 } else { 1 };
        self.navigate_delta(step);
    }

    fn navigate_prev(&mut self) {
        if !self.view_state.layout_mode.is_double() || self.current_index <= 1 {
            self.navigate_delta(-1);
            return;
        }

        let prev_1 = self.current_index - 1;
        let prev_2 = self.current_index - 2;

        // Keep cover (0) alone when cover_single is enabled
        if self.view_state.cover_single && prev_2 == 0 {
            self.navigate_to(prev_1);
            return;
        }

        // If N-1 or N-2 is already cached and is a wide landscape spread, step back by 1
        if self.view_state.smart_wide_single {
            if let CacheLookup::Hit(img) = self.cache.get(prev_1)
                && self.is_wide_image(&img)
            {
                self.navigate_to(prev_1);
                return;
            }
            if let CacheLookup::Hit(img) = self.cache.get(prev_2)
                && self.is_wide_image(&img)
            {
                self.navigate_to(prev_1);
                return;
            }
        }

        self.navigate_to(prev_2);
    }

    fn webtoon_column_width(&self) -> f32 {
        let (vw, _) = self.viewport_physical();
        let vw = vw.max(1) as f32;
        (vw * self.webtoon_width_ratio).clamp(240.0, vw * 2.0)
    }

    fn webtoon_page_metrics(&self, decoded: &DecodedImage) -> (f32, f32) {
        let combined = self
            .view_state
            .transform
            .combined_matrix(decoded.orientation, self.view_state.auto_rotate_exif);
        let (dw, dh) = decoded.oriented_dimensions(combined);
        let col_w = self.webtoon_column_width();
        let zoom = col_w / (dw.max(1) as f32);
        let rendered_h = (dh.max(1) as f32) * zoom;
        (zoom, rendered_h)
    }

    /// Scrolls the continuous vertical webtoon strip by `delta_y` physical pixels (>0 scrolls down).
    /// Automatically advances/rewinds `current_index` so only pages near the viewport stay in VRAM.
    fn scroll_webtoon(&mut self, delta_y: f32) {
        let Some(ref container) = self.container else {
            return;
        };
        let total = container.len();
        if total == 0 {
            return;
        }
        let (_, vh) = self.viewport_physical();
        let vh = vh.max(1) as f32;

        self.webtoon_scroll_y += delta_y;
        let start_idx = self.current_index;

        // Scroll forward across page boundaries
        while self.current_index + 1 < total {
            let cur_img = match self.cache.get(self.current_index) {
                CacheLookup::Hit(img) => img,
                _ => break,
            };
            let (_, cur_h) = self.webtoon_page_metrics(&cur_img);
            if self.webtoon_scroll_y >= cur_h {
                self.webtoon_scroll_y -= cur_h;
                self.current_index += 1;
            } else {
                break;
            }
        }

        // Scroll backward across page boundaries
        while self.webtoon_scroll_y < 0.0 && self.current_index > 0 {
            let prev_idx = self.current_index - 1;
            match self.cache.get(prev_idx) {
                CacheLookup::Hit(prev_img) => {
                    let (_, prev_h) = self.webtoon_page_metrics(&prev_img);
                    self.current_index = prev_idx;
                    self.webtoon_scroll_y += prev_h;
                }
                _ => {
                    self.webtoon_scroll_y = 0.0;
                    break;
                }
            }
        }

        // Clamp top of first page
        if self.current_index == 0 && self.webtoon_scroll_y < 0.0 {
            self.webtoon_scroll_y = 0.0;
        }

        // Clamp bottom of last page
        if self.current_index + 1 == total
            && let CacheLookup::Hit(last_img) = self.cache.get(self.current_index)
        {
            let (_, last_h) = self.webtoon_page_metrics(&last_img);
            let max_scroll = (last_h - vh).max(0.0);
            if self.webtoon_scroll_y > max_scroll {
                self.webtoon_scroll_y = max_scroll;
            }
        }

        if self.current_index != start_idx {
            let container_dyn = Arc::clone(container);
            match self
                .cache
                .request_and_prefetch(&container_dyn, self.current_index)
            {
                CacheLookup::Hit(img) => {
                    self.active_decoded = Some(img);
                    self.active_error = None;
                }
                CacheLookup::Error(err) => {
                    self.active_error = Some(err);
                }
                CacheLookup::Loading => {}
            }
            self.preupload_neighbors_to_vram();
            self.update_window_title();
        }

        self.request_redraw();
    }

    /// Plans ALL visible Webtoon pages for the current frame first, protects their texture keys
    /// together, and uploads them within the 256 MiB Metal VRAM cap (auto-downscaling if needed)
    /// so no visible page is evicted mid-frame or silently dropped.
    fn build_webtoon_strip(&mut self) -> Option<ImageDrawLayout> {
        let container = self.container.as_ref()?.clone();
        let total = container.len();
        if total == 0 {
            return None;
        }
        let (_, vh) = self.viewport_physical();
        let vh_f = vh.max(1) as f32;
        let half_vh = vh_f * 0.5;
        let generation = self.cache.generation();

        // Phase 1: Plan the complete set of visible pages for this frame BEFORE touching VRAM.
        let mut planned: Vec<(Arc<DecodedImage>, QuadSlot)> = Vec::with_capacity(8);

        // Walk upward from current_index - 1 while visible above anchor top
        let mut up_bottom = -self.webtoon_scroll_y;
        let mut up_idx = self.current_index;
        while up_bottom > 0.0 && up_idx > 0 && planned.len() < 8 {
            up_idx -= 1;
            let CacheLookup::Hit(img) = self.cache.get(up_idx) else {
                break;
            };
            let key = TextureKey {
                generation,
                index: up_idx,
            };
            let (zoom, rendered_h) = self.webtoon_page_metrics(&img);
            let top_y = up_bottom - rendered_h;
            let combined = self
                .view_state
                .transform
                .combined_matrix(img.orientation, self.view_state.auto_rotate_exif);
            planned.push((
                img,
                QuadSlot {
                    key,
                    combined_matrix: combined,
                    offset_x: 0.0,
                    offset_y: (top_y + rendered_h * 0.5) - half_vh,
                    zoom,
                },
            ));
            up_bottom = top_y;
        }

        // Walk downward from current_index while visible within viewport
        let mut cur_top = -self.webtoon_scroll_y;
        let mut down_idx = self.current_index;
        while cur_top < vh_f && down_idx < total && planned.len() < 8 {
            let CacheLookup::Hit(img) = self.cache.get(down_idx) else {
                break;
            };
            let key = TextureKey {
                generation,
                index: down_idx,
            };
            let (zoom, rendered_h) = self.webtoon_page_metrics(&img);
            let bottom_y = cur_top + rendered_h;
            if bottom_y > 0.0 {
                let combined = self
                    .view_state
                    .transform
                    .combined_matrix(img.orientation, self.view_state.auto_rotate_exif);
                planned.push((
                    img,
                    QuadSlot {
                        key,
                        combined_matrix: combined,
                        offset_x: 0.0,
                        offset_y: (cur_top + rendered_h * 0.5) - half_vh,
                        zoom,
                    },
                ));
            }
            cur_top = bottom_y;
            down_idx += 1;
        }

        if planned.is_empty() {
            return None;
        }

        // Phase 2: Protect and budget-rebalance ALL visible pages together (shrinking any oversized
        // already-resident 1P/2P textures FIRST before uploading missing strip pages).
        let mut quads: Vec<QuadSlot> = Vec::with_capacity(planned.len());
        let mut upload_err: Option<String> = None;

        if let Some(ref mut r) = self.renderer {
            let batch: Vec<(TextureKey, &DecodedImage)> = planned
                .iter()
                .map(|(img, quad)| (quad.key, img.as_ref()))
                .collect();
            match r.prepare_display_batch(&batch) {
                Ok(()) => {
                    quads.extend(planned.into_iter().map(|(_, quad)| quad));
                }
                Err(err) => {
                    upload_err = Some(err.to_string());
                }
            }
        }

        if let Some(err) = upload_err {
            self.active_error = Some(err);
        } else if self
            .active_error
            .as_deref()
            .is_some_and(|e| e.contains("VRAM budget"))
        {
            self.active_error = None;
        }

        if quads.is_empty() {
            None
        } else {
            Some(ImageDrawLayout::Strip(quads))
        }
    }

    fn set_layout_mode(&mut self, mode: PageLayoutMode) {
        if mode.is_double() {
            self.view_state.last_double_direction = mode;
        }
        self.view_state.layout_mode = mode;
        self.persist_view_preferences();
        if mode.is_webtoon() {
            self.secondary_decoded = None;
            self.webtoon_scroll_y = 0.0;
            self.preupload_neighbors_to_vram();
            self.update_window_title();
        } else if self.active_decoded.is_some() {
            self.sync_secondary_page(false);
            let (dw, dh) = self.active_display_dims();
            let (vw, vh) = self.viewport_physical();
            if !self.view_state.lock_zoom {
                let fit = self.view_state.fit_mode;
                self.view_state.set_fit_mode(fit, dw, dh, vw, vh);
            } else {
                self.view_state.clamp_pan(dw, dh, vw, vh);
            }
            self.update_window_title();
        }
        let msg = match mode {
            PageLayoutMode::Single => "Single Page View (1P)",
            PageLayoutMode::DoubleLeftToRight => "Two-Page View: Left → Right (7)",
            PageLayoutMode::DoubleRightToLeft => "Two-Page View: Right → Left / Manga (6)",
            PageLayoutMode::Webtoon => "Webtoon Continuous Scroll Mode (3)",
        };
        self.show_toast(msg);
    }

    fn navigate_to(&mut self, new_index: usize) {
        let Some(ref folder) = self.container else {
            return;
        };
        if folder.is_empty() {
            return;
        }
        let clamped = new_index.min(folder.len() - 1);
        if clamped == self.current_index {
            return;
        }
        self.current_index = clamped;
        self.webtoon_scroll_y = 0.0;
        self.load_current_image(true);
    }

    fn navigate_delta(&mut self, delta: isize) {
        let Some(ref folder) = self.container else {
            return;
        };
        if folder.is_empty() {
            return;
        }
        let max_idx = (folder.len() - 1) as isize;
        let next = (self.current_index as isize + delta).clamp(0, max_idx) as usize;
        if next != self.current_index {
            self.navigate_to(next);
        } else if delta > 0 {
            self.show_toast("Last image in folder (press ] for next folder)");
        } else if delta < 0 {
            self.show_toast("First image in folder (press [ for previous folder)");
        }
    }

    fn switch_adjacent_folder(&mut self, direction: ContainerDirection) {
        let Some(ref container) = self.container else {
            return;
        };
        let current_root = container.root_path().to_path_buf();
        let zip_enc = self.config.archive_filename_encoding;
        match find_adjacent_container_with_encoding(&current_root, direction, zip_enc) {
            Some(next_container) => {
                self.set_container(next_container, 0, true);
            }
            None => {
                let msg = match direction {
                    ContainerDirection::Next => "No next folder or archive",
                    ContainerDirection::Previous => "No previous folder or archive",
                };
                self.show_toast(msg);
            }
        }
    }

    fn handle_action(&mut self, action: AppAction, event_loop: &ActiveEventLoop) {
        let (dw, dh) = self.active_display_dims();
        let (vw, vh) = self.viewport_physical();

        match action {
            AppAction::NextImage => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.scroll_webtoon(vh as f32 * 0.8);
                } else {
                    self.navigate_next();
                }
            }
            AppAction::PrevImage => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.scroll_webtoon(-(vh as f32 * 0.8));
                } else {
                    self.navigate_prev();
                }
            }
            AppAction::ShiftPageForward => self.navigate_delta(1),
            AppAction::ShiftPageBackward => self.navigate_delta(-1),
            AppAction::JumpForward(n) => self.navigate_delta(n as isize),
            AppAction::JumpBackward(n) => self.navigate_delta(-(n as isize)),
            AppAction::FirstImage => self.navigate_to(0),
            AppAction::LastImage => {
                if let Some(ref f) = self.container
                    && !f.is_empty()
                {
                    self.navigate_to(f.len() - 1);
                }
            }
            AppAction::NextContainer => self.switch_adjacent_folder(ContainerDirection::Next),
            AppAction::PrevContainer => self.switch_adjacent_folder(ContainerDirection::Previous),

            AppAction::SetLayoutMode(mode) => self.set_layout_mode(mode),
            AppAction::ToggleDoublePage => {
                let target = if self.view_state.layout_mode.is_double() {
                    PageLayoutMode::Single
                } else {
                    self.view_state.last_double_direction
                };
                self.set_layout_mode(target);
            }
            AppAction::ToggleCoverSingle => {
                self.view_state.cover_single = !self.view_state.cover_single;
                self.persist_view_preferences();
                self.sync_secondary_page(false);
                self.update_window_title();
                let msg = if self.view_state.cover_single {
                    "Cover Page Alone: ON"
                } else {
                    "Cover Page Alone: OFF"
                };
                self.show_toast(msg);
            }

            AppAction::SetFitMode(mode) => {
                self.view_state.set_fit_mode(mode, dw, dh, vw, vh);
                self.update_window_title();
                self.show_toast(format!("View: {}", mode.label()));
            }
            AppAction::ToggleLockZoom => {
                self.view_state.lock_zoom = !self.view_state.lock_zoom;
                let msg = if self.view_state.lock_zoom {
                    "Zoom Locked (Cmd+K)"
                } else {
                    "Zoom Unlocked"
                };
                self.show_toast(msg);
            }
            AppAction::ZoomIn => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.webtoon_width_ratio = (self.webtoon_width_ratio * 1.12).clamp(0.25, 1.8);
                    self.request_redraw();
                } else {
                    let (cx, cy) = self
                        .cursor_physical
                        .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                    self.view_state
                        .zoom_at(self.config.zoom_step_factor, cx, cy, dw, dh, vw, vh);
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            AppAction::ZoomOut => {
                if self.view_state.layout_mode.is_webtoon() {
                    self.webtoon_width_ratio = (self.webtoon_width_ratio / 1.12).clamp(0.25, 1.8);
                    self.request_redraw();
                } else {
                    let (cx, cy) = self
                        .cursor_physical
                        .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                    self.view_state.zoom_at(
                        1.0 / self.config.zoom_step_factor,
                        cx,
                        cy,
                        dw,
                        dh,
                        vw,
                        vh,
                    );
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            AppAction::ResetView => {
                self.view_state.transform.reset();
                self.view_state
                    .set_fit_mode(self.config.default_fit_mode, dw, dh, vw, vh);
                self.update_window_title();
                self.request_redraw();
            }

            AppAction::RotateCW => {
                self.view_state.transform.rotate_cw();
                let (ndw, ndh) = self.active_display_dims();
                self.view_state.clamp_pan(ndw, ndh, vw, vh);
                self.update_window_title();
                self.show_toast("Rotated 90° CW");
            }
            AppAction::RotateCCW => {
                self.view_state.transform.rotate_ccw();
                let (ndw, ndh) = self.active_display_dims();
                self.view_state.clamp_pan(ndw, ndh, vw, vh);
                self.update_window_title();
                self.show_toast("Rotated 90° CCW");
            }
            AppAction::FlipHorizontal => {
                self.view_state.transform.flip_horizontal();
                self.show_toast("Flipped Horizontally");
            }
            AppAction::FlipVertical => {
                self.view_state.transform.flip_vertical();
                self.show_toast("Flipped Vertically");
            }
            AppAction::ToggleInvertColors => {
                self.view_state.transform.invert_colors = !self.view_state.transform.invert_colors;
                let msg = if self.view_state.transform.invert_colors {
                    "Colors Inverted"
                } else {
                    "Normal Colors"
                };
                self.show_toast(msg);
            }
            AppAction::CycleFilterMode => {
                self.view_state.filter_mode = self.view_state.filter_mode.next();
                self.show_toast(format!("Filter: {}", self.view_state.filter_mode.label()));
            }
            AppAction::ToggleAutoRotateExif => {
                self.view_state.auto_rotate_exif = !self.view_state.auto_rotate_exif;
                let (ndw, ndh) = self.active_display_dims();
                self.view_state.clamp_pan(ndw, ndh, vw, vh);
                let msg = if self.view_state.auto_rotate_exif {
                    "EXIF Auto-Rotate: ON"
                } else {
                    "EXIF Auto-Rotate: OFF"
                };
                self.show_toast(msg);
            }
            AppAction::ToggleColorManagement => {
                self.view_state.use_monitor_icc = !self.view_state.use_monitor_icc;
                self.persist_view_preferences();
                self.sync_monitor_color_profile(true);
                let msg = if self.view_state.use_monitor_icc {
                    match self.monitor_profile.as_ref() {
                        Some(p) => format!("Color Management (ICC): ON ({})", p.name),
                        None => "Color Management (ICC): ON".to_string(),
                    }
                } else {
                    "Color Management (ICC): OFF (Raw)".to_string()
                };
                self.show_toast(msg);
            }

            AppAction::ToggleAnimPlayPause => {
                if let Some(ref dec) = self.active_decoded
                    && dec.is_animated()
                {
                    self.anim_playing = !self.anim_playing;
                    if self.anim_playing {
                        let delay =
                            Duration::from_millis(dec.frame_delay_ms(self.anim_frame_index) as u64);
                        self.anim_next_frame_at = Some(Instant::now() + delay);
                        self.show_toast("Animation: Playing");
                    } else {
                        self.anim_next_frame_at = None;
                        self.show_toast(format!(
                            "Animation: Paused ({}/{})",
                            self.anim_frame_index + 1,
                            dec.frame_count()
                        ));
                    }
                }
            }
            AppAction::AnimNextFrame => self.step_animation_frame(1, true),
            AppAction::AnimPrevFrame => self.step_animation_frame(-1, true),

            AppAction::ToggleUiHidden => {
                self.view_state.ui_hidden = !self.view_state.ui_hidden;
                self.request_redraw();
            }
            AppAction::EnterKeyPressed => {
                let is_archive = self
                    .container
                    .as_ref()
                    .is_some_and(|c| c.kind() == ContainerKind::Archive);
                if is_archive {
                    if self.image_list.open {
                        self.image_list.close();
                    } else {
                        self.image_list.open_at(self.current_index);
                    }
                } else {
                    self.view_state.ui_hidden = !self.view_state.ui_hidden;
                }
                self.request_redraw();
            }
            AppAction::ToggleImageList => {
                if self.container.is_some() {
                    if self.image_list.open {
                        self.image_list.close();
                    } else {
                        self.image_list.open_at(self.current_index);
                    }
                    self.request_redraw();
                }
            }
            AppAction::AddBookmark => {
                if let Some(bm) = self.current_bookmark_entry() {
                    let msg = format!(
                        "Bookmarked: {} [{}/{}]",
                        bm.display_name,
                        bm.page_index + 1,
                        bm.total_pages
                    );
                    self.bookmarks.add_manual_bookmark(bm);
                    let _ = self.bookmarks.save();
                    self.show_toast(msg);
                }
            }
            AppAction::ToggleBookmarksPanel => {
                self.bookmarks_panel.open = !self.bookmarks_panel.open;
                self.request_redraw();
            }
            AppAction::ToggleFullscreen => {
                if let Some(ref w) = self.window {
                    if w.fullscreen().is_some() {
                        w.set_fullscreen(None);
                    } else {
                        w.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    }
                }
            }
            AppAction::ToggleExifOverlay => {
                self.view_state.show_exif_overlay = !self.view_state.show_exif_overlay;
                self.request_redraw();
            }
            AppAction::ToggleBrowser => {
                self.toggle_browser();
            }
            AppAction::SwitchMixedArchiveMode => {
                self.switch_mixed_archive_mode();
            }
            AppAction::CycleArchiveFilenameEncoding => {
                let next = self.config.archive_filename_encoding.next();
                self.apply_archive_filename_encoding(next);
            }

            AppAction::OpenFileDialog => {
                if let Some(path) = hv_platform_macos::open_image_dialog() {
                    self.open_path(path);
                }
            }
            AppAction::RevealInFinder => {
                if let Some(ref container) = self.container {
                    match container.kind() {
                        ContainerKind::Archive => {
                            hv_platform_macos::reveal_in_finder(container.root_path());
                        }
                        ContainerKind::Folder => {
                            if let Some(entry) = container.entries().get(self.current_index) {
                                hv_platform_macos::reveal_in_finder(&entry.path);
                            }
                        }
                    }
                }
            }
            AppAction::MoveToTrash => {
                let is_archive = self
                    .container
                    .as_ref()
                    .is_some_and(|c| c.kind() == ContainerKind::Archive);
                if is_archive {
                    self.show_toast("Cannot trash individual image inside an archive");
                    return;
                }

                let target = self
                    .container
                    .as_ref()
                    .and_then(|f| f.entries().get(self.current_index))
                    .map(|e| (e.path.clone(), e.name.clone()));

                if let Some((path, name)) = target {
                    match hv_platform_macos::move_to_trash(&path) {
                        Ok(()) => {
                            let root_dir = self
                                .container
                                .as_ref()
                                .map(|c| c.root_path().to_path_buf());
                            let next_idx = self.current_index;
                            if let Some(dir) = root_dir {
                                match FolderContainer::open_from_path(&dir) {
                                    Ok((refreshed, _)) => {
                                        let clamped =
                                            next_idx.min(refreshed.len().saturating_sub(1));
                                        self.set_container(Arc::new(refreshed), clamped, false);
                                    }
                                    Err(_) => {
                                        self.container = None;
                                        self.active_decoded = None;
                                        self.active_error = None;
                                        self.cache.reset_generation();
                                        if let Some(ref mut r) = self.renderer {
                                            r.clear_vram_textures();
                                        }
                                        self.update_window_title();
                                    }
                                }
                            }
                            self.show_toast(format!("Moved to Trash: {name}"));
                        }
                        Err(err) => {
                            self.show_toast(format!("Trash failed: {err}"));
                        }
                    }
                }
            }

            AppAction::CloseOrQuit | AppAction::Quit => {
                self.persist_state_on_exit();
                event_loop.exit();
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };

        let (vw, vh) = self.viewport_physical();
        let (dw, dh) = self.active_display_dims();
        let scale_factor = window.scale_factor() as f32;
        let effective_zoom = self.view_state.effective_zoom(dw, dh, vw, vh);

        let raw_input = {
            let Some(ref mut egui_state) = self.egui_state else {
                return;
            };
            egui_state.take_egui_input(&window)
        };

        let mut ui_action: Option<AppAction> = None;
        let mut browser_action: Option<BrowserAction> = None;
        let mut text_actions: Vec<TextViewerAction> = Vec::new();
        let mut pdf_actions: Vec<PdfViewerAction> = Vec::new();
        let mut pdf_canvas_rect: Option<egui::Rect> = None;
        let mut image_list_action: Option<ImageListAction> = None;
        let mut bookmark_action: Option<BookmarkPanelAction> = None;

        let egui_output = match self.mode {
            AppMode::Browser => {
                let prev_dir = self.browser.current_dir.clone();
                let has_active_viewer = self.container.is_some()
                    || self.text_viewer.has_document()
                    || self.pdf_viewer.has_document();
                let toast_ref = self.toast.as_ref();
                let pending_picker = self.pending_archive_picker.as_ref();
                let out = self.egui_ctx.run_ui(raw_input, |ui| {
                    browser_action = self.browser.show(ui, has_active_viewer);
                    if let Some(pending) = pending_picker {
                        image_list_action = self.image_list.show(
                            ui.ctx(),
                            &pending.title,
                            pending.container.kind(),
                            pending.container.entries(),
                            0,
                        );
                    }
                    bookmark_action = self.bookmarks_panel.show(ui.ctx(), &self.bookmarks);

                    // Show toast notifications in File Manager mode too
                    if let Some(toast) = toast_ref
                        && Instant::now() < toast.expires_at
                    {
                        egui::Area::new(egui::Id::unique("browser_toast_overlay"))
                            .anchor(egui::Align2::CENTER_BOTTOM, egui::Vec2::new(0.0, -48.0))
                            .order(egui::Order::Tooltip)
                            .interactable(false)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(20, 22, 28, 240))
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgb(84, 90, 110),
                                    ))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::symmetric(14, 7))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(&toast.text)
                                                .color(egui::Color32::WHITE)
                                                .size(12.5),
                                        );
                                    });
                            });
                    }
                });
                if self.browser.current_dir != prev_dir {
                    self.update_window_title();
                }
                out
            }
            AppMode::TextViewer => {
                let toast_ref = self.toast.as_ref();
                let text_cfg = &mut self.config.text_viewer;
                let zip_enc = self.config.archive_filename_encoding;
                let cjk_pref = self.config.cjk_font_preference;
                let text_viewer = &mut self.text_viewer;
                let image_list = &mut self.image_list;
                let pending_picker = self.pending_archive_picker.as_ref();
                let bookmarks_panel = &mut self.bookmarks_panel;
                let bookmarks = &self.bookmarks;

                self.egui_ctx.run_ui(raw_input, |ui| {
                    text_actions = text_viewer.show(ui, text_cfg, zip_enc, cjk_pref);
                    if let Some(pending) = pending_picker {
                        image_list_action = image_list.show(
                            ui.ctx(),
                            &pending.title,
                            pending.container.kind(),
                            pending.container.entries(),
                            0,
                        );
                    } else if let Some(ref tc) = text_viewer.container {
                        let cname = tc.display_name();
                        image_list_action = image_list.show(
                            ui.ctx(),
                            &cname,
                            tc.kind(),
                            tc.entries(),
                            text_viewer.current_index,
                        );
                    }
                    bookmark_action = bookmarks_panel.show(ui.ctx(), bookmarks);

                    if let Some(toast) = toast_ref
                        && Instant::now() < toast.expires_at
                    {
                        egui::Area::new(egui::Id::unique("text_toast_overlay"))
                            .anchor(egui::Align2::CENTER_BOTTOM, egui::Vec2::new(0.0, -56.0))
                            .order(egui::Order::Tooltip)
                            .interactable(false)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(20, 22, 28, 240))
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgb(84, 90, 110),
                                    ))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::symmetric(14, 7))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(&toast.text)
                                                .color(egui::Color32::WHITE)
                                                .size(12.5),
                                        );
                                    });
                            });
                    }
                })
            }
            AppMode::PdfViewer => {
                let toast_ref = self.toast.as_ref();
                let pdf_cfg = &mut self.config.pdf_viewer;
                let cjk_pref = self.config.cjk_font_preference;
                let pdf_viewer = &mut self.pdf_viewer;
                let bookmarks_panel = &mut self.bookmarks_panel;
                let bookmarks = &self.bookmarks;

                self.egui_ctx.run_ui(raw_input, |ui| {
                    let (canvas_r, acts) = pdf_viewer.show(ui, pdf_cfg, cjk_pref);
                    pdf_canvas_rect = canvas_r;
                    pdf_actions = acts;
                    bookmark_action = bookmarks_panel.show(ui.ctx(), bookmarks);

                    if let Some(toast) = toast_ref
                        && Instant::now() < toast.expires_at
                    {
                        egui::Area::new(egui::Id::unique("pdf_toast_overlay"))
                            .anchor(egui::Align2::CENTER_BOTTOM, egui::Vec2::new(0.0, -52.0))
                            .order(egui::Order::Tooltip)
                            .interactable(false)
                            .show(ui.ctx(), |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(20, 22, 28, 244))
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgb(84, 90, 110),
                                    ))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::symmetric(14, 7))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(&toast.text)
                                                .color(egui::Color32::WHITE)
                                                .size(12.5),
                                        );
                                    });
                            });
                    }
                })
            }
            AppMode::Viewer => {
                let entry = self
                    .container
                    .as_ref()
                    .and_then(|f| f.entries().get(self.current_index));
                let secondary_entry = if self.secondary_decoded.is_some() {
                    self.container
                        .as_ref()
                        .and_then(|f| f.entries().get(self.current_index + 1))
                } else {
                    None
                };
                let container_name = self.container.as_ref().map(|f| f.display_name());
                let container_kind = self
                    .container
                    .as_ref()
                    .map(|f| f.kind())
                    .unwrap_or(ContainerKind::Folder);
                let entries_slice = self
                    .container
                    .as_ref()
                    .map(|f| f.entries())
                    .unwrap_or(&[]);
                let total_images = entries_slice.len();
                let cursor_logical = self
                    .cursor_physical
                    .map(|(x, y)| (x / scale_factor, y / scale_factor));

                let overlay_info = OverlayContext {
                    container_name: container_name.as_deref(),
                    entry,
                    secondary_entry,
                    current_index: self.current_index,
                    total_images,
                    decoded: self.active_decoded.as_deref(),
                    anim_frame_index: self.anim_frame_index,
                    anim_playing: self.anim_playing,
                    load_error: self.active_error.as_deref(),
                    is_loading: self.container.is_some()
                        && self.active_decoded.is_none()
                        && self.active_error.is_none(),
                    view_state: &self.view_state,
                    monitor_profile_name: self.monitor_profile.as_ref().map(|p| p.name.as_str()),
                    effective_zoom,
                    cursor_logical,
                    viewport_logical: (vw as f32 / scale_factor, vh as f32 / scale_factor),
                    toast: self.toast.as_ref(),
                    cache_mb: self.cache.cached_bytes() as f32 / (1024.0 * 1024.0),
                    counterpart_text_count: self.image_counterpart_text_count,
                    is_archive: container_kind == ContainerKind::Archive,
                    archive_filename_encoding: self.config.archive_filename_encoding,
                };

                self.egui_ctx.run_ui(raw_input, |ui| {
                    ui_action = build_overlay_ui(ui, &overlay_info);
                    if let Some(ref pending) = self.pending_archive_picker {
                        image_list_action = self.image_list.show(
                            ui.ctx(),
                            &pending.title,
                            pending.container.kind(),
                            pending.container.entries(),
                            0,
                        );
                    } else if let Some(ref name) = container_name {
                        image_list_action = self.image_list.show(
                            ui.ctx(),
                            name,
                            container_kind,
                            entries_slice,
                            self.current_index,
                        );
                    }
                    bookmark_action = self.bookmarks_panel.show(ui.ctx(), &self.bookmarks);
                })
            }
        };

        if let Some(ref mut egui_state) = self.egui_state {
            egui_state.handle_platform_output(&window, egui_output.platform_output.clone());
        }

        // Sync embedded native macOS PDFView visibility & exact logical frame
        self.sync_native_pdf_visibility(pdf_canvas_rect);

        let draw_layout = if self.mode == AppMode::Viewer {
            if self.view_state.layout_mode.is_webtoon() {
                self.build_webtoon_strip()
            } else {
                self.active_decoded.as_ref().map(|dec| {
                    let generation = self.cache.generation();
                    let primary_slot = ImageSlot {
                        key: TextureKey {
                            generation,
                            index: self.current_index,
                        },
                        combined_matrix: self
                            .view_state
                            .transform
                            .combined_matrix(dec.orientation, self.view_state.auto_rotate_exif),
                    };

                    if let Some(ref sec) = self.secondary_decoded {
                        let secondary_slot = ImageSlot {
                            key: TextureKey {
                                generation,
                                index: self.current_index + 1,
                            },
                            combined_matrix: self
                                .view_state
                                .transform
                                .combined_matrix(sec.orientation, self.view_state.auto_rotate_exif),
                        };

                        let (left, right) = match self.view_state.layout_mode {
                            PageLayoutMode::DoubleRightToLeft => (secondary_slot, primary_slot),
                            _ => (primary_slot, secondary_slot),
                        };
                        ImageDrawLayout::Double {
                            left,
                            right,
                            gap_px: 0.0,
                        }
                    } else {
                        ImageDrawLayout::Single(primary_slot)
                    }
                })
            }
        } else {
            None
        };

        if let Some(ref mut renderer) = self.renderer {
            match renderer.render_frame(
                draw_layout.as_ref(),
                &self.view_state,
                self.config.background_rgb,
                &self.egui_ctx,
                egui_output,
                scale_factor,
            ) {
                FrameStatus::Presented | FrameStatus::Skipped => {}
                FrameStatus::NeedsReconfigure => {
                    let size = window.inner_size();
                    renderer.resize(size.width, size.height);
                    window.request_redraw();
                }
            }
        }

        if let Some(act) = ui_action {
            self.handle_action(act, event_loop);
        }
        for t_act in text_actions {
            match t_act {
                TextViewerAction::OpenBrowser => self.toggle_browser(),
                TextViewerAction::SwitchToImageViewer => self.switch_mixed_archive_mode(),
                TextViewerAction::OpenChapterList => {
                    if self.text_viewer.has_document() {
                        self.image_list.open_at(self.text_viewer.current_index);
                        self.request_redraw();
                    }
                }
                TextViewerAction::AddBookmark => {
                    if let Some(bm) = self.current_bookmark_entry() {
                        let msg = format!(
                            "북마크 저장: {} [{}/{}] ({:.1}%)",
                            bm.entry_name,
                            bm.page_index + 1,
                            bm.total_pages,
                            self.text_viewer.progress_percent()
                        );
                        self.bookmarks.add_manual_bookmark(bm);
                        let _ = self.bookmarks.save();
                        self.show_toast(msg);
                    }
                }
                TextViewerAction::ConfigChanged => {
                    if let Err(err) = self.config.save() {
                        tracing::warn!("Failed to save text viewer config: {err}");
                    }
                    self.update_window_title();
                    self.request_redraw();
                }
                TextViewerAction::ArchiveFilenameEncodingChanged(next_enc) => {
                    self.apply_archive_filename_encoding(next_enc);
                }
                TextViewerAction::CjkFontPreferenceChanged(pref) => {
                    self.apply_cjk_font_preference(pref);
                }
                TextViewerAction::PositionChanged => {
                    self.record_current_auto_bookmark_throttled();
                    self.update_window_title();
                    self.request_redraw();
                }
                TextViewerAction::Toast(msg) => self.show_toast(msg),
            }
        }
        for p_act in pdf_actions {
            self.handle_pdf_viewer_action(p_act, event_loop);
        }
        if let Some(b_act) = browser_action {
            match b_act {
                BrowserAction::OpenImage(path) => self.open_image_file(path),
                BrowserAction::OpenText(path) => self.open_text_file(path),
                BrowserAction::OpenPdf(path) => self.open_pdf_file(path, None),
                BrowserAction::OpenArchive(path) => self.open_archive_file(path),
                BrowserAction::CloseToViewer => self.toggle_browser(),
                BrowserAction::OpenNativeDialog => {
                    self.handle_action(AppAction::OpenFileDialog, event_loop);
                }
                BrowserAction::OpenBookmarks => {
                    self.bookmarks_panel.open = true;
                    self.request_redraw();
                }
                BrowserAction::Toast(msg) => self.show_toast(msg),
            }
        }
        if let Some(list_act) = image_list_action {
            match list_act {
                ImageListAction::JumpTo(idx) => {
                    self.image_list.close();
                    if let Some(pending) = self.pending_archive_picker.take() {
                        // User explicitly picked a chapter/image for an ambiguous/missing legacy bookmark:
                        // start at TextPosition::default() (NEVER apply old bookmark's offset!).
                        let clamped = idx.min(pending.container.len().saturating_sub(1));
                        if pending.is_text {
                            let enc = self.config.text_viewer.encoding;
                            self.text_viewer.counterpart_image_count = pending.counterpart_count;
                            self.text_viewer.set_container(
                                pending.container,
                                clamped,
                                TextPosition::default(),
                                enc,
                            );
                            self.mode = AppMode::TextViewer;
                            self.last_viewer_kind = LastViewerKind::Text;
                            self.update_window_title();
                            self.request_redraw();
                        } else {
                            self.mode = AppMode::Viewer;
                            self.last_viewer_kind = LastViewerKind::Image;
                            self.image_counterpart_text_count = pending.counterpart_count;
                            self.set_container(pending.container, clamped, false);
                            self.request_redraw();
                        }
                    } else if self.mode == AppMode::TextViewer {
                        let enc = self.config.text_viewer.encoding;
                        if self
                            .text_viewer
                            .go_to_chapter(idx, TextPosition::default(), enc)
                        {
                            self.record_current_auto_bookmark();
                            self.update_window_title();
                            self.request_redraw();
                        }
                    } else {
                        self.navigate_to(idx);
                    }
                }
                ImageListAction::Close => {
                    self.image_list.close();
                    self.pending_archive_picker = None;
                    self.request_redraw();
                }
            }
        }
        if let Some(bm_act) = bookmark_action {
            match bm_act {
                BookmarkPanelAction::Open(entry) => self.open_bookmark_entry(entry),
                BookmarkPanelAction::DeleteAuto(idx) => {
                    self.bookmarks.remove_last_position(idx);
                    let _ = self.bookmarks.save();
                    self.request_redraw();
                }
                BookmarkPanelAction::DeleteManual(idx) => {
                    self.bookmarks.remove_manual_bookmark(idx);
                    let _ = self.bookmarks.save();
                    self.request_redraw();
                }
                BookmarkPanelAction::Close => {
                    self.bookmarks_panel.open = false;
                    self.request_redraw();
                }
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for KkulPixApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let attrs = Window::default_attributes()
            .with_title("KkulPix")
            .with_theme(Some(Theme::Dark))
            .with_inner_size(LogicalSize::new(
                self.config.window_width,
                self.config.window_height,
            ));

        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create main window"),
        );

        let renderer = GpuRenderer::new(Arc::clone(&window))
            .expect("failed to initialize wgpu Metal renderer");

        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            Some(Theme::Dark),
            None,
        );

        let pdf_proxy = self.proxy.clone();
        let native_pdf = NativePdfController::new_attached(
            window.as_ref(),
            Arc::new(move || {
                let _ = pdf_proxy.send_event(UserEvent::PdfUpdate);
            }),
        );

        self.window = Some(window);
        self.renderer = Some(renderer);
        self.egui_state = Some(egui_state);
        self.native_pdf = native_pdf;
        self.sync_monitor_color_profile(false);

        if let Some(path) = self.initial_path.take() {
            self.open_path(path);
        } else {
            self.mode = AppMode::Browser;
            self.update_window_title();
            self.request_redraw();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::ImageDecoded(key) => {
                if key.generation != self.cache.generation() {
                    return;
                }
                if key.index == self.current_index {
                    match self.cache.get(key.index) {
                        CacheLookup::Hit(decoded) => {
                            self.apply_active_decoded(decoded, true);
                        }
                        CacheLookup::Error(err) => {
                            self.active_decoded = None;
                            self.secondary_decoded = None;
                            self.active_error = Some(err);
                            self.update_window_title();
                        }
                        CacheLookup::Loading => {}
                    }
                    self.request_redraw();
                } else if key.index == self.current_index + 1 && self.should_attempt_pair() {
                    // Partner page for two-page spread just finished decoding!
                    self.sync_secondary_page(false);
                    self.update_window_title();
                    self.request_redraw();
                } else {
                    // Background neighbor finished decoding: pre-upload into Metal VRAM now!
                    self.preupload_neighbors_to_vram();
                    if self.view_state.layout_mode.is_webtoon()
                        && key.index.abs_diff(self.current_index) <= 4
                    {
                        self.request_redraw();
                    }
                }
            }
            UserEvent::ThumbnailReady {
                generation,
                path,
                width,
                height,
                rgba,
            } => {
                self.browser
                    .on_thumbnail_ready(&self.egui_ctx, generation, path, width, height, rgba);
                if self.mode == AppMode::Browser {
                    self.request_redraw();
                }
            }
            UserEvent::PdfUpdate => {
                let mut page_changed = false;
                let mut title_dirty = false;
                if let Some(ref mut pdf) = self.native_pdf {
                    let prev_matches = self.pdf_viewer.search_snapshot.matches.len();
                    let snap = pdf.poll_search_snapshot();
                    let had_current = snap.current_match.is_some();
                    self.pdf_viewer.search_snapshot = snap;
                    if !self.pdf_viewer.search_snapshot.matches.is_empty() {
                        // A live search hit proves the document has searchable text (even if the
                        // bounded startup sample skipped the page containing text).
                        self.pdf_viewer.mark_searchable_text_confirmed();
                    }
                    // Auto-focus the first match as soon as async search finds one
                    if prev_matches == 0
                        && !had_current
                        && !self.pdf_viewer.search_snapshot.matches.is_empty()
                        && pdf.go_to_search_match(0)
                    {
                        self.pdf_viewer.search_snapshot = pdf.poll_search_snapshot();
                        let p = pdf.current_page_index();
                        self.pdf_viewer.sync_page(p);
                        self.pdf_viewer.current_scale = pdf.scale_factor();
                        title_dirty = true;
                    }
                    if pdf.take_page_changed_flag() {
                        pdf.sync_fit_for_current_page();
                        let p = pdf.current_page_index();
                        self.pdf_viewer.sync_page(p);
                        self.pdf_viewer.current_scale = pdf.scale_factor();
                        page_changed = true;
                        title_dirty = true;
                    }
                    if pdf.take_scale_changed_flag() {
                        self.pdf_viewer.current_scale = pdf.scale_factor();
                    }
                }
                if page_changed {
                    self.record_current_auto_bookmark_throttled();
                }
                if title_dirty {
                    self.update_window_title();
                }
                if self.mode == AppMode::PdfViewer {
                    self.request_redraw();
                }
            }
            UserEvent::OpenFile(path) => {
                if self.window.is_some() {
                    self.open_path(path);
                } else {
                    self.initial_path = Some(path);
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        // Let egui process the event first so overlay buttons work cleanly
        let egui_consumed = if let (Some(window), Some(egui_state)) =
            (self.window.as_ref(), self.egui_state.as_mut())
        {
            let response = egui_state.on_window_event(window, &event);
            if response.repaint {
                window.request_redraw();
            }
            response.consumed
        } else {
            false
        };

        match event {
            WindowEvent::CloseRequested => {
                self.persist_state_on_exit();
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(ref mut r) = self.renderer {
                    r.resize(new_size.width, new_size.height);
                }
                self.persist_window_size();
                let (dw, dh) = self.active_display_dims();
                let (vw, vh) = self.viewport_physical();
                self.view_state.clamp_pan(dw, dh, vw, vh);
                self.update_window_title();
                self.request_redraw();
            }
            WindowEvent::Moved(_) => {
                self.sync_monitor_color_profile(true);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let (Some(w), Some(r)) = (self.window.as_ref(), self.renderer.as_mut()) {
                    let sz = w.inner_size();
                    r.resize(sz.width, sz.height);
                }
                self.sync_monitor_color_profile(true);
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
            }
            WindowEvent::DroppedFile(path) => {
                self.open_path(path);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if self.bookmarks_panel.open {
                    if event.state == ElementState::Pressed
                        && matches!(
                            event.logical_key,
                            Key::Named(NamedKey::Escape | NamedKey::F3)
                        )
                    {
                        self.bookmarks_panel.open = false;
                        self.request_redraw();
                    }
                } else if self.image_list.open {
                    self.handle_image_list_key_event(&event);
                } else if self.mode == AppMode::Browser {
                    self.handle_browser_key_event(&event, event_loop);
                } else if self.mode == AppMode::TextViewer {
                    self.handle_text_viewer_key_event(&event, event_loop);
                } else if self.mode == AppMode::PdfViewer {
                    self.handle_pdf_viewer_key_event(&event, event_loop);
                } else if let Some(action) = map_key_event(&event, self.modifiers) {
                    self.handle_action(action, event_loop);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = (position.x as f32, position.y as f32);
                self.cursor_physical = Some(pos);

                if self.mode == AppMode::Viewer && self.is_dragging {
                    if let Some((lx, ly)) = self.last_drag_pos {
                        let dx = pos.0 - lx;
                        let dy = pos.1 - ly;
                        if self.view_state.layout_mode.is_webtoon() {
                            self.scroll_webtoon(-dy);
                        } else {
                            let (dw, dh) = self.active_display_dims();
                            let (vw, vh) = self.viewport_physical();
                            self.view_state.pan_by(dx, dy, dw, dh, vw, vh);
                        }
                    }
                    self.last_drag_pos = Some(pos);
                }
                self.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_physical = None;
                self.is_dragging = false;
                self.last_drag_pos = None;
                self.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if matches!(
                    self.mode,
                    AppMode::Browser | AppMode::TextViewer | AppMode::PdfViewer
                )
                    || self.image_list.open
                    || self.bookmarks_panel.open
                    || egui_consumed
                {
                    return;
                }
                match button {
                    MouseButton::Left => match state {
                        ElementState::Pressed => {
                            let now = Instant::now();
                            let is_double_click = self
                                .last_left_click
                                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(320));
                            self.last_left_click = Some(now);

                            if is_double_click && self.active_decoded.is_some() {
                                let target_mode = if self.view_state.fit_mode == FitMode::Original100
                                {
                                    FitMode::FitWindow
                                } else {
                                    FitMode::Original100
                                };
                                self.handle_action(AppAction::SetFitMode(target_mode), event_loop);
                                self.is_dragging = false;
                                self.last_drag_pos = None;
                            } else {
                                self.is_dragging = true;
                                self.last_drag_pos = self.cursor_physical;
                            }
                        }
                        ElementState::Released => {
                            self.is_dragging = false;
                            self.last_drag_pos = None;
                        }
                    },
                    MouseButton::Middle if state == ElementState::Pressed => {
                        self.handle_action(AppAction::ToggleFullscreen, event_loop);
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if matches!(self.mode, AppMode::Browser | AppMode::PdfViewer)
                    || self.image_list.open
                    || self.bookmarks_panel.open
                {
                    return;
                }
                if self.mode == AppMode::TextViewer {
                    if self.text_viewer.show_settings {
                        return;
                    }
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y * 54.0,
                        MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
                    };
                    if dy.abs() < 0.01 {
                        return;
                    }
                    if self.modifiers.super_key() || self.modifiers.control_key() {
                        let step = if dy > 0.0 { 1.0 } else { -1.0 };
                        self.config.text_viewer.font_size =
                            (self.config.text_viewer.font_size + step).clamp(12.0, 36.0);
                        let _ = self.config.save();
                        self.request_redraw();
                    } else if self.config.text_viewer.reading_mode
                        == TextReadingMode::ContinuousScroll
                    {
                        let _ = self
                            .text_viewer
                            .scroll_by_pixels(-dy, &self.config.text_viewer);
                        self.request_redraw();
                    } else {
                        self.wheel_accum += dy;
                        let threshold = 36.0;
                        if self.wheel_accum <= -threshold {
                            self.wheel_accum = 0.0;
                            if self.text_viewer.page_forward(&self.config.text_viewer) {
                                self.record_current_auto_bookmark();
                                self.update_window_title();
                                self.request_redraw();
                            }
                        } else if self.wheel_accum >= threshold {
                            self.wheel_accum = 0.0;
                            if self.text_viewer.page_backward(&self.config.text_viewer) {
                                self.record_current_auto_bookmark();
                                self.update_window_title();
                                self.request_redraw();
                            }
                        }
                    }
                    return;
                }
                if egui_consumed {
                    return;
                }
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 60.0,
                    MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
                };
                if dy.abs() < 0.01 {
                    return;
                }

                let should_zoom = self.modifiers.super_key()
                    || self.modifiers.control_key()
                    || (!self.view_state.layout_mode.is_webtoon()
                        && self.config.wheel_behavior == WheelBehavior::Zoom);

                if should_zoom {
                    if self.view_state.layout_mode.is_webtoon() {
                        let factor = (1.0 + dy * 0.003).clamp(0.7, 1.4);
                        self.webtoon_width_ratio =
                            (self.webtoon_width_ratio * factor).clamp(0.25, 1.8);
                        self.request_redraw();
                    } else {
                        let (dw, dh) = self.active_display_dims();
                        let (vw, vh) = self.viewport_physical();
                        let (cx, cy) = self
                            .cursor_physical
                            .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                        let factor = (1.0 + dy * 0.004).clamp(0.5, 2.0);
                        self.view_state.zoom_at(factor, cx, cy, dw, dh, vw, vh);
                        self.update_window_title();
                        self.request_redraw();
                    }
                } else if self.view_state.layout_mode.is_webtoon() {
                    let scale = self
                        .window
                        .as_ref()
                        .map(|w| w.scale_factor() as f32)
                        .unwrap_or(2.0);
                    self.scroll_webtoon(-dy * scale * 0.85);
                } else {
                    self.wheel_accum += dy;
                    let threshold = 36.0;
                    if self.wheel_accum <= -threshold {
                        self.wheel_accum = 0.0;
                        self.navigate_next();
                    } else if self.wheel_accum >= threshold {
                        self.wheel_accum = 0.0;
                        self.navigate_prev();
                    }
                }
            }
            WindowEvent::PinchGesture { delta, .. } => {
                if matches!(
                    self.mode,
                    AppMode::Browser | AppMode::TextViewer | AppMode::PdfViewer
                )
                    || self.image_list.open
                    || self.bookmarks_panel.open
                    || egui_consumed
                {
                    return;
                }
                let factor = (1.0 + delta as f32).clamp(0.5, 2.0);
                if self.view_state.layout_mode.is_webtoon() {
                    self.webtoon_width_ratio =
                        (self.webtoon_width_ratio * factor).clamp(0.25, 1.8);
                    self.request_redraw();
                } else {
                    let (dw, dh) = self.active_display_dims();
                    let (vw, vh) = self.viewport_physical();
                    let (cx, cy) = self
                        .cursor_physical
                        .unwrap_or((vw as f32 * 0.5, vh as f32 * 0.5));
                    self.view_state.zoom_at(factor, cx, cy, dw, dh, vw, vh);
                    self.update_window_title();
                    self.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw(event_loop);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();

        if self.mode == AppMode::PdfViewer
            && let Some(ref mut pdf) = self.native_pdf
            && pdf.scroll_fit_retry_at().is_some_and(|deadline| now >= deadline)
            && pdf.sync_fit_for_current_page()
        {
            self.pdf_viewer.sync_page(pdf.current_page_index());
            self.pdf_viewer.current_scale = pdf.scale_factor();
            self.record_current_auto_bookmark_throttled();
            self.update_window_title();
            self.request_redraw();
        }

        // Advance active animation frame when due
        if self.mode == AppMode::Viewer
            && self.anim_playing
            && let Some(next_at) = self.anim_next_frame_at
            && now >= next_at
        {
            self.step_animation_frame(1, false);
        }

        // Clear expired toast
        if let Some(ref toast) = self.toast
            && now >= toast.expires_at
        {
            self.toast = None;
            self.request_redraw();
        }

        let is_loading = self.mode == AppMode::Viewer
            && self.container.is_some()
            && self.active_decoded.is_none()
            && self.active_error.is_none();

        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Instant| {
            earliest = Some(match earliest {
                Some(prev) => prev.min(t),
                None => t,
            });
        };

        if let Some(ref toast) = self.toast {
            consider(toast.expires_at);
        }
        if is_loading {
            consider(now + Duration::from_millis(16));
        }
        if self.mode == AppMode::Viewer
            && self.anim_playing
            && let Some(next_at) = self.anim_next_frame_at
        {
            consider(next_at);
        }
        if self.mode == AppMode::PdfViewer
            && let Some(deadline) = self
                .native_pdf
                .as_ref()
                .and_then(NativePdfController::scroll_fit_retry_at)
        {
            consider(deadline);
        }

        match earliest {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.persist_state_on_exit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_archive_default_view_opens_text_for_cover_plus_novel_and_image_for_comic() {
        // 1 cover image (`표지.png`) + 1 novel (`소설.txt`) -> defaults to Text Viewer!
        assert!(choose_mixed_archive_prefers_text(1, 1));
        // 1 cover + 20 chapters -> Text Viewer
        assert!(choose_mixed_archive_prefers_text(1, 20));
        // 10 manga pages + 1 readme.txt -> Image Viewer (with V button to switch to text)
        assert!(!choose_mixed_archive_prefers_text(10, 1));
        // 0 texts -> Image Viewer
        assert!(!choose_mixed_archive_prefers_text(5, 0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zip_encoding_cycle_preserves_same_entry_and_replaced_archive_resets_stale_offset() {
        use std::time::{SystemTime, UNIX_EPOCH};

        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }

        fn build_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut cd = Vec::new();
            for &(name_raw, body) in entries {
                let offset = out.len() as u32;
                let c = crc32(body);
                let len = body.len() as u32;
                out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
                out.extend_from_slice(&20u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&c.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&(name_raw.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(name_raw);
                out.extend_from_slice(body);

                cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
                cd.extend_from_slice(&20u16.to_le_bytes());
                cd.extend_from_slice(&20u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&c.to_le_bytes());
                cd.extend_from_slice(&len.to_le_bytes());
                cd.extend_from_slice(&len.to_le_bytes());
                cd.extend_from_slice(&(name_raw.len() as u16).to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u32.to_le_bytes());
                cd.extend_from_slice(&offset.to_le_bytes());
                cd.extend_from_slice(name_raw);
            }
            let cd_off = out.len() as u32;
            let cd_sz = cd.len() as u32;
            out.extend_from_slice(&cd);
            out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&cd_sz.to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let zip_path = std::env::temp_dir().join(format!("kkulpix_app_zip_id_{nanos}.zip"));

        let ga_txt = hv_text::encode_for_test_cp949("가.txt");
        let ddom_txt = hv_text::encode_for_test_cp949("똠.txt");
        let ga_png = hv_text::encode_for_test_cp949("가.png");
        let ddom_png = hv_text::encode_for_test_cp949("똠.png");
        std::fs::write(
            &zip_path,
            build_zip(&[
                (&ga_txt, b"GA-NOVEL-BODY"),
                (&ddom_txt, b"DDOM-NOVEL-BODY"),
                (&ga_png, b"GA-IMAGE-BYTES"),
                (&ddom_png, b"DDOM-IMAGE-BYTES"),
            ]),
        )
        .unwrap();

        // Save bookmark & reading position while viewing `가.txt` & `가.png` under CP949
        let txt_cp949 = ArchiveContainer::open_texts_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp949,
        )
        .unwrap();
        let ga_idx = txt_cp949
            .entries()
            .iter()
            .position(|e| e.name == "가.txt")
            .unwrap();
        let saved_pos = TextPosition {
            byte_offset: 0,
            row_offset: 6,
            char_offset: 240,
        };
        let txt_bm = BookmarkEntry {
            container_path: zip_path.clone(),
            container_kind: ContainerKind::Archive,
            display_name: "novel.zip".to_string(),
            entry_name: txt_cp949.entries()[ga_idx].name.clone(),
            page_index: ga_idx,
            total_pages: txt_cp949.len(),
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 1000,
            is_text: true,
            text_byte_offset: saved_pos.byte_offset,
            text_row_offset: saved_pos.row_offset,
            text_char_offset: saved_pos.char_offset,
            entry_id: txt_cp949.stable_entry_id(ga_idx).map(str::to_owned),
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        };

        let img_cp949 = ArchiveContainer::open_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp949,
        )
        .unwrap();
        let ga_img_idx = img_cp949
            .entries()
            .iter()
            .position(|e| e.name == "가.png")
            .unwrap();
        let img_bm = BookmarkEntry {
            container_path: zip_path.clone(),
            container_kind: ContainerKind::Archive,
            display_name: "novel.zip".to_string(),
            entry_name: img_cp949.entries()[ga_img_idx].name.clone(),
            page_index: ga_img_idx,
            total_pages: img_cp949.len(),
            layout_mode: PageLayoutMode::Single,
            saved_at_unix: 1000,
            is_text: false,
            text_byte_offset: 0,
            text_row_offset: 0,
            text_char_offset: 0,
            entry_id: img_cp949.stable_entry_id(ga_img_idx).map(str::to_owned),
            is_pdf: false,
            has_pdf_dest: false,
            pdf_dest_x_tenth: 0,
            pdf_dest_y_tenth: 0,
        };

        // 1. Cycle Auto -> CP949 -> CP437 -> Auto: both live reopen AND bookmark restore stay on `가.txt` & `가.png`!
        let mut cur_txt_id = txt_bm.entry_id.clone();
        let mut cur_txt_name = Some(txt_bm.entry_name.clone());
        let mut cur_img_id = img_bm.entry_id.clone();
        let mut cur_img_name = Some(img_bm.entry_name.clone());

        for enc in [
            ArchiveFilenameEncoding::Auto,
            ArchiveFilenameEncoding::Cp949,
            ArchiveFilenameEncoding::Cp437,
            ArchiveFilenameEncoding::Auto,
        ] {
            let t = ArchiveContainer::open_texts_with_filename_encoding(&zip_path, enc).unwrap();
            let (reopen_idx, reopen_pos, reopen_matched) = resolve_reopened_entry_target(
                &t,
                cur_txt_id.as_deref(),
                cur_txt_name.as_deref(),
                saved_pos,
            );
            assert!(reopen_matched);
            assert_eq!(reopen_pos, saved_pos);
            assert_eq!(t.read_bytes(reopen_idx).unwrap().as_ref(), b"GA-NOVEL-BODY");
            cur_txt_id = t.stable_entry_id(reopen_idx).map(str::to_owned);
            cur_txt_name = Some(t.entries()[reopen_idx].name.clone());

            match resolve_bookmark_target(&t, &txt_bm) {
                BookmarkResolveOutcome::Matched {
                    index: bm_idx,
                    pos: bm_pos,
                    upgraded_entry_id,
                } => {
                    assert!(upgraded_entry_id.is_none());
                    assert_eq!(bm_pos, saved_pos);
                    assert_eq!(t.read_bytes(bm_idx).unwrap().as_ref(), b"GA-NOVEL-BODY");
                }
                other => panic!("expected Matched for text bookmark under {enc:?}, got {other:?}"),
            }

            let im = ArchiveContainer::open_with_filename_encoding(&zip_path, enc).unwrap();
            let (im_idx, _, im_matched) = resolve_reopened_entry_target(
                &im,
                cur_img_id.as_deref(),
                cur_img_name.as_deref(),
                TextPosition::default(),
            );
            assert!(im_matched);
            assert_eq!(im.read_bytes(im_idx).unwrap().as_ref(), b"GA-IMAGE-BYTES");
            cur_img_id = im.stable_entry_id(im_idx).map(str::to_owned);
            cur_img_name = Some(im.entries()[im_idx].name.clone());

            match resolve_bookmark_target(&im, &img_bm) {
                BookmarkResolveOutcome::Matched {
                    index: ibm_idx,
                    upgraded_entry_id,
                    ..
                } => {
                    assert!(upgraded_entry_id.is_none());
                    assert_eq!(im.read_bytes(ibm_idx).unwrap().as_ref(), b"GA-IMAGE-BYTES");
                }
                other => panic!("expected Matched for image bookmark under {enc:?}, got {other:?}"),
            }
        }

        // 1b. Legacy bookmarks WITHOUT `entry_id` (`가.txt` & `가.png` loaded from old TOML)
        // MUST resolve unambiguously to `GA-NOVEL-BODY` / `GA-IMAGE-BYTES` across Auto, CP949,
        // AND CP437, returning `upgraded_entry_id = Some(...)` so the store upgrades cleanly!
        let mut legacy_store = BookmarkStore::default();
        let legacy_txt_bm = BookmarkEntry {
            entry_id: None,
            ..txt_bm.clone()
        };
        let legacy_img_bm = BookmarkEntry {
            entry_id: None,
            ..img_bm.clone()
        };
        legacy_store.add_manual_bookmark(legacy_txt_bm.clone());
        legacy_store.add_manual_bookmark(legacy_img_bm.clone());

        for enc in [
            ArchiveFilenameEncoding::Auto,
            ArchiveFilenameEncoding::Cp949,
            ArchiveFilenameEncoding::Cp437,
        ] {
            let t = ArchiveContainer::open_texts_with_filename_encoding(&zip_path, enc).unwrap();
            match resolve_bookmark_target(&t, &legacy_txt_bm) {
                BookmarkResolveOutcome::Matched {
                    index,
                    pos,
                    upgraded_entry_id,
                } => {
                    assert_eq!(pos, saved_pos);
                    assert_eq!(t.read_bytes(index).unwrap().as_ref(), b"GA-NOVEL-BODY");
                    let upgraded = upgraded_entry_id.expect("legacy ZIP bookmark must report upgraded ID");
                    assert_eq!(Some(upgraded.as_str()), txt_bm.entry_id.as_deref());
                }
                other => panic!("legacy text bookmark failed under {enc:?}: {other:?}"),
            }

            let im = ArchiveContainer::open_with_filename_encoding(&zip_path, enc).unwrap();
            match resolve_bookmark_target(&im, &legacy_img_bm) {
                BookmarkResolveOutcome::Matched {
                    index,
                    upgraded_entry_id,
                    ..
                } => {
                    assert_eq!(im.read_bytes(index).unwrap().as_ref(), b"GA-IMAGE-BYTES");
                    let upgraded = upgraded_entry_id.expect("legacy image ZIP bookmark must report upgraded ID");
                    assert_eq!(Some(upgraded.as_str()), img_bm.entry_id.as_deref());
                }
                other => panic!("legacy image bookmark failed under {enc:?}: {other:?}"),
            }
        }

        // Verify upgrading legacy entry_id updates the store in place while keeping both entries
        assert!(legacy_store.upgrade_legacy_entry_id(
            &zip_path,
            true,
            "가.txt",
            txt_bm.entry_id.as_deref().unwrap()
        ));
        assert_eq!(legacy_store.bookmarks.len(), 2);
        assert!(legacy_store.bookmarks.iter().any(|b| b.is_text && b.entry_id == txt_bm.entry_id));
        assert!(legacy_store.bookmarks.iter().any(|b| !b.is_text && b.entry_id.is_none()));

        // 1c. Missing or ambiguous legacy ZIP bookmark MUST return `AmbiguousOrMissing` (never
        // jump to an arbitrary chapter or apply old offsets!)
        let missing_legacy_bm = BookmarkEntry {
            entry_name: "사라진회차.txt".to_string(),
            entry_id: None,
            ..txt_bm.clone()
        };
        let t_cp437 = ArchiveContainer::open_texts_with_filename_encoding(
            &zip_path,
            ArchiveFilenameEncoding::Cp437,
        )
        .unwrap();
        assert_eq!(
            resolve_bookmark_target(&t_cp437, &missing_legacy_bm),
            BookmarkResolveOutcome::AmbiguousOrMissing { candidate_count: 0 }
        );

        // Ambiguous case: two distinct ZIP entries (`가.txt` UTF-8 + `가.txt` CP949) both match `"가.txt"`
        let ambig_zip = std::env::temp_dir().join(format!("kkulpix_ambig_zip_{nanos}.zip"));
        std::fs::write(
            &ambig_zip,
            build_zip(&[
                ("가.txt".as_bytes(), b"UTF8-GA-BODY"),
                (&ga_txt, b"CP949-GA-BODY"),
            ]),
        )
        .unwrap();
        let ambig_arc = ArchiveContainer::open_texts_with_filename_encoding(
            &ambig_zip,
            ArchiveFilenameEncoding::Cp437,
        )
        .unwrap();
        let ambig_bm = BookmarkEntry {
            container_path: ambig_zip.clone(),
            entry_name: "가.txt".to_string(),
            entry_id: None,
            ..txt_bm.clone()
        };
        assert_eq!(
            resolve_bookmark_target(&ambig_arc, &ambig_bm),
            BookmarkResolveOutcome::AmbiguousOrMissing { candidate_count: 2 }
        );
        let _ = std::fs::remove_file(&ambig_zip);

        // 2. Replace the ZIP on disk with a DIFFERENT archive -> saved paragraph offset MUST NOT apply to another chapter!
        std::fs::write(
            &zip_path,
            build_zip(&[
                (b"different_novel_1.txt", b"OTHER-NOVEL-1"),
                (b"different_novel_2.txt", b"OTHER-NOVEL-2"),
            ]),
        )
        .unwrap();
        let replaced = ArchiveContainer::open_texts(&zip_path).unwrap();
        assert_eq!(
            resolve_bookmark_target(&replaced, &txt_bm),
            BookmarkResolveOutcome::ArchiveReplaced
        );

        // 3. Replace the ZIP with a DIFFERENT archive that has the EXACT SAME inner filename (`novel.txt`)!
        // Changing ZIP filename encoding via `reload_text_archive_for_filename_encoding` (used directly
        // by `apply_archive_filename_encoding`), manual bookmark, and last_positions MUST ALL reset to
        // page 1 (`TextPosition::default()`) and NEVER carry over row 9 / char 337!
        let same_name_zip = std::env::temp_dir().join(format!("kkulpix_same_name_replace_{nanos}.zip"));
        let old_body = "Old novel long paragraph sentence for mid-paragraph reading position. ".repeat(120);
        let new_body = "Brand new replacement novel that also happens to be named novel.txt! ".repeat(120);
        std::fs::write(&same_name_zip, build_zip(&[(b"novel.txt", old_body.as_bytes())])).unwrap();

        let initial_arc = ArchiveContainer::open_texts_with_filename_encoding(
            &same_name_zip,
            ArchiveFilenameEncoding::Auto,
        )
        .unwrap();
        let mut viewer = TextViewerState::default();
        let mid_pos = TextPosition {
            byte_offset: 0,
            row_offset: 9,
            char_offset: 337,
        };
        viewer.set_container(
            Arc::new(initial_arc),
            0,
            mid_pos,
            hv_core::TextEncodingPreference::Auto,
        );
        let mut bookmarks = BookmarkStore::default();
        let old_bm = build_text_bookmark_entry(&viewer, PageLayoutMode::Single).unwrap();
        assert_eq!(old_bm.text_row_offset, 9);
        assert_eq!(old_bm.text_char_offset, 337);
        bookmarks.record_last_position(old_bm.clone());
        bookmarks.add_manual_bookmark(old_bm.clone());

        // Replace `same_name_zip` on disk with different body under the EXACT SAME inner name `novel.txt`
        std::fs::write(&same_name_zip, build_zip(&[(b"novel.txt", new_body.as_bytes())])).unwrap();

        // 3a. Execute `apply_archive_filename_encoding`'s exact reload + last_position path
        let reloaded_ok = reload_text_archive_for_filename_encoding(
            &mut viewer,
            &mut bookmarks,
            PageLayoutMode::Single,
            hv_core::TextEncodingPreference::Auto,
            ArchiveFilenameEncoding::Cp949,
        )
        .unwrap();
        assert!(reloaded_ok);
        assert_eq!(
            viewer.current_position(),
            TextPosition::default(),
            "replacing ZIP with same inner filename `novel.txt` must reset to start on encoding switch"
        );
        let canonical_same_name = viewer.container.as_ref().unwrap().root_path().to_path_buf();
        let saved_last = bookmarks
            .find_last_position_for(&canonical_same_name, true)
            .unwrap();
        assert_eq!(saved_last.text_byte_offset, 0);
        assert_eq!(saved_last.text_row_offset, 0);
        assert_eq!(saved_last.text_char_offset, 0);
        assert_ne!(saved_last.entry_id, old_bm.entry_id);

        // 3b. Opening the OLD manual bookmark against the replaced `novel.txt` ZIP also resets offset!
        let new_arc = ArchiveContainer::open_texts(&same_name_zip).unwrap();
        assert_eq!(
            resolve_bookmark_target(&new_arc, &old_bm),
            BookmarkResolveOutcome::ArchiveReplaced
        );

        let _ = std::fs::remove_file(&same_name_zip);
        let _ = std::fs::remove_file(&zip_path);
    }

    #[cfg(target_os = "macos")]
    fn assert_all_visible_glyphs_rendered_in_egui(
        ui: &egui::Ui,
        font_id: &egui::FontId,
        samples: &[(&str, &str)],
        context: &str,
    ) {
        let missing_galley = ui.painter().layout_no_wrap(
            "\u{10FFFD}".to_string(),
            font_id.clone(),
            egui::Color32::WHITE,
        );
        let missing_uv = missing_galley.rows[0].glyphs[0].uv_rect;

        for (lang, text) in samples {
            let galley = ui.painter().layout_no_wrap(
                (*text).to_string(),
                font_id.clone(),
                egui::Color32::WHITE,
            );
            assert!(!galley.rows.is_empty(), "empty layout for {lang} ({context})");
            for glyph in &galley.rows[0].glyphs {
                if !glyph.chr.is_whitespace() {
                    assert!(
                        glyph.advance_width > 0.0,
                        "zero advance_width for '{}' (U+{:04X}) in {lang} ({context})",
                        glyph.chr,
                        glyph.chr as u32
                    );
                    assert_ne!(
                        glyph.uv_rect, missing_uv,
                        "tofu/missing glyph '{}' (U+{:04X}) in {lang} ({context})",
                        glyph.chr, glyph.chr as u32
                    );
                    assert!(
                        glyph.uv_rect.size.x > 0.0
                            && glyph.uv_rect.size.y > 0.0
                            && !glyph.uv_rect.is_nothing(),
                        "blank/invisible glyph '{}' (U+{:04X}) with empty uv_rect {:?} in {lang} ({context})",
                        glyph.chr,
                        glyph.chr as u32,
                        glyph.uv_rect
                    );
                    let qsize = glyph.size();
                    assert!(
                        qsize.x > 0.0 && qsize.y > 0.0,
                        "blank/invisible glyph '{}' (U+{:04X}) with zero quad size {:?} in {lang} ({context})",
                        glyph.chr,
                        glyph.chr as u32,
                        qsize
                    );
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cjk_system_fonts_render_korean_japanese_and_chinese_without_missing_glyphs() {
        let samples = [
            ("ko", "한글 읽기 — 첫째 장, 읽던 곳"),
            ("ja", "令和の日本語。縦書き、かな・カナ。"),
            ("zh-Hans", "简体中文：汉字、阅读、龙。"),
            ("zh-Hant", "繁體中文：漢字、閱讀、龍。"),
            ("han-punct", "直骨海門今—。、："),
        ];
        let families = [
            egui::FontFamily::Proportional,
            egui::FontFamily::Name("text_sans".into()),
            egui::FontFamily::Name("text_serif".into()),
            egui::FontFamily::Name("text_mono".into()),
        ];

        for pref in [
            CjkFontPreference::Korean,
            CjkFontPreference::Japanese,
            CjkFontPreference::SimplifiedChinese,
            CjkFontPreference::TraditionalChinese,
        ] {
            let ctx = egui::Context::default();
            assert!(configure_system_fonts(&ctx, pref));

            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for fam in &families {
                    let font_id = egui::FontId::new(18.0, fam.clone());
                    assert_all_visible_glyphs_rendered_in_egui(
                        ui,
                        &font_id,
                        &samples,
                        &format!("{pref:?} / {fam:?}"),
                    );
                }
            });
            out.textures_delta.clear();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn invalid_ttc_index_and_unmatched_face_candidates_are_skipped_without_panic_and_fallback_renders_cjk()
    {
        let samples = [
            ("ko", "한글 읽기 — 첫째 장, 읽던 곳"),
            ("ja", "令和の日本語。縦書き、かな・カナ。"),
            ("zh-Hans", "简体中文：汉字、阅读、龙。"),
            ("zh-Hant", "繁體中文：漢字、閱讀、龍。"),
            ("han-punct", "直骨海門今—。、："),
        ];
        let families = [
            egui::FontFamily::Proportional,
            egui::FontFamily::Name("text_sans".into()),
            egui::FontFamily::Name("text_serif".into()),
            egui::FontFamily::Name("text_mono".into()),
        ];

        // 1. Inject bad candidates (out-of-bounds TTC index 180, unmatched PostScript name at
        //    index 0, and missing file) AHEAD of valid fallbacks -> skipped without panic!
        let mut plan = build_system_font_plan(CjkFontPreference::SimplifiedChinese);
        let real_ttc = if std::path::Path::new(
            "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc",
        )
        .is_file()
        {
            PathBuf::from(
                "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc",
            )
        } else {
            PathBuf::from("/System/Library/Fonts/AppleSDGothicNeo.ttc")
        };

        assert!(!plan.cjk_sans_slots.is_empty());
        plan.cjk_sans_slots[0].splice(
            0..0,
            [
                FontCandidate {
                    key_prefix: "bad_oob_180".to_string(),
                    path: real_ttc.clone(),
                    expected_postscript_name: Some("PingFangSC-Regular".to_string()),
                    ttc_index: 180,
                },
                FontCandidate {
                    key_prefix: "bad_unmatched_ps".to_string(),
                    path: real_ttc.clone(),
                    expected_postscript_name: Some("NonExistent-Regional-Face".to_string()),
                    ttc_index: 0,
                },
                FontCandidate {
                    key_prefix: "bad_missing_file".to_string(),
                    path: PathBuf::from("/nonexistent/kkulpix_missing_font.ttc"),
                    expected_postscript_name: None,
                    ttc_index: 0,
                },
            ],
        );

        let bundle = build_validated_font_definitions(&plan);
        assert!(bundle.cjk_sans_loaded >= 2);
        assert!(!bundle.defs.font_data.contains_key("bad_oob_180"));
        assert!(!bundle.defs.font_data.contains_key("bad_unmatched_ps"));
        assert!(!bundle.defs.font_data.contains_key("bad_missing_file"));

        let ctx = egui::Context::default();
        ctx.set_fonts(bundle.defs);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for fam in &families {
                let font_id = egui::FontId::new(18.0, fam.clone());
                assert_all_visible_glyphs_rendered_in_egui(
                    ui,
                    &font_id,
                    &samples,
                    &format!("skip_bad_candidates / {fam:?}"),
                );
            }
        });
        out.textures_delta.clear();

        // 2. Fixed-file PingFangUI.ttc regression test (reproducing the restricted-sandbox
        //    environment even on machines where normal PingFang.ttc exists!):
        //    PingFangUI.ttc uses Apple's proprietary `hvgl` table without glyf/CFF/CFF2 outlines,
        //    so `validate_font_face_for_renderer` MUST reject its SC/TC faces and fall back to
        //    drawable regional fonts (`STHeiti Light.ttc`, `Hiragino Sans GB.ttc`, `PingFang.ttc`),
        //    producing real non-empty rasterized pixels for EVERY visible CJK glyph!
        let pingfang_ui = PathBuf::from(
            "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc",
        );
        if pingfang_ui.is_file() {
            let ui_bytes: SharedFontBlob = Arc::new(std::fs::read(&pingfang_ui).unwrap());
            let sc_idx =
                hv_platform_macos::resolve_ttc_index_in_bytes((*ui_bytes).as_ref(), "PingFangSC-Regular")
                    .expect("PingFangSC-Regular must resolve in PingFangUI.ttc");
            let tc_idx =
                hv_platform_macos::resolve_ttc_index_in_bytes((*ui_bytes).as_ref(), "PingFangTC-Regular")
                    .expect("PingFangTC-Regular must resolve in PingFangUI.ttc");
            assert_ne!(sc_idx, tc_idx);

            // Control check (BEFORE fix): if PingFangUI.ttc#20 were registered without our
            // drawable-outline validator, egui lays out `简体中文：汉字、阅读、龙。` with blank
            // invisible glyphs (`uv_rect.is_nothing() == true`), proving this test reproduces the bug!
            {
                let mut raw_defs = egui::FontDefinitions::default();
                raw_defs.font_data.insert(
                    "unvalidated_pingfang_ui".to_string(),
                    Arc::new(egui::FontData::from_blob(Arc::clone(&ui_bytes), sc_idx)),
                );
                raw_defs
                    .families
                    .entry(egui::FontFamily::Proportional)
                    .or_default()
                    .insert(0, "unvalidated_pingfang_ui".to_string());
                let raw_ctx = egui::Context::default();
                raw_ctx.set_fonts(raw_defs);
                let mut blank_count = 0usize;
                let mut raw_out = raw_ctx.run_ui(egui::RawInput::default(), |ui| {
                    let g = ui.painter().layout_no_wrap(
                        "简体中文：汉字、阅读、龙。".to_string(),
                        egui::FontId::new(18.0, egui::FontFamily::Proportional),
                        egui::Color32::WHITE,
                    );
                    for glyph in &g.rows[0].glyphs {
                        if !glyph.chr.is_whitespace() && glyph.uv_rect.is_nothing() {
                            blank_count += 1;
                        }
                    }
                });
                raw_out.textures_delta.clear();
                assert!(
                    blank_count > 0,
                    "control check expected blank invisible glyphs when PingFangUI.ttc#{sc_idx} is loaded unvalidated"
                );
            }

            // Both PingFangUI.ttc faces MUST be rejected by drawable-outline validation
            let sc_err = validate_font_face_for_renderer(&ui_bytes, sc_idx, Some("PingFangSC-Regular"))
                .expect_err("PingFangUI.ttc SC face (hvgl-only) must be rejected as undrawable");
            assert!(
                sc_err.contains("outlines"),
                "unexpected rejection reason for PingFangUI SC: {sc_err}"
            );
            let tc_err = validate_font_face_for_renderer(&ui_bytes, tc_idx, Some("PingFangTC-Regular"))
                .expect_err("PingFangUI.ttc TC face (hvgl-only) must be rejected as undrawable");
            assert!(
                tc_err.contains("outlines"),
                "unexpected rejection reason for PingFangUI TC: {tc_err}"
            );

            // Inject PingFangUI.ttc ahead of regional fallbacks (with normal PingFang.ttc stripped
            // from the plan to simulate a strict sandbox where PingFang.ttc is inaccessible!)
            for (pref, ps, idx) in [
                (CjkFontPreference::Korean, "PingFangSC-Regular", sc_idx),
                (CjkFontPreference::Japanese, "PingFangSC-Regular", sc_idx),
                (CjkFontPreference::SimplifiedChinese, "PingFangSC-Regular", sc_idx),
                (CjkFontPreference::TraditionalChinese, "PingFangTC-Regular", tc_idx),
            ] {
                let mut ui_plan = build_system_font_plan(pref);
                // Strip any normal PingFang.ttc candidates so we strictly verify the non-PingFang
                // regional fallback path after rejecting PingFangUI.ttc!
                for slot in &mut ui_plan.cjk_sans_slots {
                    slot.retain(|c| {
                        c.path.file_name().and_then(|n| n.to_str()) != Some("PingFang.ttc")
                    });
                }
                ui_plan.cjk_sans_slots[0].insert(
                    0,
                    FontCandidate {
                        key_prefix: format!("pingfang_ui_{ps}"),
                        path: pingfang_ui.clone(),
                        expected_postscript_name: Some(ps.to_string()),
                        ttc_index: idx,
                    },
                );

                let ui_bundle = build_validated_font_definitions(&ui_plan);
                assert!(
                    !ui_bundle.defs.font_data.contains_key(&format!("pingfang_ui_{ps}")),
                    "undrawable PingFangUI.ttc must NOT be registered in FontDefinitions"
                );
                assert!(
                    ui_bundle
                        .loaded_faces
                        .iter()
                        .all(|(_, p, _)| p.file_name().and_then(|n| n.to_str()) != Some("PingFangUI.ttc")),
                    "PingFangUI.ttc must never appear in loaded_faces"
                );

                let ui_ctx = egui::Context::default();
                ui_ctx.set_fonts(ui_bundle.defs);
                let mut ui_out = ui_ctx.run_ui(egui::RawInput::default(), |ui| {
                    for fam in &families {
                        let font_id = egui::FontId::new(18.0, fam.clone());
                        assert_all_visible_glyphs_rendered_in_egui(
                            ui,
                            &font_id,
                            &samples,
                            &format!("PingFangUI_rejected_fallback / {pref:?} / {fam:?}"),
                        );
                    }
                });
                ui_out.textures_delta.clear();
            }
        }
    }
}
