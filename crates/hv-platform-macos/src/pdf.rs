//! Native macOS Apple PDFKit (`PDFDocument`, `PDFView`, `PDFOutline`, `PDFDestination`) bridge.
//!
//! - Opens local PDFs lazily by file URL (`PDFDocument::initWithURL:`).
//! - Embeds a real `PDFView` subview inside KkulPix's `winit` `NSWindow` on the main thread,
//!   preserving embedded fonts, CJK vertical writing (`縦書き`), tables, illustrations, mixed page
//!   rotations, Retina sharpness at any zoom level, and native text selection/copy (`allowsCopying`).
//! - Uses `PDFDocument::beginFindString:withOptions:` for non-blocking asynchronous search with
//!   live in-page highlighting and cancellation on document close/switch.
//! - Supports encrypted/password-protected PDFs (`isLocked` / `unlockWithPassword:`) without ever
//!   logging or persisting passwords.
//! - Only opens external PDF links when the user explicitly clicks them (`PDFViewWillClickOnLink:withURL:`).

#[cfg(not(target_os = "macos"))]
use hv_core::PdfDisplayMode;
use hv_core::PdfFitMode;
#[cfg(not(target_os = "macos"))]
use std::path::Path;
use std::path::PathBuf;

/// Manual PDF zoom limits (25% .. 600%).
pub const PDF_MIN_SCALE: f32 = 0.25;
pub const PDF_MAX_SCALE: f32 = 6.0;
/// Automatic fit stops at 1% to keep extreme page sizes from driving PDFKit to near-zero scales.
const PDF_MIN_FIT_SCALE: f32 = 0.01;
/// Extra horizontal viewport padding (in logical points) beyond `PDFView.pageBreakMargins`
/// so scrollers and page shadows never clip a fitted page.
pub const PDF_FIT_EXTRA_MARGIN_H: f64 = 20.0;
/// Extra vertical viewport padding (in logical points) beyond `PDFView.pageBreakMargins`
/// so the full top-to-bottom height of a page (including vertical CJK last lines) fits cleanly.
pub const PDF_FIT_EXTRA_MARGIN_V: f64 = 16.0;

/// Returns the visually oriented `(width, height)` of a PDF page box after applying `/Rotate`.
///
/// Apple PDFKit's `-[PDFPage boundsForBox:kPDFDisplayBoxCropBox]` always returns the unrotated
/// box in PDF page space, whereas `PDFView` renders the page rotated by `page.rotation`.
/// Swapping width and height exactly once when `rotation_deg % 180 != 0` avoids double rotation.
pub fn oriented_page_size(box_w: f64, box_h: f64, rotation_deg: isize) -> (f64, f64) {
    let norm = rotation_deg.rem_euclid(360);
    if norm == 90 || norm == 270 {
        (box_h.abs(), box_w.abs())
    } else {
        (box_w.abs(), box_h.abs())
    }
}

/// Computes the exact PDF zoom scale factor for the given viewport size `(view_w, view_h)`,
/// unrotated `CropBox` size `(page_box_w, page_box_h)`, page `/Rotate` angle, fit mode,
/// custom zoom scale, and total horizontal/vertical margins `(margin_h, margin_v)`.
///
/// - `FitPage`: `min(avail_w / page_w, avail_h / page_h)` so both Paged and Continuous Scroll
///   fit the entire page (width and height) inside the visible viewport.
/// - `FitWidth`: `avail_w / page_w`.
///   Both automatic modes are bounded to 1% .. 600%.
/// - `CustomZoom`: preserves `custom_scale` clamped to `[PDF_MIN_SCALE, PDF_MAX_SCALE]`.
#[allow(clippy::too_many_arguments)]
pub fn compute_pdf_fit_scale(
    view_w: f64,
    view_h: f64,
    page_box_w: f64,
    page_box_h: f64,
    rotation_deg: isize,
    fit_mode: PdfFitMode,
    custom_scale: f32,
    margin_h: f64,
    margin_v: f64,
) -> Option<f32> {
    match fit_mode {
        PdfFitMode::CustomZoom => Some(custom_scale.clamp(PDF_MIN_SCALE, PDF_MAX_SCALE)),
        PdfFitMode::FitPage => {
            if !view_w.is_finite() || !view_h.is_finite() || view_w <= 20.0 || view_h <= 20.0 {
                return None;
            }
            let (page_w, page_h) = oriented_page_size(page_box_w, page_box_h, rotation_deg);
            if !page_w.is_finite() || !page_h.is_finite() || page_w <= 1.0 || page_h <= 1.0 {
                return None;
            }
            let avail_w = (view_w - margin_h.max(0.0)).max(1.0);
            let avail_h = (view_h - margin_v.max(0.0)).max(1.0);
            let scale = (avail_w / page_w).min(avail_h / page_h);
            Some(scale.clamp(f64::from(PDF_MIN_FIT_SCALE), f64::from(PDF_MAX_SCALE)) as f32)
        }
        PdfFitMode::FitWidth => {
            if !view_w.is_finite() || view_w <= 20.0 {
                return None;
            }
            let (page_w, _) = oriented_page_size(page_box_w, page_box_h, rotation_deg);
            if !page_w.is_finite() || page_w <= 1.0 {
                return None;
            }
            let avail_w = (view_w - margin_h.max(0.0)).max(1.0);
            let scale = avail_w / page_w;
            Some(scale.clamp(f64::from(PDF_MIN_FIT_SCALE), f64::from(PDF_MAX_SCALE)) as f32)
        }
    }
}

/// Maximum number of TOC outline entries traversed to guard against pathological PDF outlines.
const MAX_TOC_ITEMS: usize = 4000;
/// Maximum recursion depth for PDF outline traversal.
const MAX_TOC_DEPTH: usize = 16;
/// Maximum search matches retained per query to bound memory on huge PDFs.
const MAX_SEARCH_MATCHES: usize = 2000;

/// Single item in a PDF document's Table of Contents (`PDFOutline`).
#[derive(Debug, Clone, PartialEq)]
pub struct PdfTocItem {
    pub title: String,
    pub depth: usize,
    pub page_index: Option<usize>,
    pub dest_x: Option<f64>,
    pub dest_y: Option<f64>,
}

/// Pinpoint position inside a PDF page (`PDFDestination` in PDF page points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfDestinationPos {
    pub page_index: usize,
    pub x: f64,
    pub y: f64,
}

/// Single search hit reported by `PDFDocument::beginFindString:withOptions:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfSearchMatch {
    pub page_index: usize,
    pub page_label: String,
    pub snippet: String,
}

/// Snapshot of the active asynchronous PDF search state.
#[derive(Debug, Clone, Default)]
pub struct PdfSearchSnapshot {
    pub query: String,
    pub in_progress: bool,
    pub finished: bool,
    pub matches: Vec<PdfSearchMatch>,
    pub current_match: Option<usize>,
}

/// Text-layer probe classification for a PDF document.
///
/// Bounded startup probing checks at most 24 pages so large PDFs open lazily without reading
/// every page. Only documents where ALL pages were inspected and found empty are classified as
/// confirmed scanned/no-text PDFs; larger documents whose sampled subset had no text remain
/// `UnverifiedSampleEmpty` so search is never contradicted if text exists on an unsampled page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfTextLayerStatus {
    /// Extractable text was confirmed (during initial probe or via a live search match).
    ConfirmedPresent,
    /// Every page in the document was checked and none contained non-whitespace text.
    ConfirmedAbsentAllPages,
    /// Only a bounded sample of pages was checked and none contained text; unchecked pages may
    /// still contain searchable text.
    UnverifiedSampleEmpty {
        sampled_pages: usize,
        total_pages: usize,
    },
}

/// Metadata extracted immediately upon opening/unlocking a PDF document.
#[derive(Debug, Clone)]
pub struct PdfDocumentInfo {
    pub path: PathBuf,
    pub title: String,
    pub page_count: usize,
    pub allows_copying: bool,
    pub text_layer_status: PdfTextLayerStatus,
    pub toc: Vec<PdfTocItem>,
}

/// Result of attempting to open a local PDF file.
#[derive(Debug, Clone)]
pub enum PdfOpenOutcome {
    Opened(PdfDocumentInfo),
    /// Document is encrypted and requires a user password via `unlock_with_password`.
    Locked {
        path: PathBuf,
        display_name: String,
    },
    /// File is corrupted, missing, or not a valid PDF.
    Error(String),
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{
        MAX_SEARCH_MATCHES, MAX_TOC_DEPTH, MAX_TOC_ITEMS, PDF_FIT_EXTRA_MARGIN_H,
        PDF_FIT_EXTRA_MARGIN_V, PDF_MAX_SCALE, PDF_MIN_SCALE, PdfDestinationPos, PdfDocumentInfo,
        PdfOpenOutcome, PdfSearchMatch, PdfSearchSnapshot, PdfTextLayerStatus, PdfTocItem,
        compute_pdf_fit_scale, oriented_page_size,
    };
    use hv_core::{PdfDisplayMode, PdfFitMode};
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{AnyThread, DefinedClass, Encode, Encoding, define_class, msg_send};
    use objc2_app_kit::{NSView, NSWorkspace};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSArray, NSObject, NSString, NSURL};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// ABI-compatible macOS `NSEdgeInsets` for querying `-[PDFView pageBreakMargins]`.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    struct PdfEdgeInsets {
        top: f64,
        left: f64,
        bottom: f64,
        right: f64,
    }

    unsafe impl Encode for PdfEdgeInsets {
        const ENCODING: Encoding = Encoding::Struct(
            "NSEdgeInsets",
            &[f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING],
        );
    }

    /// Signature of the viewport, fit/display mode, and current page's oriented box dimensions
    /// used to skip redundant `setScaleFactor:` calls during smooth scrolling across same-size pages.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FitAppliedSignature {
        display_mode: PdfDisplayMode,
        fit_mode: PdfFitMode,
        view_w_pt: i32,
        view_h_pt: i32,
        page_w_tenth: i32,
        page_h_tenth: i32,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FitTrigger {
        /// Viewport resized, sidebar toggled, display mode toggled, fit mode changed, or initial frame arrived.
        LayoutOrModeChange,
        /// Explicit page navigation (`go_to_page`, `next_page`, `prev_page`, `first_page`, `last_page`, `go_to_destination`, `go_to_search_match`).
        ExplicitNavigation,
        /// Passive `PDFViewPageChangedNotification` while scrolling in continuous mode.
        ScrollPageChanged,
    }

    struct ReadingAnchor {
        page: Retained<AnyObject>,
        page_index: usize,
        dest: Option<PdfDestinationPos>,
    }

    const PDF_DISPLAY_MODE_SINGLE_PAGE: isize = 0;
    const PDF_DISPLAY_MODE_SINGLE_PAGE_CONTINUOUS: isize = 1;
    const PDF_DISPLAY_BOX_CROP_BOX: isize = 1;
    const NS_CASE_INSENSITIVE_SEARCH: usize = 1;

    #[link(name = "PDFKit", kind = "framework")]
    unsafe extern "C" {
        static PDFDocumentTitleAttribute: *const AnyObject;
        static PDFViewPageChangedNotification: *const NSString;
        static PDFViewScaleChangedNotification: *const NSString;
    }

    fn ensure_pdfkit_loaded() {
        let _ = unsafe { PDFDocumentTitleAttribute };
    }

    fn ns_string_to_rust(obj: Option<Retained<AnyObject>>) -> Option<String> {
        let obj = obj?;
        let utf8: *const std::ffi::c_char = unsafe { msg_send![&*obj, UTF8String] };
        if utf8.is_null() {
            return None;
        }
        unsafe { std::ffi::CStr::from_ptr(utf8) }
            .to_str()
            .ok()
            .map(str::to_owned)
    }

    struct RawSelection(Retained<AnyObject>);
    // Safety: selections are only accessed on the macOS main thread inside `NativePdfController`
    // and `KkulPixPdfDelegate` callbacks (all dispatched on the main thread by PDFKit).
    unsafe impl Send for RawSelection {}
    unsafe impl Sync for RawSelection {}

    #[derive(Default)]
    struct SearchInternal {
        generation: u64,
        query: String,
        in_progress: bool,
        finished: bool,
        matches: Vec<PdfSearchMatch>,
        selections: Vec<RawSelection>,
        current_match: Option<usize>,
        page_changed_flag: bool,
        scale_changed_flag: bool,
        suppress_depth: usize,
    }

    struct PdfDelegateIvars {
        state: Arc<Mutex<SearchInternal>>,
        wake_cb: Arc<dyn Fn() + Send + Sync>,
        active_doc: Arc<Mutex<Option<RawSelection>>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[ivars = PdfDelegateIvars]
        struct KkulPixPdfDelegate;

        impl KkulPixPdfDelegate {
            #[unsafe(method(didMatchString:))]
            fn did_match_string(&self, selection: &AnyObject) {
                let ivars = self.ivars();
                let doc_opt = ivars
                    .active_doc
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|r| r.0.clone()));
                let Some(doc) = doc_opt else {
                    return;
                };

                // Extract page index, label, and clean snippet for the match
                let pages: Option<Retained<NSArray<AnyObject>>> =
                    unsafe { msg_send![selection, pages] };
                let Some(pages) = pages else {
                    return;
                };
                if pages.is_empty() {
                    return;
                }
                let page = pages.objectAtIndex(0);
                let page_index: usize = unsafe { msg_send![&*doc, indexForPage: &*page] };
                if page_index == usize::MAX {
                    return;
                }
                let page_label = ns_string_to_rust(unsafe { msg_send![&*page, label] })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("{}", page_index + 1));

                // Copy selection before extending context so the original match highlight stays tight
                let snippet = build_match_snippet(selection);
                let retained_sel: Retained<AnyObject> = unsafe { msg_send![selection, copy] };

                let mut hit_cap = false;
                if let Ok(mut guard) = ivars.state.lock() {
                    if !guard.in_progress {
                        return;
                    }
                    if guard.matches.len() < MAX_SEARCH_MATCHES {
                        guard.matches.push(PdfSearchMatch {
                            page_index,
                            page_label,
                            snippet,
                        });
                        guard.selections.push(RawSelection(retained_sel));
                    } else {
                        hit_cap = true;
                    }
                }
                if hit_cap {
                    let _: () = unsafe { msg_send![&*doc, cancelFindString] };
                }
                (ivars.wake_cb)();
            }

            #[unsafe(method(documentDidEndDocumentFind:))]
            fn document_did_end_find(&self, _notification: &AnyObject) {
                let ivars = self.ivars();
                if let Ok(mut guard) = ivars.state.lock() {
                    guard.in_progress = false;
                    guard.finished = true;
                }
                (ivars.wake_cb)();
            }

            #[unsafe(method(onPdfPageChanged:))]
            fn on_pdf_page_changed(&self, _notification: &AnyObject) {
                let ivars = self.ivars();
                let should_wake = if let Ok(mut guard) = ivars.state.lock() {
                    if guard.suppress_depth > 0 {
                        false
                    } else {
                        guard.page_changed_flag = true;
                        true
                    }
                } else {
                    false
                };
                if should_wake {
                    (ivars.wake_cb)();
                }
            }

            #[unsafe(method(onPdfScaleChanged:))]
            fn on_pdf_scale_changed(&self, _notification: &AnyObject) {
                let ivars = self.ivars();
                let should_wake = if let Ok(mut guard) = ivars.state.lock() {
                    if guard.suppress_depth > 0 {
                        false
                    } else {
                        guard.scale_changed_flag = true;
                        true
                    }
                } else {
                    false
                };
                if should_wake {
                    (ivars.wake_cb)();
                }
            }

            #[unsafe(method(PDFViewWillClickOnLink:withURL:))]
            fn pdf_view_will_click_on_link(&self, _sender: &AnyObject, url: &NSURL) {
                // Only invoked on explicit user click inside PDFView!
                // Allow standard external schemes (`http`, `https`, `mailto`).
                let scheme = url
                    .scheme()
                    .map(|s| s.to_string().to_ascii_lowercase())
                    .unwrap_or_default();
                if matches!(scheme.as_str(), "http" | "https" | "mailto") {
                    let workspace = NSWorkspace::sharedWorkspace();
                    workspace.openURL(url);
                }
            }
        }
    );

    impl KkulPixPdfDelegate {
        fn new(
            state: Arc<Mutex<SearchInternal>>,
            wake_cb: Arc<dyn Fn() + Send + Sync>,
            active_doc: Arc<Mutex<Option<RawSelection>>>,
        ) -> Retained<Self> {
            let this = Self::alloc().set_ivars(PdfDelegateIvars {
                state,
                wake_cb,
                active_doc,
            });
            unsafe { msg_send![super(this), init] }
        }
    }

    fn build_match_snippet(selection: &AnyObject) -> String {
        let copy_sel: Option<Retained<AnyObject>> = unsafe { msg_send![selection, copy] };
        let text = if let Some(ref copy) = copy_sel {
            let _: () = unsafe { msg_send![&**copy, extendSelectionAtStart: 24isize] };
            let _: () = unsafe { msg_send![&**copy, extendSelectionAtEnd: 36isize] };
            ns_string_to_rust(unsafe { msg_send![&**copy, string] })
        } else {
            ns_string_to_rust(unsafe { msg_send![selection, string] })
        };
        text.unwrap_or_default()
            .replace(['\r', '\n', '\t'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn extract_pdf_doc_info(doc: &AnyObject, path: &Path) -> PdfDocumentInfo {
        let page_count: usize = unsafe { msg_send![doc, pageCount] };
        let allows_copying: Bool = unsafe { msg_send![doc, allowsCopying] };

        let title = extract_doc_title(doc).unwrap_or_else(|| {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("PDF")
                .to_string()
        });

        let text_layer_status = probe_text_layer_status(doc, page_count);
        let toc = extract_toc(doc);

        PdfDocumentInfo {
            path: path.to_path_buf(),
            title,
            page_count,
            allows_copying: allows_copying.as_bool(),
            text_layer_status,
            toc,
        }
    }

    fn extract_doc_title(doc: &AnyObject) -> Option<String> {
        let attrs: Option<Retained<AnyObject>> = unsafe { msg_send![doc, documentAttributes] };
        let attrs = attrs?;
        let key = NSString::from_str("Title");
        let val: Option<Retained<AnyObject>> = unsafe { msg_send![&*attrs, objectForKey: &*key] };
        ns_string_to_rust(val)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Probes up to `MAX_TEXT_PROBE_PAGES` pages to classify the PDF text layer without forcing
    /// full-document parsing on large PDFs.
    ///
    /// - If text is found on any sampled page -> `ConfirmedPresent`.
    /// - If `page_count <= MAX_TEXT_PROBE_PAGES` (all pages inspected) and none have text -> `ConfirmedAbsentAllPages`.
    /// - If `page_count > MAX_TEXT_PROBE_PAGES` and no sampled page had text -> `UnverifiedSampleEmpty`
    ///   so unsampled pages (e.g. page 2 of a 49-page hybrid PDF) are never misreported as scanned!
    fn probe_text_layer_status(doc: &AnyObject, page_count: usize) -> PdfTextLayerStatus {
        const MAX_TEXT_PROBE_PAGES: usize = 24;
        if page_count == 0 {
            return PdfTextLayerStatus::ConfirmedAbsentAllPages;
        }
        let sample_limit = MAX_TEXT_PROBE_PAGES.min(page_count);
        let step = (page_count / sample_limit).max(1);
        let mut checked = 0usize;
        let mut idx = 0usize;
        while idx < page_count && checked < sample_limit {
            let page: Option<Retained<AnyObject>> = unsafe { msg_send![doc, pageAtIndex: idx] };
            if let Some(page) = page
                && let Some(text) = ns_string_to_rust(unsafe { msg_send![&*page, string] })
                && text.chars().any(|c| !c.is_whitespace())
            {
                return PdfTextLayerStatus::ConfirmedPresent;
            }
            idx += step;
            checked += 1;
        }
        if checked >= page_count {
            PdfTextLayerStatus::ConfirmedAbsentAllPages
        } else {
            PdfTextLayerStatus::UnverifiedSampleEmpty {
                sampled_pages: checked,
                total_pages: page_count,
            }
        }
    }

    fn extract_toc(doc: &AnyObject) -> Vec<PdfTocItem> {
        let root: Option<Retained<AnyObject>> = unsafe { msg_send![doc, outlineRoot] };
        let Some(root) = root else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let child_count: usize = unsafe { msg_send![&*root, numberOfChildren] };
        for i in 0..child_count {
            if out.len() >= MAX_TOC_ITEMS {
                break;
            }
            let child: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*root, childAtIndex: i] };
            if let Some(child) = child {
                walk_outline(doc, &child, 0, &mut out);
            }
        }
        out
    }

    fn walk_outline(doc: &AnyObject, node: &AnyObject, depth: usize, out: &mut Vec<PdfTocItem>) {
        if depth > MAX_TOC_DEPTH || out.len() >= MAX_TOC_ITEMS {
            return;
        }
        let title = ns_string_to_rust(unsafe { msg_send![node, label] })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if let Some(title) = title {
            let direct_dest: Option<Retained<AnyObject>> = unsafe { msg_send![node, destination] };
            let dest = direct_dest.or_else(|| {
                let action: Option<Retained<AnyObject>> = unsafe { msg_send![node, action] };
                let action = action?;
                let sel = objc2::sel!(destination);
                let responds: Bool = unsafe { msg_send![&*action, respondsToSelector: sel] };
                if responds.as_bool() {
                    unsafe { msg_send![&*action, destination] }
                } else {
                    None
                }
            });
            let (page_index, dest_x, dest_y) = if let Some(ref d) = dest {
                extract_destination_coords(doc, d)
                    .map(|p| (Some(p.page_index), Some(p.x), Some(p.y)))
                    .unwrap_or((None, None, None))
            } else {
                (None, None, None)
            };
            out.push(PdfTocItem {
                title,
                depth,
                page_index,
                dest_x,
                dest_y,
            });
        }

        let child_count: usize = unsafe { msg_send![node, numberOfChildren] };
        for i in 0..child_count {
            if out.len() >= MAX_TOC_ITEMS {
                break;
            }
            let child: Option<Retained<AnyObject>> = unsafe { msg_send![node, childAtIndex: i] };
            if let Some(child) = child {
                walk_outline(doc, &child, depth + 1, out);
            }
        }
    }

    fn extract_destination_coords(doc: &AnyObject, dest: &AnyObject) -> Option<PdfDestinationPos> {
        let page: Option<Retained<AnyObject>> = unsafe { msg_send![dest, page] };
        let page = page?;
        let page_index: usize = unsafe { msg_send![doc, indexForPage: &*page] };
        if page_index == usize::MAX {
            return None;
        }
        let pt: CGPoint = unsafe { msg_send![dest, point] };
        let bounds: CGRect = unsafe { msg_send![&*page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
        let x = if pt.x.is_finite() {
            pt.x.clamp(bounds.origin.x, bounds.origin.x + bounds.size.width)
        } else {
            bounds.origin.x
        };
        let y = if pt.y.is_finite() {
            pt.y.clamp(bounds.origin.y, bounds.origin.y + bounds.size.height)
        } else {
            bounds.origin.y + bounds.size.height
        };
        Some(PdfDestinationPos { page_index, x, y })
    }

    /// Embedded native macOS `PDFView` + `PDFDocument` controller attached to KkulPix's `NSWindow`.
    /// Must be created, operated, and dropped on the macOS main thread.
    pub struct NativePdfController {
        host_view: Retained<NSView>,
        pdf_view: Retained<AnyObject>,
        delegate: Retained<KkulPixPdfDelegate>,
        active_doc: Arc<Mutex<Option<RawSelection>>>,
        locked_doc: Option<(Retained<AnyObject>, PathBuf)>,
        search_state: Arc<Mutex<SearchInternal>>,
        current_path: Option<PathBuf>,
        page_count: usize,
        allows_copying: bool,
        display_mode: PdfDisplayMode,
        fit_mode: PdfFitMode,
        custom_scale: f32,
        visible: bool,
        has_real_frame: bool,
        last_frame: CGRect,
        last_fit_sig: Option<FitAppliedSignature>,
        last_applied_page_index: Option<usize>,
        pending_initial_dest: Option<(PdfDestinationPos, bool)>,
        last_scroll_fit_transition: Option<(usize, usize, Instant)>,
        scroll_fit_retry_at: Option<Instant>,
    }

    impl NativePdfController {
        /// Creates a hidden `PDFView` attached as a subview of `window`'s AppKit `contentView`.
        pub fn new_attached(
            window: &impl HasWindowHandle,
            wake_cb: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Self> {
            ensure_pdfkit_loaded();
            let handle = window.window_handle().ok()?;
            let host_view = match handle.as_raw() {
                RawWindowHandle::AppKit(appkit) => {
                    let ptr = appkit.ns_view.as_ptr() as *mut NSView;
                    unsafe { Retained::retain(ptr) }?
                }
                _ => return None,
            };
            Self::from_host_view(host_view, wake_cb)
        }

        #[cfg(test)]
        pub(crate) fn new_detached_for_test(
            host_w: f64,
            host_h: f64,
            wake_cb: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Self> {
            ensure_pdfkit_loaded();
            let ns_view_cls = AnyClass::get(c"NSView")?;
            let host_rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(host_w, host_h));
            let alloc: Allocated<NSView> = unsafe { msg_send![ns_view_cls, alloc] };
            let host_view: Option<Retained<NSView>> =
                unsafe { msg_send![alloc, initWithFrame: host_rect] };
            Self::from_host_view(host_view?, wake_cb)
        }

        fn from_host_view(
            host_view: Retained<NSView>,
            wake_cb: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Self> {
            let pdf_view_cls = AnyClass::get(c"PDFView")?;
            let zero_rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(100.0, 100.0));
            let alloc: Allocated<AnyObject> = unsafe { msg_send![pdf_view_cls, alloc] };
            let pdf_view: Option<Retained<AnyObject>> =
                unsafe { msg_send![alloc, initWithFrame: zero_rect] };
            let pdf_view = pdf_view?;

            let search_state = Arc::new(Mutex::new(SearchInternal::default()));
            let active_doc = Arc::new(Mutex::new(None));
            let delegate = KkulPixPdfDelegate::new(
                Arc::clone(&search_state),
                wake_cb,
                Arc::clone(&active_doc),
            );

            unsafe {
                let _: () = msg_send![&*pdf_view, setHidden: Bool::YES];
                // FitPage and FitWidth are computed explicitly from the real viewport size and
                // current page's oriented CropBox so Paged and Continuous Scroll stay consistent.
                let _: () = msg_send![&*pdf_view, setAutoScales: Bool::NO];
                let _: () = msg_send![&*pdf_view, setDisplaysPageBreaks: Bool::YES];
                let _: () = msg_send![&*pdf_view, setMinScaleFactor: PDF_MIN_SCALE as f64];
                let _: () = msg_send![&*pdf_view, setMaxScaleFactor: PDF_MAX_SCALE as f64];
                let _: () = msg_send![&*pdf_view, setDelegate: &*delegate];
                let _: () = msg_send![&*host_view, addSubview: &*pdf_view];

                // Subscribe to PDFViewPageChangedNotification & PDFViewScaleChangedNotification
                // separately so scrolling and trackpad pinch-to-zoom update KkulPix's HUD cleanly
                // without programmatic scale changes feeding back into an oscillation loop.
                let nc_cls = AnyClass::get(c"NSNotificationCenter");
                if let Some(nc_cls) = nc_cls {
                    let center: Retained<AnyObject> = msg_send![nc_cls, defaultCenter];
                    let page_sel = objc2::sel!(onPdfPageChanged:);
                    let scale_sel = objc2::sel!(onPdfScaleChanged:);
                    let _: () = msg_send![
                        &*center,
                        addObserver: &*delegate,
                        selector: page_sel,
                        name: PDFViewPageChangedNotification,
                        object: &*pdf_view
                    ];
                    let _: () = msg_send![
                        &*center,
                        addObserver: &*delegate,
                        selector: scale_sel,
                        name: PDFViewScaleChangedNotification,
                        object: &*pdf_view
                    ];
                }
            }

            Some(Self {
                host_view,
                pdf_view,
                delegate,
                active_doc,
                locked_doc: None,
                search_state,
                current_path: None,
                page_count: 0,
                allows_copying: true,
                display_mode: PdfDisplayMode::ContinuousScroll,
                fit_mode: PdfFitMode::FitPage,
                custom_scale: 1.0,
                visible: false,
                has_real_frame: false,
                last_frame: zero_rect,
                last_fit_sig: None,
                last_applied_page_index: None,
                pending_initial_dest: None,
                last_scroll_fit_transition: None,
                scroll_fit_retry_at: None,
            })
        }

        fn with_suppressed_notifications<R>(&self, f: impl FnOnce() -> R) -> R {
            if let Ok(mut guard) = self.search_state.lock() {
                guard.suppress_depth = guard.suppress_depth.saturating_add(1);
            }
            let result = f();
            if let Ok(mut guard) = self.search_state.lock() {
                guard.suppress_depth = guard.suppress_depth.saturating_sub(1);
            }
            result
        }

        fn effective_fit_margins(&self) -> (f64, f64) {
            let displays_breaks: Bool = unsafe { msg_send![&*self.pdf_view, displaysPageBreaks] };
            if displays_breaks.as_bool() {
                let m: PdfEdgeInsets = unsafe { msg_send![&*self.pdf_view, pageBreakMargins] };
                let mh = (m.left + m.right).max(0.0) + PDF_FIT_EXTRA_MARGIN_H;
                let mv = (m.top + m.bottom).max(0.0) + PDF_FIT_EXTRA_MARGIN_V;
                (mh, mv)
            } else {
                (PDF_FIT_EXTRA_MARGIN_H, PDF_FIT_EXTRA_MARGIN_V)
            }
        }

        fn page_at_index(&self, page_index: usize) -> Option<Retained<AnyObject>> {
            if self.page_count == 0 {
                return None;
            }
            let clamped = page_index.min(self.page_count - 1);
            let doc = self
                .active_doc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.0.clone()))?;
            unsafe { msg_send![&*doc, pageAtIndex: clamped] }
        }

        fn page_index_for(&self, page: &AnyObject) -> Option<usize> {
            let doc = self
                .active_doc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.0.clone()))?;
            let idx: usize = unsafe { msg_send![&*doc, indexForPage: page] };
            if idx == usize::MAX { None } else { Some(idx) }
        }

        fn capture_reading_anchor(&self) -> Option<ReadingAnchor> {
            let doc = self
                .active_doc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.0.clone()))?;
            let page: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.pdf_view, currentPage] };
            let page = page.or_else(|| self.page_at_index(0))?;
            let idx: usize = unsafe { msg_send![&*doc, indexForPage: &*page] };
            let page_index = if idx == usize::MAX { 0 } else { idx };
            let raw_dest: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.pdf_view, currentDestination] };
            // Only keep `currentDestination` when it actually lies on `currentPage`.
            // Near the top margin of the final page in Continuous Scroll, PDFKit can report
            // a destination on the previous page, which would otherwise jump backwards on toggle.
            let dest = raw_dest
                .and_then(|d| extract_destination_coords(&doc, &d))
                .filter(|coords| coords.page_index == page_index);
            Some(ReadingAnchor {
                page,
                page_index,
                dest,
            })
        }

        fn navigate_to_destination_raw(&self, dest: PdfDestinationPos) {
            let Some(page) = self.page_at_index(dest.page_index) else {
                return;
            };
            let Some(dest_cls) = AnyClass::get(c"PDFDestination") else {
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, goToPage: &*page];
                }
                return;
            };
            let bounds: CGRect =
                unsafe { msg_send![&*page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
            let clamped_x = dest
                .x
                .clamp(bounds.origin.x, bounds.origin.x + bounds.size.width);
            let clamped_y = dest
                .y
                .clamp(bounds.origin.y, bounds.origin.y + bounds.size.height);
            let pt = CGPoint::new(clamped_x, clamped_y);
            let alloc: Allocated<AnyObject> = unsafe { msg_send![dest_cls, alloc] };
            let pdf_dest: Option<Retained<AnyObject>> =
                unsafe { msg_send![alloc, initWithPage: &*page, atPoint: pt] };
            if let Some(pdf_dest) = pdf_dest {
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, goToDestination: &*pdf_dest];
                }
            }
        }

        fn frame_page_crop_box(&self, page: &AnyObject) {
            let crop_box: CGRect =
                unsafe { msg_send![page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
            unsafe {
                let _: () = msg_send![&*self.pdf_view, goToRect: crop_box, onPage: page];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            }
        }

        fn page_is_horizontally_clipped(&self, page: &AnyObject) -> bool {
            let view_bounds: CGRect = unsafe { msg_send![&*self.pdf_view, bounds] };
            if view_bounds.size.width <= 1.0 {
                return false;
            }
            let crop_box: CGRect =
                unsafe { msg_send![page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
            let rect_in_view: CGRect =
                unsafe { msg_send![&*self.pdf_view, convertRect: crop_box, fromPage: page] };
            rect_in_view.origin.x < -1.5
                || (rect_in_view.origin.x + rect_in_view.size.width) > (view_bounds.size.width + 1.5)
        }

        fn page_is_clipped_in_view(&self, page: &AnyObject) -> bool {
            let view_bounds: CGRect = unsafe { msg_send![&*self.pdf_view, bounds] };
            if view_bounds.size.width <= 1.0 || view_bounds.size.height <= 1.0 {
                return false;
            }
            let crop_box: CGRect =
                unsafe { msg_send![page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
            let rect_in_view: CGRect =
                unsafe { msg_send![&*self.pdf_view, convertRect: crop_box, fromPage: page] };
            rect_in_view.origin.x < -1.5
                || (rect_in_view.origin.x + rect_in_view.size.width) > (view_bounds.size.width + 1.5)
                || rect_in_view.origin.y < -1.5
                || (rect_in_view.origin.y + rect_in_view.size.height)
                    > (view_bounds.size.height + 1.5)
        }

        fn restore_anchor(&self, anchor: &ReadingAnchor, frame_full_page: bool) {
            if frame_full_page {
                self.frame_page_crop_box(&anchor.page);
            } else if let Some(dest) = anchor.dest {
                self.navigate_to_destination_raw(dest);
            } else {
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, goToPage: &*anchor.page];
                }
            }
        }

        /// Applies the active fit mode (`FitPage` / `FitWidth`) to `target_anchor` (or the current
        /// page). Returns `true` if `scaleFactor` or framing was updated.
        fn apply_fit_scale(
            &mut self,
            trigger: FitTrigger,
            explicit_anchor: Option<ReadingAnchor>,
        ) -> bool {
            self.scroll_fit_retry_at = None;
            if self.page_count == 0 {
                return false;
            }
            if self.fit_mode == PdfFitMode::CustomZoom {
                return false;
            }
            if !self.has_real_frame {
                return false;
            }
            let view_w = self.last_frame.size.width;
            let view_h = self.last_frame.size.height;
            if view_w <= 20.0 || (self.fit_mode == PdfFitMode::FitPage && view_h <= 20.0) {
                return false;
            }

            let Some(anchor) = explicit_anchor.or_else(|| self.capture_reading_anchor()) else {
                return false;
            };
            let crop_box: CGRect =
                unsafe { msg_send![&*anchor.page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
            let rotation: isize = unsafe { msg_send![&*anchor.page, rotation] };
            let (page_w, page_h) =
                oriented_page_size(crop_box.size.width, crop_box.size.height, rotation);
            let (margin_h, margin_v) = self.effective_fit_margins();

            let Some(target_scale) = compute_pdf_fit_scale(
                view_w,
                view_h,
                crop_box.size.width,
                crop_box.size.height,
                rotation,
                self.fit_mode,
                self.custom_scale,
                margin_h,
                margin_v,
            ) else {
                return false;
            };

            let sig = FitAppliedSignature {
                display_mode: self.display_mode,
                fit_mode: self.fit_mode,
                view_w_pt: view_w.round() as i32,
                view_h_pt: view_h.round() as i32,
                page_w_tenth: (page_w * 10.0).round() as i32,
                page_h_tenth: (page_h * 10.0).round() as i32,
            };

            let cur_scale = self.scale_factor();
            let scale_delta = (target_scale - cur_scale).abs();
            let scale_changed = scale_delta > 0.002_f32.min(target_scale * 0.002);

            if trigger == FitTrigger::ScrollPageChanged {
                if self.last_fit_sig == Some(sig) && !scale_changed {
                    return false;
                }
                // Break rapid A -> B -> A scroll-boundary oscillation on mixed-size documents.
                if let Some((prev_from, prev_to, when)) = self.last_scroll_fit_transition
                    && anchor.page_index == prev_from
                    && prev_from != prev_to
                {
                    let retry_at = when + Duration::from_millis(200);
                    if Instant::now() < retry_at {
                        // Revisit the current page after the guard expires even if scrolling stops.
                        self.scroll_fit_retry_at = Some(retry_at);
                        return false;
                    }
                }
            } else if self.last_fit_sig == Some(sig)
                && !scale_changed
                && trigger == FitTrigger::ExplicitNavigation
            {
                if self.fit_mode == PdfFitMode::FitPage
                    && self.page_is_clipped_in_view(&anchor.page)
                {
                    self.with_suppressed_notifications(|| {
                        self.frame_page_crop_box(&anchor.page);
                    });
                }
                return false;
            }

            let prev_page_for_bounce = self.last_applied_page_index.unwrap_or(anchor.page_index);

            self.with_suppressed_notifications(|| {
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, setAutoScales: Bool::NO];
                    let _: () = msg_send![
                        &*self.pdf_view,
                        setMinScaleFactor: PDF_MIN_SCALE.min(target_scale) as f64
                    ];
                    if scale_changed {
                        let _: () = msg_send![&*self.pdf_view, setScaleFactor: target_scale as f64];
                    }
                    let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
                }

                match trigger {
                    FitTrigger::LayoutOrModeChange => {
                        self.restore_anchor(&anchor, self.fit_mode == PdfFitMode::FitPage);
                    }
                    FitTrigger::ExplicitNavigation => {
                        let landed_page = self.current_page_index();
                        if self.fit_mode == PdfFitMode::FitPage {
                            if scale_changed
                                || landed_page != anchor.page_index
                                || self.page_is_clipped_in_view(&anchor.page)
                            {
                                self.frame_page_crop_box(&anchor.page);
                            }
                        } else if landed_page != anchor.page_index {
                            self.restore_anchor(&anchor, false);
                        }
                    }
                    FitTrigger::ScrollPageChanged => {
                        let landed_page = self.current_page_index();
                        if landed_page != anchor.page_index {
                            self.restore_anchor(&anchor, self.fit_mode == PdfFitMode::FitPage);
                        } else if self.fit_mode == PdfFitMode::FitPage
                            && self.page_is_horizontally_clipped(&anchor.page)
                        {
                            self.frame_page_crop_box(&anchor.page);
                        }
                    }
                }
            });

            self.last_fit_sig = Some(sig);
            self.last_applied_page_index = Some(anchor.page_index);
            if trigger == FitTrigger::ScrollPageChanged
                && scale_changed
                && prev_page_for_bounce != anchor.page_index
            {
                self.last_scroll_fit_transition =
                    Some((prev_page_for_bounce, anchor.page_index, Instant::now()));
            }
            if scale_changed {
                tracing::info!(
                    "PDF fit applied: mode={:?} fit={:?} page={}/{} box={:.1}x{:.1} rot={} view={:.0}x{:.0} scale={:.1}%",
                    self.display_mode,
                    self.fit_mode,
                    anchor.page_index + 1,
                    self.page_count,
                    crop_box.size.width,
                    crop_box.size.height,
                    rotation,
                    view_w,
                    view_h,
                    self.scale_factor() * 100.0
                );
            }
            scale_changed || trigger == FitTrigger::LayoutOrModeChange
        }

        /// Opens a local PDF lazily by file URL (`PDFDocument::initWithURL:`).
        pub fn open_url(&mut self, path: &Path) -> PdfOpenOutcome {
            self.close_document();
            ensure_pdfkit_loaded();

            let Some(path_str) = path.to_str() else {
                return PdfOpenOutcome::Error("잘못된 파일 경로입니다".to_string());
            };
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let ns_path = NSString::from_str(canonical.to_str().unwrap_or(path_str));
            let url = NSURL::fileURLWithPath(&ns_path);

            let Some(doc_cls) = AnyClass::get(c"PDFDocument") else {
                return PdfOpenOutcome::Error("PDFKit 프레임워크를 불러올 수 없습니다".to_string());
            };
            let alloc: Allocated<AnyObject> = unsafe { msg_send![doc_cls, alloc] };
            let doc: Option<Retained<AnyObject>> =
                unsafe { msg_send![alloc, initWithURL: &*url] };
            let Some(doc) = doc else {
                return PdfOpenOutcome::Error(
                    "손상되었거나 열 수 없는 PDF 파일입니다".to_string(),
                );
            };

            let is_locked: Bool = unsafe { msg_send![&*doc, isLocked] };
            if is_locked.as_bool() {
                let display_name = canonical
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("PDF")
                    .to_string();
                self.locked_doc = Some((doc, canonical.clone()));
                return PdfOpenOutcome::Locked {
                    path: canonical,
                    display_name,
                };
            }

            self.attach_unlocked_doc(doc, &canonical)
        }

        /// Attempts to unlock the pending encrypted PDF with `password`.
        /// Password is NEVER logged or persisted.
        pub fn unlock_with_password(&mut self, password: &str) -> Result<PdfDocumentInfo, String> {
            let Some((doc, path)) = self.locked_doc.take() else {
                return Err("잠긴 PDF 문서가 없습니다".to_string());
            };
            let ns_pw = NSString::from_str(password);
            let ok: Bool = unsafe { msg_send![&*doc, unlockWithPassword: &*ns_pw] };
            if !ok.as_bool() {
                self.locked_doc = Some((doc, path));
                return Err("암호가 올바르지 않습니다. 다시 입력해 주세요.".to_string());
            }
            match self.attach_unlocked_doc(doc, &path) {
                PdfOpenOutcome::Opened(info) => Ok(info),
                PdfOpenOutcome::Error(err) => Err(err),
                PdfOpenOutcome::Locked { .. } => Err("문서 잠금을 해제하지 못했습니다".to_string()),
            }
        }

        pub fn cancel_locked_prompt(&mut self) {
            self.locked_doc = None;
        }

        fn attach_unlocked_doc(
            &mut self,
            doc: Retained<AnyObject>,
            path: &Path,
        ) -> PdfOpenOutcome {
            let info = extract_pdf_doc_info(&doc, path);
            if info.page_count == 0 {
                return PdfOpenOutcome::Error("페이지가 없는 빈 PDF 문서입니다".to_string());
            }

            self.with_suppressed_notifications(|| unsafe {
                let _: () = msg_send![&*doc, setDelegate: &*self.delegate];
                let _: () = msg_send![&*self.pdf_view, setDocument: &*doc];
            });
            if let Ok(mut guard) = self.active_doc.lock() {
                *guard = Some(RawSelection(doc));
            }
            self.current_path = Some(path.to_path_buf());
            self.page_count = info.page_count;
            self.allows_copying = info.allows_copying;
            self.last_fit_sig = None;
            self.last_applied_page_index = None;
            self.pending_initial_dest = None;
            self.last_scroll_fit_transition = None;
            self.scroll_fit_retry_at = None;
            PdfOpenOutcome::Opened(info)
        }

        /// Cancels any active async search, clears selections/document, and hides the native view.
        pub fn close_document(&mut self) {
            self.cancel_search();
            self.locked_doc = None;
            let prev_doc = self.active_doc.lock().ok().and_then(|mut g| g.take());
            if let Some(doc) = prev_doc {
                unsafe {
                    let _: () = msg_send![&*doc.0, cancelFindString];
                    let _: () = msg_send![&*doc.0, setDelegate: std::ptr::null::<AnyObject>()];
                }
            }
            self.with_suppressed_notifications(|| unsafe {
                let _: () =
                    msg_send![&*self.pdf_view, setHighlightedSelections: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.pdf_view, clearSelection];
                let _: () = msg_send![&*self.pdf_view, setDocument: std::ptr::null::<AnyObject>()];
            });
            self.current_path = None;
            self.page_count = 0;
            self.allows_copying = true;
            self.last_fit_sig = None;
            self.last_applied_page_index = None;
            self.pending_initial_dest = None;
            self.last_scroll_fit_transition = None;
            self.scroll_fit_retry_at = None;
            self.set_visible(false);
        }

        pub fn set_visible(&mut self, visible: bool) {
            if self.visible != visible {
                self.visible = visible;
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, setHidden: Bool::new(!visible)];
                }
            }
        }

        /// Positions the embedded `PDFView` inside `host_view` using egui top-left logical points.
        /// Returns `true` if the frame or applied fit scale changed.
        pub fn set_frame_logical(&mut self, x: f64, y: f64, w: f64, h: f64) -> bool {
            let w = w.max(1.0);
            let h = h.max(1.0);
            let host_bounds: CGRect = unsafe { msg_send![&*self.host_view, bounds] };
            let is_flipped: Bool = unsafe { msg_send![&*self.host_view, isFlipped] };
            let cocoa_y = if is_flipped.as_bool() {
                y
            } else {
                (host_bounds.size.height - y - h).max(0.0)
            };
            let rect = CGRect::new(CGPoint::new(x, cocoa_y), CGSize::new(w, h));
            let changed = (rect.origin.x - self.last_frame.origin.x).abs() > 0.5
                || (rect.origin.y - self.last_frame.origin.y).abs() > 0.5
                || (rect.size.width - self.last_frame.size.width).abs() > 0.5
                || (rect.size.height - self.last_frame.size.height).abs() > 0.5;
            let becoming_real = !self.has_real_frame && w > 20.0 && h > 20.0;
            let needs_fit_apply = self.has_real_frame
                && self.page_count > 0
                && self.fit_mode != PdfFitMode::CustomZoom
                && self.last_fit_sig.is_none();

            if !changed && !becoming_real && !needs_fit_apply {
                return false;
            }

            let pending_dest = if becoming_real {
                self.pending_initial_dest.take()
            } else {
                None
            };
            let anchor_before = if pending_dest.is_none() {
                self.capture_reading_anchor()
            } else {
                None
            };

            self.last_frame = rect;
            self.has_real_frame = w > 20.0 && h > 20.0;
            self.with_suppressed_notifications(|| unsafe {
                let _: () = msg_send![&*self.pdf_view, setFrame: rect];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });

            if let Some((dest, has_exact_xy)) = pending_dest {
                if let Some(page) = self.page_at_index(dest.page_index) {
                    let target_anchor = ReadingAnchor {
                        page,
                        page_index: dest.page_index.min(self.page_count.saturating_sub(1)),
                        dest: if has_exact_xy { Some(dest) } else { None },
                    };
                    if self.fit_mode == PdfFitMode::CustomZoom {
                        self.with_suppressed_notifications(|| {
                            unsafe {
                                let _: () = msg_send![&*self.pdf_view, setAutoScales: Bool::NO];
                                let _: () = msg_send![
                                    &*self.pdf_view,
                                    setScaleFactor: self.custom_scale as f64
                                ];
                            }
                            self.restore_anchor(&target_anchor, false);
                        });
                    } else {
                        self.last_fit_sig = None;
                        self.apply_fit_scale(FitTrigger::LayoutOrModeChange, Some(target_anchor));
                    }
                }
                return true;
            }

            if self.fit_mode != PdfFitMode::CustomZoom {
                self.last_fit_sig = None;
                self.apply_fit_scale(FitTrigger::LayoutOrModeChange, anchor_before);
            }
            true
        }

        /// Moves keyboard focus back to winit's `NSView` so egui inputs (Cmd+F search, password,
        /// page jump) receive keystrokes cleanly.
        pub fn focus_host_view(&self) {
            if let Some(window) = self.host_view.window() {
                unsafe {
                    let _: Bool = msg_send![&*window, makeFirstResponder: &*self.host_view];
                }
            }
        }

        /// Moves keyboard focus to the embedded `PDFView` (for native Cmd+C copy & scrolling).
        pub fn focus_pdf_view(&self) {
            if let Some(window) = self.host_view.window() {
                unsafe {
                    let _: Bool = msg_send![&*window, makeFirstResponder: &*self.pdf_view];
                }
            }
        }

        pub fn set_display_mode(&mut self, mode: PdfDisplayMode) {
            let anchor = self.capture_reading_anchor();
            self.scroll_fit_retry_at = None;
            self.last_scroll_fit_transition = None;
            self.display_mode = mode;
            self.last_fit_sig = None;
            let raw = match mode {
                PdfDisplayMode::Paged => PDF_DISPLAY_MODE_SINGLE_PAGE,
                PdfDisplayMode::ContinuousScroll => PDF_DISPLAY_MODE_SINGLE_PAGE_CONTINUOUS,
            };
            self.with_suppressed_notifications(|| unsafe {
                let _: () = msg_send![&*self.pdf_view, setDisplayMode: raw];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });

            if self.fit_mode == PdfFitMode::CustomZoom {
                self.with_suppressed_notifications(|| {
                    unsafe {
                        let _: () = msg_send![&*self.pdf_view, setAutoScales: Bool::NO];
                        let _: () =
                            msg_send![&*self.pdf_view, setScaleFactor: self.custom_scale as f64];
                    }
                    if let Some(ref a) = anchor {
                        self.restore_anchor(a, false);
                    }
                });
            } else if self.has_real_frame {
                self.apply_fit_scale(FitTrigger::LayoutOrModeChange, anchor);
            } else if let Some(ref a) = anchor {
                self.with_suppressed_notifications(|| {
                    self.restore_anchor(a, false);
                });
            }
        }

        pub fn set_fit_mode(&mut self, mode: PdfFitMode, custom_scale: f32) {
            let anchor = self.capture_reading_anchor();
            self.scroll_fit_retry_at = None;
            self.fit_mode = mode;
            self.custom_scale = custom_scale.clamp(PDF_MIN_SCALE, PDF_MAX_SCALE);
            self.last_fit_sig = None;
            match mode {
                PdfFitMode::FitPage | PdfFitMode::FitWidth => {
                    if self.has_real_frame {
                        self.apply_fit_scale(FitTrigger::LayoutOrModeChange, anchor);
                    } else {
                        self.with_suppressed_notifications(|| unsafe {
                            let _: () = msg_send![&*self.pdf_view, setAutoScales: Bool::NO];
                        });
                    }
                }
                PdfFitMode::CustomZoom => {
                    self.with_suppressed_notifications(|| unsafe {
                        let _: () = msg_send![&*self.pdf_view, setAutoScales: Bool::NO];
                        let _: () =
                            msg_send![&*self.pdf_view, setMinScaleFactor: PDF_MIN_SCALE as f64];
                        let _: () =
                            msg_send![&*self.pdf_view, setScaleFactor: self.custom_scale as f64];
                    });
                }
            }
        }

        /// Re-evaluates the fit scale when the active page changes (e.g. scrolling across mixed
        /// portrait/landscape/rotated pages in Continuous Scroll). Returns `true` if scale changed.
        pub fn sync_fit_for_current_page(&mut self) -> bool {
            if !self.visible {
                if self.has_real_frame
                    && self.page_count > 0
                    && self.fit_mode != PdfFitMode::CustomZoom
                {
                    self.scroll_fit_retry_at.get_or_insert_with(Instant::now);
                }
                return false;
            }
            self.apply_fit_scale(FitTrigger::ScrollPageChanged, None)
        }

        /// Pending fits wake the app only while the native view is visible.
        pub fn scroll_fit_retry_at(&self) -> Option<Instant> {
            if self.visible {
                self.scroll_fit_retry_at
            } else {
                None
            }
        }

        pub fn scale_factor(&self) -> f32 {
            let s: f64 = unsafe { msg_send![&*self.pdf_view, scaleFactor] };
            let scale = s as f32;
            if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            }
        }

        pub fn zoom_by(&mut self, factor: f32) -> Option<f32> {
            let current = self.scale_factor();
            let next = (current * factor).clamp(PDF_MIN_SCALE, PDF_MAX_SCALE);
            if next == current || (factor < 1.0 && next > current) {
                return None;
            }
            self.set_fit_mode(PdfFitMode::CustomZoom, next);
            Some(self.scale_factor())
        }

        pub fn go_to_page(&mut self, page_index: usize) {
            if self.page_count == 0 {
                return;
            }
            let clamped = page_index.min(self.page_count - 1);
            if !self.has_real_frame {
                self.pending_initial_dest = Some((
                    PdfDestinationPos {
                        page_index: clamped,
                        x: 0.0,
                        y: 0.0,
                    },
                    false,
                ));
            }
            let Some(page) = self.page_at_index(clamped) else {
                return;
            };
            self.with_suppressed_notifications(|| unsafe {
                let _: () = msg_send![&*self.pdf_view, goToPage: &*page];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });
            let anchor = ReadingAnchor {
                page,
                page_index: clamped,
                dest: None,
            };
            self.apply_fit_scale(FitTrigger::ExplicitNavigation, Some(anchor));
        }

        pub fn next_page(&mut self) {
            self.with_suppressed_notifications(|| unsafe {
                let _: () = msg_send![&*self.pdf_view, goToNextPage: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });
            self.apply_fit_scale(FitTrigger::ExplicitNavigation, None);
        }

        pub fn prev_page(&mut self) {
            self.with_suppressed_notifications(|| unsafe {
                let _: () =
                    msg_send![&*self.pdf_view, goToPreviousPage: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });
            self.apply_fit_scale(FitTrigger::ExplicitNavigation, None);
        }

        pub fn first_page(&mut self) {
            self.with_suppressed_notifications(|| unsafe {
                let _: () =
                    msg_send![&*self.pdf_view, goToFirstPage: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });
            self.apply_fit_scale(FitTrigger::ExplicitNavigation, None);
        }

        pub fn last_page(&mut self) {
            self.with_suppressed_notifications(|| unsafe {
                let _: () = msg_send![&*self.pdf_view, goToLastPage: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
            });
            self.apply_fit_scale(FitTrigger::ExplicitNavigation, None);
        }

        /// Navigates to a saved `PDFDestination` (clamping page index and point safely if the
        /// document changed on disk).
        pub fn go_to_destination(&mut self, dest: PdfDestinationPos) {
            if self.page_count == 0 {
                return;
            }
            let clamped_page = dest.page_index.min(self.page_count - 1);
            let clamped_dest = PdfDestinationPos {
                page_index: clamped_page,
                x: dest.x,
                y: dest.y,
            };
            if !self.has_real_frame {
                self.pending_initial_dest = Some((clamped_dest, true));
            }
            let Some(page) = self.page_at_index(clamped_page) else {
                return;
            };
            self.with_suppressed_notifications(|| {
                if self.fit_mode == PdfFitMode::FitPage && self.has_real_frame {
                    self.frame_page_crop_box(&page);
                } else {
                    self.navigate_to_destination_raw(clamped_dest);
                    unsafe {
                        let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
                    }
                }
            });
            let anchor = ReadingAnchor {
                page,
                page_index: clamped_page,
                dest: Some(clamped_dest),
            };
            self.apply_fit_scale(FitTrigger::ExplicitNavigation, Some(anchor));
        }

        pub fn current_page_index(&self) -> usize {
            let page: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.pdf_view, currentPage] };
            let Some(page) = page else {
                return 0;
            };
            self.page_index_for(&page).unwrap_or(0)
        }

        pub fn current_destination(&self) -> Option<PdfDestinationPos> {
            let doc = self
                .active_doc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.0.clone()))?;
            let current_idx = self.current_page_index();
            let dest: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.pdf_view, currentDestination] };
            if let Some(dest) = dest
                && let Some(coords) = extract_destination_coords(&doc, &dest)
                && coords.page_index == current_idx
            {
                return Some(coords);
            }
            if let Some(page) = self.page_at_index(current_idx) {
                let bounds: CGRect =
                    unsafe { msg_send![&*page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
                return Some(PdfDestinationPos {
                    page_index: current_idx,
                    x: bounds.origin.x,
                    y: bounds.origin.y + bounds.size.height,
                });
            }
            Some(PdfDestinationPos {
                page_index: current_idx,
                x: 0.0,
                y: 0.0,
            })
        }

        /// Copies the currently selected PDF text to the macOS pasteboard (respecting `allowsCopying`).
        pub fn copy_selection(&self) -> bool {
            if !self.allows_copying {
                return false;
            }
            unsafe {
                let _: () = msg_send![&*self.pdf_view, copy: std::ptr::null::<AnyObject>()];
            }
            true
        }

        /// Starts a non-blocking asynchronous search via `PDFDocument::beginFindString:withOptions:`.
        pub fn start_async_search(&mut self, query: &str) {
            self.cancel_search();
            let trimmed = query.trim();
            if trimmed.is_empty() {
                return;
            }
            let doc_opt = self
                .active_doc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.0.clone()));
            let Some(doc) = doc_opt else {
                return;
            };

            if let Ok(mut guard) = self.search_state.lock() {
                guard.generation += 1;
                guard.query = trimmed.to_string();
                guard.in_progress = true;
                guard.finished = false;
                guard.matches.clear();
                guard.selections.clear();
                guard.current_match = None;
            }

            let ns_query = NSString::from_str(trimmed);
            unsafe {
                let _: () = msg_send![
                    &*doc,
                    beginFindString: &*ns_query,
                    withOptions: NS_CASE_INSENSITIVE_SEARCH
                ];
            }
        }

        /// Cancels any active asynchronous search and clears page highlights.
        pub fn cancel_search(&mut self) {
            let doc_opt = self
                .active_doc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.0.clone()));
            if let Some(doc) = doc_opt {
                unsafe {
                    let _: () = msg_send![&*doc, cancelFindString];
                }
            }
            if let Ok(mut guard) = self.search_state.lock() {
                guard.in_progress = false;
                guard.finished = false;
                guard.query.clear();
                guard.matches.clear();
                guard.selections.clear();
                guard.current_match = None;
            }
            unsafe {
                let _: () = msg_send![
                    &*self.pdf_view,
                    setHighlightedSelections: std::ptr::null::<AnyObject>()
                ];
            }
        }

        /// Polls search progress & updates in-page match highlights when new results arrive.
        pub fn poll_search_snapshot(&mut self) -> PdfSearchSnapshot {
            let (snapshot, raw_sels_for_highlight) = if let Ok(guard) = self.search_state.lock() {
                let snap = PdfSearchSnapshot {
                    query: guard.query.clone(),
                    in_progress: guard.in_progress,
                    finished: guard.finished,
                    matches: guard.matches.clone(),
                    current_match: guard.current_match,
                };
                let sels: Vec<Retained<AnyObject>> =
                    guard.selections.iter().map(|s| s.0.clone()).collect();
                (snap, sels)
            } else {
                (PdfSearchSnapshot::default(), Vec::new())
            };

            if !raw_sels_for_highlight.is_empty() {
                let ns_arr = NSArray::from_retained_slice(&raw_sels_for_highlight);
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, setHighlightedSelections: &*ns_arr];
                }
            }
            snapshot
        }

        /// Jumps to match `match_idx`, selecting and scrolling it into view inside `PDFView`.
        pub fn go_to_search_match(&mut self, match_idx: usize) -> bool {
            let sel_opt = if let Ok(mut guard) = self.search_state.lock() {
                if match_idx < guard.selections.len() {
                    guard.current_match = Some(match_idx);
                    Some(guard.selections[match_idx].0.clone())
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(sel) = sel_opt {
                self.with_suppressed_notifications(|| unsafe {
                    let _: () =
                        msg_send![&*self.pdf_view, setCurrentSelection: &*sel, animate: Bool::YES];
                    let _: () = msg_send![&*self.pdf_view, goToSelection: &*sel];
                    let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
                });
                let scale_updated = self.apply_fit_scale(FitTrigger::ExplicitNavigation, None);
                if scale_updated {
                    // Re-center the highlighted match after a scale change on a mixed-size page.
                    self.with_suppressed_notifications(|| unsafe {
                        let _: () = msg_send![&*self.pdf_view, goToSelection: &*sel];
                        let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
                    });
                }
                true
            } else {
                false
            }
        }

        pub fn take_page_changed_flag(&mut self) -> bool {
            if let Ok(mut guard) = self.search_state.lock() {
                let changed = guard.page_changed_flag;
                guard.page_changed_flag = false;
                changed
            } else {
                false
            }
        }

        pub fn take_scale_changed_flag(&mut self) -> bool {
            if let Ok(mut guard) = self.search_state.lock() {
                let changed = guard.scale_changed_flag;
                guard.scale_changed_flag = false;
                changed
            } else {
                false
            }
        }

        #[cfg(test)]
        pub(crate) fn current_page_rect_in_view(&self) -> Option<(CGRect, CGRect)> {
            let page: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.pdf_view, currentPage] };
            let page = page?;
            let crop_box: CGRect =
                unsafe { msg_send![&*page, boundsForBox: PDF_DISPLAY_BOX_CROP_BOX] };
            let rect_in_view: CGRect =
                unsafe { msg_send![&*self.pdf_view, convertRect: crop_box, fromPage: &*page] };
            let view_bounds: CGRect = unsafe { msg_send![&*self.pdf_view, bounds] };
            Some((rect_in_view, view_bounds))
        }

        #[cfg(test)]
        pub(crate) fn simulate_raw_scroll_to_page(&self, page_index: usize) {
            if let Some(page) = self.page_at_index(page_index) {
                unsafe {
                    let _: () = msg_send![&*self.pdf_view, goToPage: &*page];
                    let _: () = msg_send![&*self.pdf_view, layoutSubtreeIfNeeded];
                }
            }
        }

        #[cfg(test)]
        pub(crate) fn auto_scales_enabled(&self) -> bool {
            let enabled: Bool = unsafe { msg_send![&*self.pdf_view, autoScales] };
            enabled.as_bool()
        }
    }

    impl Drop for NativePdfController {
        fn drop(&mut self) {
            self.close_document();
            unsafe {
                if let Some(nc_cls) = AnyClass::get(c"NSNotificationCenter") {
                    let center: Retained<AnyObject> = msg_send![nc_cls, defaultCenter];
                    let _: () = msg_send![&*center, removeObserver: &*self.delegate];
                }
                let _: () = msg_send![
                    &*self.pdf_view,
                    setDelegate: std::ptr::null::<AnyObject>()
                ];
                let _: () = msg_send![&*self.pdf_view, removeFromSuperview];
            }
        }
    }

    /// Headless PDFKit document probe for automated unit tests (opens PDFs without an NSWindow).
    pub struct PdfDocumentProbe {
        doc: Retained<AnyObject>,
        path: PathBuf,
    }

    impl PdfDocumentProbe {
        pub fn open(path: &Path) -> Result<Self, String> {
            ensure_pdfkit_loaded();
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let ns_path = NSString::from_str(canonical.to_str().unwrap_or(""));
            let url = NSURL::fileURLWithPath(&ns_path);
            let doc_cls = AnyClass::get(c"PDFDocument")
                .ok_or_else(|| "PDFDocument class unavailable".to_string())?;
            let alloc: Allocated<AnyObject> = unsafe { msg_send![doc_cls, alloc] };
            let doc: Option<Retained<AnyObject>> =
                unsafe { msg_send![alloc, initWithURL: &*url] };
            let doc = doc.ok_or_else(|| "Failed to open PDF document".to_string())?;
            Ok(Self {
                doc,
                path: canonical,
            })
        }

        pub fn is_locked(&self) -> bool {
            let locked: Bool = unsafe { msg_send![&*self.doc, isLocked] };
            locked.as_bool()
        }

        pub fn unlock(&self, password: &str) -> bool {
            let ns_pw = NSString::from_str(password);
            let ok: Bool = unsafe { msg_send![&*self.doc, unlockWithPassword: &*ns_pw] };
            ok.as_bool()
        }

        pub fn info(&self) -> PdfDocumentInfo {
            extract_pdf_doc_info(&self.doc, &self.path)
        }

        pub fn page_text(&self, page_index: usize) -> Option<String> {
            let page: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*self.doc, pageAtIndex: page_index] };
            let page = page?;
            ns_string_to_rust(unsafe { msg_send![&*page, string] })
        }

        pub fn find_matches(&self, query: &str) -> Vec<PdfSearchMatch> {
            let ns_q = NSString::from_str(query);
            let results: Option<Retained<NSArray<AnyObject>>> = unsafe {
                msg_send![
                    &*self.doc,
                    findString: &*ns_q,
                    withOptions: NS_CASE_INSENSITIVE_SEARCH
                ]
            };
            let Some(results) = results else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for i in 0..results.len().min(MAX_SEARCH_MATCHES) {
                let sel = results.objectAtIndex(i);
                let pages: Option<Retained<NSArray<AnyObject>>> =
                    unsafe { msg_send![&*sel, pages] };
                if let Some(pages) = pages
                    && !pages.is_empty()
                {
                    let page = pages.objectAtIndex(0);
                    let page_index: usize = unsafe { msg_send![&*self.doc, indexForPage: &*page] };
                    if page_index != usize::MAX {
                        let page_label = ns_string_to_rust(unsafe { msg_send![&*page, label] })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("{}", page_index + 1));
                        out.push(PdfSearchMatch {
                            page_index,
                            page_label,
                            snippet: build_match_snippet(&sel),
                        });
                    }
                }
            }
            out
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::{NativePdfController, PdfDocumentProbe};

#[cfg(not(target_os = "macos"))]
pub struct NativePdfController;

#[cfg(not(target_os = "macos"))]
impl NativePdfController {
    pub fn new_attached(
        _window: &impl raw_window_handle::HasWindowHandle,
        _wake_cb: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Self> {
        None
    }
    pub fn open_url(&mut self, _path: &Path) -> PdfOpenOutcome {
        PdfOpenOutcome::Error("PDF viewer is only supported on macOS".to_string())
    }
    pub fn unlock_with_password(&mut self, _password: &str) -> Result<PdfDocumentInfo, String> {
        Err("PDF viewer is only supported on macOS".to_string())
    }
    pub fn cancel_locked_prompt(&mut self) {}
    pub fn close_document(&mut self) {}
    pub fn set_visible(&mut self, _visible: bool) {}
    pub fn set_frame_logical(&mut self, _x: f64, _y: f64, _w: f64, _h: f64) -> bool {
        false
    }
    pub fn focus_host_view(&self) {}
    pub fn focus_pdf_view(&self) {}
    pub fn set_display_mode(&mut self, _mode: PdfDisplayMode) {}
    pub fn set_fit_mode(&mut self, _mode: PdfFitMode, _custom_scale: f32) {}
    pub fn sync_fit_for_current_page(&mut self) -> bool {
        false
    }
    pub fn scroll_fit_retry_at(&self) -> Option<std::time::Instant> {
        None
    }
    pub fn scale_factor(&self) -> f32 {
        1.0
    }
    pub fn zoom_by(&mut self, _factor: f32) -> Option<f32> {
        None
    }
    pub fn go_to_page(&mut self, _page_index: usize) {}
    pub fn next_page(&mut self) {}
    pub fn prev_page(&mut self) {}
    pub fn first_page(&mut self) {}
    pub fn last_page(&mut self) {}
    pub fn go_to_destination(&mut self, _dest: PdfDestinationPos) {}
    pub fn current_page_index(&self) -> usize {
        0
    }
    pub fn current_destination(&self) -> Option<PdfDestinationPos> {
        None
    }
    pub fn copy_selection(&self) -> bool {
        false
    }
    pub fn start_async_search(&mut self, _query: &str) {}
    pub fn cancel_search(&mut self) {}
    pub fn poll_search_snapshot(&mut self) -> PdfSearchSnapshot {
        PdfSearchSnapshot::default()
    }
    pub fn go_to_search_match(&mut self, _match_idx: usize) -> bool {
        false
    }
    pub fn take_page_changed_flag(&mut self) -> bool {
        false
    }
    pub fn take_scale_changed_flag(&mut self) -> bool {
        false
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// AppKit/PDFKit (`NSView` / `PDFView`) is not safe to mutate concurrently across
    /// Rust's parallel test worker threads. Serialize PDFKit tests within this binary.
    static PDFKIT_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Generates a minimal valid 1-page PDF containing ASCII text (no external tools required).
    fn minimal_ascii_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 16 Tf 72 720 Td ({text}) Tj ET");
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();

        offsets.push(pdf.len());
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets.push(pdf.len());
        pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        );
        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "5 0 obj\n<< /Length {} >>\nstream\n{stream}\nendstream\nendobj\n",
                stream.len()
            )
            .as_bytes(),
        );

        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
        for off in &offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                offsets.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn pdfkit_probe_opens_valid_pdf_searches_text_and_rejects_corrupted_file() {
        let _pdf_guard = PDFKIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let valid_path = std::env::temp_dir().join(format!("kkulpix_valid_{nanos}.pdf"));
        let corrupt_path = std::env::temp_dir().join(format!("kkulpix_corrupt_{nanos}.pdf"));

        std::fs::write(&valid_path, minimal_ascii_pdf("Hello KkulPix PDFKit")).unwrap();
        std::fs::write(&corrupt_path, b"not a valid pdf file at all").unwrap();

        // Corrupted file returns Err cleanly without crashing
        assert!(PdfDocumentProbe::open(&corrupt_path).is_err());

        // Valid PDF opens, extracts text, and finds search match
        let probe = PdfDocumentProbe::open(&valid_path).unwrap();
        assert!(!probe.is_locked());
        let info = probe.info();
        assert_eq!(info.page_count, 1);
        assert!(info.allows_copying);
        assert_eq!(info.text_layer_status, PdfTextLayerStatus::ConfirmedPresent);
        let txt = probe.page_text(0).unwrap();
        assert!(txt.contains("Hello KkulPix PDFKit"), "got: {txt}");
        let matches = probe.find_matches("kkulpix");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].page_index, 0);

        let _ = std::fs::remove_file(&valid_path);
        let _ = std::fs::remove_file(&corrupt_path);
    }

    #[test]
    fn pdfkit_probe_handles_scanned_no_text_toc_and_password_encrypted_pdfs() {
        let _pdf_guard = PDFKIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject, Bool};
        use objc2::msg_send;
        use objc2_foundation::{NSDictionary, NSString, NSURL};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();

        // 1. Scanned / image-only PDF (valid page with zero text operators)
        let scanned_path = std::env::temp_dir().join(format!("kkulpix_scanned_{nanos}.pdf"));
        let scanned_pdf = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >> endobj\n\
4 0 obj << /Length 25 >> stream\n0.9 0.9 0.8 rg 0 0 612 792 re f\nendstream endobj\n\
xref\n0 5\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n0000000199 00000 n \n\
trailer << /Size 5 /Root 1 0 R >>\nstartxref\n276\n%%EOF\n";
        std::fs::write(&scanned_path, scanned_pdf).unwrap();
        let scanned = PdfDocumentProbe::open(&scanned_path).unwrap();
        let scanned_info = scanned.info();
        assert_eq!(scanned_info.page_count, 1);
        assert_eq!(
            scanned_info.text_layer_status,
            PdfTextLayerStatus::ConfirmedAbsentAllPages,
            "1-page image-only scanned PDF must report ConfirmedAbsentAllPages"
        );
        assert!(scanned.find_matches("anything").is_empty());

        // 1b. Hybrid 49-page PDF where ONLY page 2 (index 1) has text (unsampled by step=2!)
        // Must report UnverifiedSampleEmpty (NOT ConfirmedAbsentAllPages!) and search MUST find
        // the 1 match on page index 1!
        let hybrid_path = std::env::temp_dir().join(format!("kkulpix_hybrid49_{nanos}.pdf"));
        {
            let total_pages = 49usize;
            let mut buf = Vec::new();
            buf.extend_from_slice(b"%PDF-1.4\n");
            let mut offs = Vec::new();
            // obj 1: Catalog, obj 2: Pages, obj 3: Font, obj 4: blank stream, obj 5: text stream
            // objs 6..(6+49): Page objects
            let kids: String = (0..total_pages)
                .map(|i| format!("{} 0 R", 6 + i))
                .collect::<Vec<_>>()
                .join(" ");
            let mut objects = vec![
                "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
                format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {total_pages} >>\nendobj\n"),
                "3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
                "4 0 obj\n<< /Length 25 >>\nstream\n0.9 0.9 0.8 rg 0 0 612 792 re f\nendstream\nendobj\n".to_string(),
                "5 0 obj\n<< /Length 42 >>\nstream\nBT /F1 14 Tf 48 720 Td (HybridPageTwoHit) Tj ET\nendstream\nendobj\n".to_string(),
            ];
            for p in 0..total_pages {
                let obj_num = 6 + p;
                let content_ref = if p == 1 { 5 } else { 4 };
                objects.push(format!(
                    "{obj_num} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_ref} 0 R >>\nendobj\n"
                ));
            }
            for o in &objects {
                offs.push(buf.len());
                buf.extend_from_slice(o.as_bytes());
            }
            let xref = buf.len();
            buf.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
            );
            for off in &offs {
                buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
            buf.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                    offs.len() + 1
                )
                .as_bytes(),
            );
            std::fs::write(&hybrid_path, buf).unwrap();
        }
        let hybrid = PdfDocumentProbe::open(&hybrid_path).unwrap();
        let hybrid_info = hybrid.info();
        assert_eq!(hybrid_info.page_count, 49);
        assert_eq!(
            hybrid_info.text_layer_status,
            PdfTextLayerStatus::UnverifiedSampleEmpty {
                sampled_pages: 24,
                total_pages: 49,
            },
            "49-page PDF with text only on unsampled page 2 must NOT be mislabeled as ConfirmedAbsentAllPages"
        );
        let hybrid_hits = hybrid.find_matches("HybridPageTwoHit");
        assert_eq!(hybrid_hits.len(), 1);
        assert_eq!(hybrid_hits[0].page_index, 1);
        let _ = std::fs::remove_file(&hybrid_path);

        // 2. Multi-page PDF with real CJK UTF-16BE TOC outline entries
        let toc_path = std::env::temp_dir().join(format!("kkulpix_toc_{nanos}.pdf"));
        fn utf16be_hex(s: &str) -> String {
            let mut hex = String::from("<FEFF");
            for u in s.encode_utf16() {
                hex.push_str(&format!("{u:04X}"));
            }
            hex.push('>');
            hex
        }
        let t1 = utf16be_hex("제1장 한글 목차");
        let t2 = utf16be_hex("第二章 日本語・中文");
        let mut toc_pdf = Vec::new();
        toc_pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        let objs = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R >>\nendobj\n".to_string(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n".to_string(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 9 0 R >>\nendobj\n".to_string(),
            "4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 10 0 R >>\nendobj\n".to_string(),
            "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
            "6 0 obj\n<< /Type /Outlines /First 7 0 R /Last 8 0 R /Count 2 >>\nendobj\n".to_string(),
            format!("7 0 obj\n<< /Title {t1} /Parent 6 0 R /Next 8 0 R /Dest [3 0 R /XYZ 48 720 0] >>\nendobj\n"),
            format!("8 0 obj\n<< /Title {t2} /Parent 6 0 R /Prev 7 0 R /Dest [4 0 R /XYZ 48 700 0] >>\nendobj\n"),
            "9 0 obj\n<< /Length 34 >>\nstream\nBT /F1 14 Tf 48 720 Td (PageOne) Tj ET\nendstream\nendobj\n".to_string(),
            "10 0 obj\n<< /Length 34 >>\nstream\nBT /F1 14 Tf 48 720 Td (PageTwo) Tj ET\nendstream\nendobj\n".to_string(),
        ];
        for o in &objs {
            offs.push(toc_pdf.len());
            toc_pdf.extend_from_slice(o.as_bytes());
        }
        let xref = toc_pdf.len();
        toc_pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes());
        for off in &offs {
            toc_pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        toc_pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offs.len() + 1
            )
            .as_bytes(),
        );
        std::fs::write(&toc_path, toc_pdf).unwrap();

        let toc_probe = PdfDocumentProbe::open(&toc_path).unwrap();
        let toc_info = toc_probe.info();
        assert_eq!(toc_info.page_count, 2);
        assert_eq!(toc_info.toc.len(), 2, "expected 2 CJK TOC entries, got {:?}", toc_info.toc);
        assert_eq!(toc_info.toc[0].title, "제1장 한글 목차");
        assert_eq!(toc_info.toc[0].page_index, Some(0));
        assert_eq!(toc_info.toc[1].title, "第二章 日本語・中文");
        assert_eq!(toc_info.toc[1].page_index, Some(1));

        // 3. Password-protected PDF: locked initially, wrong password fails, right password unlocks!
        let enc_path = std::env::temp_dir().join(format!("kkulpix_enc_{nanos}.pdf"));
        let doc_cls = AnyClass::get(c"PDFDocument").unwrap();
        let src_url = NSURL::fileURLWithPath(&NSString::from_str(toc_path.to_str().unwrap()));
        let dst_url = NSURL::fileURLWithPath(&NSString::from_str(enc_path.to_str().unwrap()));
        let alloc: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![doc_cls, alloc] };
        let raw_doc: Option<Retained<AnyObject>> =
            unsafe { msg_send![alloc, initWithURL: &*src_url] };
        let raw_doc = raw_doc.unwrap();
        let k_user = NSString::from_str("PDFDocumentUserPasswordOption");
        let k_owner = NSString::from_str("PDFDocumentOwnerPasswordOption");
        let v_user = NSString::from_str("secret_pw_42");
        let v_owner = NSString::from_str("owner_pw_99");
        let opts = NSDictionary::from_slices(&[&*k_user, &*k_owner], &[&*v_user, &*v_owner]);
        let wrote: Bool = unsafe { msg_send![&*raw_doc, writeToURL: &*dst_url, withOptions: &*opts] };
        assert!(wrote.as_bool(), "PDFDocument writeToURL with password options failed");

        let enc_probe = PdfDocumentProbe::open(&enc_path).unwrap();
        assert!(enc_probe.is_locked(), "encrypted PDF must open locked");
        assert!(!enc_probe.unlock("wrong_password"), "wrong password must fail");
        assert!(enc_probe.is_locked(), "still locked after wrong password");
        assert!(enc_probe.unlock("secret_pw_42"), "correct password must unlock");
        assert!(!enc_probe.is_locked(), "unlocked after right password");
        assert_eq!(enc_probe.info().page_count, 2);
        assert!(enc_probe.page_text(0).unwrap().contains("PageOne"));

        let _ = std::fs::remove_file(&scanned_path);
        let _ = std::fs::remove_file(&toc_path);
        let _ = std::fs::remove_file(&enc_path);
    }

    struct TestPdfPageSpec {
        media_w: f64,
        media_h: f64,
        crop_box: Option<[f64; 4]>,
        rotate: isize,
    }

    fn build_custom_pages_pdf(pages: &[TestPdfPageSpec]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        let total = pages.len();
        let kids: String = (0..total)
            .map(|i| format!("{} 0 R", 4 + i))
            .collect::<Vec<_>>()
            .join(" ");
        let mut objects = vec![
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
            format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {total} >>\nendobj\n"),
            "3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        ];
        for (i, spec) in pages.iter().enumerate() {
            let page_obj = 4 + i;
            let content_obj = 4 + total + i;
            let crop_str = match spec.crop_box {
                Some([x0, y0, x1, y1]) => format!(" /CropBox [{x0} {y0} {x1} {y1}]"),
                None => String::new(),
            };
            let rot_str = if spec.rotate != 0 {
                format!(" /Rotate {}", spec.rotate)
            } else {
                String::new()
            };
            objects.push(format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}]{crop_str}{rot_str} /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>\nendobj\n",
                spec.media_w, spec.media_h
            ));
        }
        for i in 0..total {
            let content_obj = 4 + total + i;
            let stream = format!("BT /F1 14 Tf 36 36 Td (Page {}) Tj ET", i + 1);
            objects.push(format!(
                "{content_obj} 0 obj\n<< /Length {} >>\nstream\n{stream}\nendstream\nendobj\n",
                stream.len()
            ));
        }
        for o in &objects {
            offs.push(buf.len());
            buf.extend_from_slice(o.as_bytes());
        }
        let xref = buf.len();
        buf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
        );
        for off in &offs {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offs.len() + 1
            )
            .as_bytes(),
        );
        buf
    }

    #[test]
    fn fit_scale_math_covers_portrait_landscape_rotation_sidebars_and_clamps() {
        // Unrotated portrait 440 x 540 inside 1280 x 748 (typical window minus top/bottom bars)
        let mh = 28.0;
        let mv = 25.5;
        for mode in [PdfFitMode::FitPage, PdfFitMode::FitWidth] {
            assert_eq!(
                compute_pdf_fit_scale(500.0, 748.0, 1e6, 2e6, 0, mode, 1.0, mh, mv),
                Some(PDF_MIN_FIT_SCALE)
            );
        }
        let s_fit_page = compute_pdf_fit_scale(
            1280.0,
            748.0,
            440.0,
            540.0,
            0,
            hv_core::PdfFitMode::FitPage,
            1.0,
            mh,
            mv,
        )
        .unwrap();
        // Height-limited: (748 - 25.5) / 540 = 1.33796...
        assert!(
            (s_fit_page - 1.338).abs() < 0.01,
            "expected ~1.338 FitPage for 440x540 in 1280x748, got {s_fit_page}"
        );

        let s_fit_width = compute_pdf_fit_scale(
            1280.0,
            748.0,
            440.0,
            540.0,
            0,
            hv_core::PdfFitMode::FitWidth,
            1.0,
            mh,
            mv,
        )
        .unwrap();
        // Width-limited: (1280 - 28) / 440 = 2.84545...
        assert!(
            (s_fit_width - 2.845).abs() < 0.01,
            "expected ~2.845 FitWidth for 440x540 in 1280x748, got {s_fit_width}"
        );

        // Rotation 90 / 270 / -90 swaps 440x540 -> visual 540x440 ONCE (no double rotation)
        assert_eq!(oriented_page_size(440.0, 540.0, 0), (440.0, 540.0));
        assert_eq!(oriented_page_size(440.0, 540.0, 90), (540.0, 440.0));
        assert_eq!(oriented_page_size(440.0, 540.0, 180), (440.0, 540.0));
        assert_eq!(oriented_page_size(440.0, 540.0, 270), (540.0, 440.0));
        assert_eq!(oriented_page_size(440.0, 540.0, -90), (540.0, 440.0));

        let s_rot90 = compute_pdf_fit_scale(
            1280.0,
            748.0,
            440.0,
            540.0,
            90,
            hv_core::PdfFitMode::FitPage,
            1.0,
            mh,
            mv,
        )
        .unwrap();
        // Height-limited on visual 540x440: (748 - 25.5) / 440 = 1.6420...
        assert!(
            (s_rot90 - 1.642).abs() < 0.01,
            "expected ~1.642 FitPage for 440x540 rot 90 in 1280x748, got {s_rot90}"
        );

        // Landscape 842 x 595 when both TOC + Search sidebars narrow canvas to 740 x 748
        let s_land_narrow = compute_pdf_fit_scale(
            740.0,
            748.0,
            842.0,
            595.0,
            0,
            hv_core::PdfFitMode::FitPage,
            1.0,
            mh,
            mv,
        )
        .unwrap();
        // Width-limited: (740 - 28) / 842 = 0.8456...
        assert!(
            (s_land_narrow - 0.846).abs() < 0.01,
            "expected ~0.846 FitPage for 842x595 in 740x748, got {s_land_narrow}"
        );

        // CustomZoom preserves user scale clamped to [0.25, 6.0]
        assert_eq!(
            compute_pdf_fit_scale(
                1280.0,
                748.0,
                440.0,
                540.0,
                0,
                hv_core::PdfFitMode::CustomZoom,
                1.75,
                mh,
                mv
            ),
            Some(1.75)
        );
        assert_eq!(
            compute_pdf_fit_scale(
                1280.0,
                748.0,
                440.0,
                540.0,
                0,
                hv_core::PdfFitMode::CustomZoom,
                9.5,
                mh,
                mv
            ),
            Some(PDF_MAX_SCALE)
        );
        assert_eq!(
            compute_pdf_fit_scale(
                1280.0,
                748.0,
                440.0,
                540.0,
                0,
                hv_core::PdfFitMode::CustomZoom,
                0.05,
                mh,
                mv
            ),
            Some(PDF_MIN_SCALE)
        );
        // Invalid viewport returns None
        assert_eq!(
            compute_pdf_fit_scale(
                0.0,
                748.0,
                440.0,
                540.0,
                0,
                hv_core::PdfFitMode::FitPage,
                1.0,
                mh,
                mv
            ),
            None
        );
    }

    #[test]
    fn native_pdf_controller_fit_page_matches_between_paged_and_continuous_scroll() {
        let _pdf_guard = PDFKIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use hv_core::{PdfDisplayMode, PdfFitMode};
        use std::sync::Arc;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pdf_path = std::env::temp_dir().join(format!("kkulpix_fit_portrait_{nanos}.pdf"));
        // Single-page portrait 440 x 540 pt (same dimensions as the Japanese vertical writing sample)
        std::fs::write(
            &pdf_path,
            build_custom_pages_pdf(&[TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            }]),
        )
        .unwrap();

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        match ctrl.open_url(&pdf_path) {
            PdfOpenOutcome::Opened(info) => assert_eq!(info.page_count, 1),
            other => panic!("expected Opened, got {other:?}"),
        }

        ctrl.set_display_mode(PdfDisplayMode::Paged);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        assert!(ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0));
        assert!(
            !ctrl.auto_scales_enabled(),
            "FitPage must manage scale explicitly rather than relying on PDFKit autoScales"
        );

        let paged_scale = ctrl.scale_factor();
        let (paged_rect, paged_view) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            (1.28..=1.40).contains(&paged_scale),
            "Paged + FitPage on 440x540 in 1280x748 should be ~134%, got {:.1}%",
            paged_scale * 100.0
        );
        assert!(
            paged_rect.origin.x >= -1.5
                && (paged_rect.origin.x + paged_rect.size.width) <= paged_view.size.width + 1.5
                && paged_rect.origin.y >= -1.5
                && (paged_rect.origin.y + paged_rect.size.height) <= paged_view.size.height + 1.5,
            "Paged + FitPage clipped page: rect={paged_rect:?} view={paged_view:?}"
        );

        // Switch to ContinuousScroll with FitPage still selected:
        // Previously jumped to ~286% (fit-width), clipping the bottom of the page.
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        let cont_scale = ctrl.scale_factor();
        let (cont_rect, cont_view) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            (paged_scale - cont_scale).abs() < 0.02,
            "ContinuousScroll + FitPage scale ({:.1}%) must match Paged + FitPage ({:.1}%)",
            cont_scale * 100.0,
            paged_scale * 100.0
        );
        assert!(
            cont_rect.origin.x >= -1.5
                && (cont_rect.origin.x + cont_rect.size.width) <= cont_view.size.width + 1.5
                && cont_rect.origin.y >= -1.5
                && (cont_rect.origin.y + cont_rect.size.height) <= cont_view.size.height + 1.5,
            "ContinuousScroll + FitPage clipped page: rect={cont_rect:?} view={cont_view:?}"
        );

        // FitWidth must still fit by width (~285% for 440pt wide in 1280pt viewport)
        ctrl.set_fit_mode(PdfFitMode::FitWidth, 1.0);
        let width_scale = ctrl.scale_factor();
        assert!(
            (2.75..=2.95).contains(&width_scale),
            "FitWidth on 440x540 in 1280x748 should be ~285%, got {:.1}%",
            width_scale * 100.0
        );

        // CustomZoom must preserve exact user scale across display-mode toggle and window resize
        ctrl.set_fit_mode(PdfFitMode::CustomZoom, 1.75);
        assert!((ctrl.scale_factor() - 1.75).abs() < 0.01);
        ctrl.set_display_mode(PdfDisplayMode::Paged);
        assert!((ctrl.scale_factor() - 1.75).abs() < 0.01);
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        assert!((ctrl.scale_factor() - 1.75).abs() < 0.01);
        ctrl.set_frame_logical(260.0, 42.0, 900.0, 620.0);
        assert!(
            (ctrl.scale_factor() - 1.75).abs() < 0.01,
            "CustomZoom must remain untouched after resize, got {:.3}",
            ctrl.scale_factor()
        );

        let poster_path = std::env::temp_dir().join(format!("kkulpix_fit_a0_{nanos}.pdf"));
        std::fs::write(
            &poster_path,
            build_custom_pages_pdf(&[TestPdfPageSpec {
                media_w: 2384.0,
                media_h: 3370.0,
                crop_box: None,
                rotate: 0,
            }]),
        )
        .unwrap();
        assert!(matches!(ctrl.open_url(&poster_path), PdfOpenOutcome::Opened(_)));
        ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        for mode in [PdfDisplayMode::Paged, PdfDisplayMode::ContinuousScroll] {
            ctrl.set_display_mode(mode);
            let scale = ctrl.scale_factor();
            let (rect, view) = ctrl.current_page_rect_in_view().unwrap();
            assert!((0.20..0.23).contains(&scale), "{mode:?}: {scale}");
            assert!(
                rect.origin.x >= -1.5
                    && rect.origin.x + rect.size.width <= view.size.width + 1.5
                    && rect.origin.y >= -1.5
                    && rect.origin.y + rect.size.height <= view.size.height + 1.5,
                "{mode:?} clipped A0 page: rect={rect:?} view={view:?}"
            );
        }
        let fit_scale = ctrl.scale_factor();
        assert_eq!(ctrl.zoom_by(1.0 / 1.15), None);
        assert_eq!(ctrl.scale_factor(), fit_scale);
        assert!(ctrl.zoom_by(1.15).is_some_and(|scale| scale > fit_scale));
        ctrl.set_frame_logical(0.0, 42.0, 500.0, 748.0);
        ctrl.set_fit_mode(PdfFitMode::FitWidth, 1.0);
        let (rect, view) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            rect.origin.x >= -1.5 && rect.origin.x + rect.size.width <= view.size.width + 1.5,
            "FitWidth clipped A0 page: rect={rect:?} view={view:?}"
        );
        ctrl.set_fit_mode(PdfFitMode::CustomZoom, 0.20);
        assert!((ctrl.scale_factor() - PDF_MIN_SCALE).abs() < 0.001);

        let _ = std::fs::remove_file(&poster_path);
        let _ = std::fs::remove_file(&pdf_path);
    }

    #[test]
    fn native_pdf_controller_mixed_orientation_rotated_cropbox_resize_and_bookmark_restore() {
        let _pdf_guard = PDFKIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use hv_core::{PdfDisplayMode, PdfFitMode};
        use std::sync::Arc;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pdf_path = std::env::temp_dir().join(format!("kkulpix_fit_mixed_{nanos}.pdf"));
        // 4 mixed pages:
        //   0: 440 x 540 portrait (rot 0)
        //   1: MediaBox 612x792, CropBox [50 60 490 600] (= 440x540), /Rotate 90 -> visual 540x440
        //   2: 842 x 595 landscape (rot 0)
        //   3: 440 x 540 portrait (rot 0)
        let bytes = build_custom_pages_pdf(&[
            TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            },
            TestPdfPageSpec {
                media_w: 612.0,
                media_h: 792.0,
                crop_box: Some([50.0, 60.0, 490.0, 600.0]),
                rotate: 90,
            },
            TestPdfPageSpec {
                media_w: 842.0,
                media_h: 595.0,
                crop_box: None,
                rotate: 0,
            },
            TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            },
        ]);
        std::fs::write(&pdf_path, bytes).unwrap();

        let assert_full_page_visible = |ctrl: &NativePdfController, ctx: &str| {
            let (r, v) = ctrl
                .current_page_rect_in_view()
                .expect("current_page_rect_in_view");
            assert!(
                r.origin.x >= -2.0
                    && (r.origin.x + r.size.width) <= v.size.width + 2.0
                    && r.size.width <= v.size.width + 1.0
                    && r.origin.y >= -2.0
                    && (r.origin.y + r.size.height) <= v.size.height + 2.0
                    && r.size.height <= v.size.height + 1.0,
                "{ctx}: page clipped! rect={r:?} view={v:?} scale={:.3}",
                ctrl.scale_factor()
            );
        };

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        match ctrl.open_url(&pdf_path) {
            PdfOpenOutcome::Opened(info) => assert_eq!(info.page_count, 4),
            other => panic!("expected Opened, got {other:?}"),
        }

        // 1. Cold open + bookmark restore BEFORE first real frame arrives
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        ctrl.go_to_destination(PdfDestinationPos {
            page_index: 2,
            x: 40.0,
            y: 500.0,
        });
        assert!(ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0));
        assert_eq!(ctrl.current_page_index(), 2, "bookmark page 2 must be restored");
        assert!(
            (1.18..=1.25).contains(&ctrl.scale_factor()),
            "page 2 (842x595) in 1280x748 should be ~121%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "bookmark restore p2");

        // 2. Continuous scroll page-by-page navigation across mixed portrait/rotated/landscape
        ctrl.first_page();
        assert_eq!(ctrl.current_page_index(), 0);
        assert!(
            (1.30..=1.38).contains(&ctrl.scale_factor()),
            "p0 (440x540) expected ~134%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p0");

        ctrl.next_page();
        assert_eq!(ctrl.current_page_index(), 1);
        assert!(
            (1.60..=1.68).contains(&ctrl.scale_factor()),
            "p1 (CropBox 440x540 + /Rotate 90 -> visual 540x440) expected ~164%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p1 rotated 90");

        ctrl.next_page();
        assert_eq!(ctrl.current_page_index(), 2);
        assert!(
            (1.18..=1.25).contains(&ctrl.scale_factor()),
            "p2 (842x595 landscape) expected ~121%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p2 landscape");

        ctrl.next_page();
        assert_eq!(ctrl.current_page_index(), 3);
        assert!(
            (1.30..=1.38).contains(&ctrl.scale_factor()),
            "p3 (440x540 last page) expected ~134%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p3 last page");

        // 3. Toggle ContinuousScroll -> Paged -> ContinuousScroll on LAST page (page 3)
        // Must stay on page 3 without jumping back to page 2!
        ctrl.set_display_mode(PdfDisplayMode::Paged);
        assert_eq!(ctrl.current_page_index(), 3);
        assert_full_page_visible(&ctrl, "paged p3 after toggle");
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        assert_eq!(ctrl.current_page_index(), 3);
        assert_full_page_visible(&ctrl, "continuous p3 after toggle back");

        // 4. Anti-oscillation: repeated sync_fit_for_current_page() must be a no-op
        ctrl.set_visible(true);
        ctrl.prev_page();
        assert_eq!(ctrl.current_page_index(), 2);
        let stable_scale = ctrl.scale_factor();
        assert!(
            !ctrl.sync_fit_for_current_page(),
            "sync_fit_for_current_page must be a no-op when already fitted"
        );
        assert_eq!(ctrl.current_page_index(), 2);
        assert!((ctrl.scale_factor() - stable_scale).abs() < 0.001);
        assert!(
            !ctrl.take_page_changed_flag() && !ctrl.take_scale_changed_flag(),
            "programmatic fit updates must not echo notification flags"
        );

        // 5. Window resize & TOC/Search sidebar width changes across rotated p1 and landscape p2
        for page_idx in [1usize, 2usize] {
            ctrl.go_to_page(page_idx);
            assert_eq!(ctrl.current_page_index(), page_idx);
            for (x, w, h, label) in [
                (260.0, 1020.0, 748.0, "TOC open"),
                (260.0, 740.0, 748.0, "TOC+Search open"),
                (0.0, 500.0, 748.0, "narrow window"),
                (0.0, 1280.0, 460.0, "short window"),
                (0.0, 1280.0, 748.0, "restored full"),
            ] {
                assert!(ctrl.set_frame_logical(x, 42.0, w, h));
                assert_eq!(
                    ctrl.current_page_index(),
                    page_idx,
                    "page drifted during resize ({label})"
                );
                assert_full_page_visible(&ctrl, &format!("p{page_idx} {label}"));
                // Calling set_frame_logical again with the exact same frame must be a no-op (no loop!)
                assert!(
                    !ctrl.set_frame_logical(x, 42.0, w, h),
                    "repeated set_frame_logical must not loop ({label})"
                );
            }
        }

        let _ = std::fs::remove_file(&pdf_path);
    }

    #[test]
    fn native_pdf_controller_scroll_page_change_fit_width_and_search_match_on_mixed_pages() {
        let _pdf_guard = PDFKIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use hv_core::{PdfDisplayMode, PdfFitMode};
        use std::sync::Arc;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pdf_path = std::env::temp_dir().join(format!("kkulpix_fit_scroll_fw_{nanos}.pdf"));
        let bytes = build_custom_pages_pdf(&[
            TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            },
            TestPdfPageSpec {
                media_w: 612.0,
                media_h: 792.0,
                crop_box: Some([50.0, 60.0, 490.0, 600.0]),
                rotate: 90,
            },
            TestPdfPageSpec {
                media_w: 842.0,
                media_h: 595.0,
                crop_box: None,
                rotate: 0,
            },
        ]);
        std::fs::write(&pdf_path, bytes).unwrap();

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        match ctrl.open_url(&pdf_path) {
            PdfOpenOutcome::Opened(info) => assert_eq!(info.page_count, 3),
            other => panic!("expected Opened, got {other:?}"),
        }

        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        assert!(ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0));
        ctrl.set_visible(true);
        assert_eq!(ctrl.current_page_index(), 0);
        assert!((1.30..=1.38).contains(&ctrl.scale_factor()));

        // Simulate user scrolling in ContinuousScroll directly onto rotated Page 1 (540x440)
        // followed by UserEvent::PdfUpdate calling sync_fit_for_current_page().
        ctrl.simulate_raw_scroll_to_page(1);
        assert_eq!(ctrl.current_page_index(), 1);
        assert!(
            ctrl.sync_fit_for_current_page(),
            "scrolling onto a differently sized page must update FitPage scale"
        );
        assert_eq!(
            ctrl.current_page_index(),
            1,
            "scale update on scroll must not bounce back to page 0"
        );
        assert!(
            (1.60..=1.68).contains(&ctrl.scale_factor()),
            "expected ~164% on rotated p1, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert!(
            !ctrl.sync_fit_for_current_page(),
            "second sync_fit_for_current_page must be a no-op (zero oscillation)"
        );

        ctrl.simulate_raw_scroll_to_page(0);
        assert_eq!(ctrl.current_page_index(), 0);
        if !ctrl.sync_fit_for_current_page() {
            let retry_at = ctrl
                .scroll_fit_retry_at()
                .expect("reverse scroll fit must be retried");
            std::thread::sleep(retry_at.saturating_duration_since(std::time::Instant::now()));
            assert!(
                ctrl.sync_fit_for_current_page(),
                "the deferred fit must update the reverse scroll page"
            );
        }
        assert_eq!(ctrl.current_page_index(), 0);
        assert!((1.30..=1.38).contains(&ctrl.scale_factor()));
        assert_eq!(ctrl.scroll_fit_retry_at(), None);

        // A page-change notification under a modal must defer the fit until the view is shown.
        let previous_scale = ctrl.scale_factor();
        ctrl.set_visible(false);
        ctrl.simulate_raw_scroll_to_page(2);
        assert!(!ctrl.sync_fit_for_current_page());
        assert_eq!(ctrl.scale_factor(), previous_scale);
        assert_eq!(ctrl.scroll_fit_retry_at(), None);
        ctrl.set_visible(true);
        assert!(ctrl.scroll_fit_retry_at().is_some());
        assert!(ctrl.sync_fit_for_current_page());
        assert_eq!(ctrl.current_page_index(), 2);
        assert!(
            (1.18..=1.25).contains(&ctrl.scale_factor()),
            "expected ~121% on landscape p2, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert!(!ctrl.sync_fit_for_current_page());

        ctrl.set_visible(false);
        ctrl.simulate_raw_scroll_to_page(1);
        assert!(!ctrl.sync_fit_for_current_page());
        ctrl.set_display_mode(PdfDisplayMode::Paged);
        ctrl.set_visible(true);
        assert_eq!(ctrl.scroll_fit_retry_at(), None);
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        ctrl.go_to_page(2);

        // FitWidth across all 3 mixed pages in ContinuousScroll:
        //   p0 (440 wide) -> (1280-28)/440 ~= 2.845
        //   p1 (540 visual wide) -> (1280-28)/540 ~= 2.319
        //   p2 (842 wide) -> (1280-28)/842 ~= 1.487
        ctrl.set_fit_mode(PdfFitMode::FitWidth, 1.0);
        assert!(
            (1.44..=1.54).contains(&ctrl.scale_factor()),
            "FitWidth on p2 (842pt) expected ~149%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        ctrl.go_to_page(1);
        assert!(
            (2.26..=2.38).contains(&ctrl.scale_factor()),
            "FitWidth on rotated p1 (540pt) expected ~232%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        ctrl.go_to_page(0);
        assert!(
            (2.78..=2.92).contains(&ctrl.scale_factor()),
            "FitWidth on p0 (440pt) expected ~285%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );

        // Switching back from FitWidth -> FitPage must cleanly frame p0 top-to-bottom
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        assert!((1.30..=1.38).contains(&ctrl.scale_factor()));
        let (r, v) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            r.origin.y >= -2.0 && (r.origin.y + r.size.height) <= v.size.height + 2.0,
            "FitWidth -> FitPage clipped vertically: rect={r:?} view={v:?}"
        );

        let _ = std::fs::remove_file(&pdf_path);
    }
}
