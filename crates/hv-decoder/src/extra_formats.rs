//! Specialized decoders for SVG, PSD, JXL (pure Rust fallback), EXR/HDR ACES tone-mapping,
//! and Clip Studio Paint (`.clip`) composite preview extraction via system `libsqlite3`.

use crate::{DecodeBudget, DecodeError};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum embedded PNG preview size extracted from a `.clip` SQLite database (64 MiB).
pub const MAX_CLIP_PREVIEW_BYTES: usize = 64 * 1024 * 1024;
/// Maximum nesting depth for embedded `data:image/svg+xml` sub-SVGs.
pub const MAX_SVG_NESTING_DEPTH: usize = 8;

/// Checks if bytes look like a Clip Studio Paint (`.clip`) container (`CSFCHUNK`).
pub fn is_clip(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && &bytes[..8] == b"CSFCHUNK"
}

/// Checks if bytes look like a Photoshop `.psd` file (`8BPS`).
pub fn is_psd(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && &bytes[..4] == b"8BPS"
}

/// Parses width and height from a standard PSD header (`8BPS`, bytes 14..22) without decoding pixels.
pub fn peek_psd_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 26 || &bytes[..4] != b"8BPS" {
        return None;
    }
    let height = u32::from_be_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    let width = u32::from_be_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
    Some((width, height))
}

/// Checks if bytes look like a JPEG XL codestream or ISOBMFF JXL container.
pub fn is_jxl(bytes: &[u8]) -> bool {
    (bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0x0A)
        || (bytes.len() >= 12
            && &bytes[..12] == b"\x00\x00\x00\x0CJXL \x0D\x0A\x87\x0A")
}

/// Checks if bytes look like an OpenEXR file.
pub fn is_exr(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0] == 0x76 && bytes[1] == 0x2F && bytes[2] == 0x31 && bytes[3] == 0x01
}

/// Checks if bytes look like a Radiance HDR (`.hdr`) file.
pub fn is_hdr(bytes: &[u8]) -> bool {
    bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE")
}

/// Checks if bytes look like an SVG (plain XML/SVG or gzip-compressed SVGZ).
pub fn is_svg(bytes: &[u8], ext: Option<&str>) -> bool {
    if matches!(ext, Some(e) if e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz")) {
        return true;
    }
    let sample_len = bytes.len().min(512);
    let prefix = std::str::from_utf8(&bytes[..sample_len]).unwrap_or("");
    let trimmed = prefix.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg")
        || (trimmed.starts_with("<?xml") && prefix.contains("<svg"))
}

/// Shared cumulative XML decompression budget and nesting depth guard across the top-level
/// SVG/SVGZ document and all embedded `data:` sub-SVGs.
struct SvgBudgetTracker {
    max_xml_bytes: usize,
    remaining_xml_bytes: AtomicUsize,
    depth: AtomicUsize,
    exceeded: AtomicBool,
    exceeded_reason: Mutex<Option<String>>,
}

struct DepthGuard<'a> {
    depth: &'a AtomicUsize,
}

impl Drop for DepthGuard<'_> {
    fn drop(&mut self) {
        self.depth.fetch_sub(1, Ordering::AcqRel);
    }
}

impl SvgBudgetTracker {
    fn new(max_xml_bytes: usize) -> Self {
        Self {
            max_xml_bytes,
            remaining_xml_bytes: AtomicUsize::new(max_xml_bytes),
            depth: AtomicUsize::new(0),
            exceeded: AtomicBool::new(false),
            exceeded_reason: Mutex::new(None),
        }
    }

    fn is_exceeded(&self) -> bool {
        self.exceeded.load(Ordering::Acquire)
    }

    fn record_exceeded(&self, reason: String) {
        self.exceeded.store(true, Ordering::Release);
        if let Ok(mut guard) = self.exceeded_reason.lock()
            && guard.is_none()
        {
            *guard = Some(reason);
        }
    }

    fn take_exceeded_reason(&self) -> Option<String> {
        if !self.is_exceeded() {
            return None;
        }
        self.exceeded_reason
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
            .or_else(|| {
                Some(format!(
                    "cumulative SVG XML budget exceeded ({} bytes)",
                    self.max_xml_bytes
                ))
            })
    }

    fn reserve_bytes(&self, amount: usize, context: &str) -> Result<(), DecodeError> {
        let res = self
            .remaining_xml_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |rem| {
                rem.checked_sub(amount)
            });
        match res {
            Ok(_) => Ok(()),
            Err(rem) => {
                let reason = format!(
                    "{context} ({amount} bytes) exceeds remaining cumulative SVG XML budget ({rem} of {} bytes)",
                    self.max_xml_bytes
                );
                self.record_exceeded(reason.clone());
                Err(DecodeError::BudgetExceeded(reason))
            }
        }
    }

    /// Decompresses gzip-encoded SVGZ with the remaining cumulative XML byte cap,
    /// or validates plain SVG length against the remaining cap, BEFORE passing XML to `usvg`.
    fn consume_xml<'a>(&self, bytes: &'a [u8], context: &str) -> Result<Cow<'a, [u8]>, DecodeError> {
        use flate2::read::GzDecoder;
        use std::io::Read;

        if self.is_exceeded() {
            return Err(DecodeError::BudgetExceeded(
                self.take_exceeded_reason()
                    .unwrap_or_else(|| "SVG XML budget exceeded".to_string()),
            ));
        }

        let remaining = self.remaining_xml_bytes.load(Ordering::Acquire);
        let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B;
        if is_gzip {
            let mut decoder = GzDecoder::new(bytes).take((remaining as u64).saturating_add(1));
            let mut xml = Vec::new();
            decoder
                .read_to_end(&mut xml)
                .map_err(|e| DecodeError::DecodeFailed(format!("SVGZ decompress error: {e}")))?;
            if xml.len() > remaining {
                let reason = format!(
                    "decompressed {context} exceeds remaining cumulative SVG XML budget ({remaining} of {} bytes)",
                    self.max_xml_bytes
                );
                self.record_exceeded(reason.clone());
                return Err(DecodeError::BudgetExceeded(reason));
            }
            self.reserve_bytes(xml.len(), context)?;
            Ok(Cow::Owned(xml))
        } else {
            if bytes.len() > remaining {
                let reason = format!(
                    "{context} ({} bytes) exceeds remaining cumulative SVG XML budget ({remaining} of {} bytes)",
                    bytes.len(),
                    self.max_xml_bytes
                );
                self.record_exceeded(reason.clone());
                return Err(DecodeError::BudgetExceeded(reason));
            }
            self.reserve_bytes(bytes.len(), context)?;
            Ok(Cow::Borrowed(bytes))
        }
    }

    /// Consumes XML within the shared budget and validates that the resulting bytes are strictly
    /// valid UTF-8 so callers only ever invoke `usvg::Tree::from_str` (never `from_data`, which
    /// could perform an unbounded second gzip decompression outside `SvgBudgetTracker`).
    fn consume_xml_utf8<'a>(
        &self,
        bytes: &'a [u8],
        context: &str,
    ) -> Result<Cow<'a, str>, DecodeError> {
        let xml = self.consume_xml(bytes, context)?;
        match xml {
            Cow::Borrowed(slice) => std::str::from_utf8(slice)
                .map(Cow::Borrowed)
                .map_err(|e| DecodeError::DecodeFailed(format!("{context} is not valid UTF-8: {e}"))),
            Cow::Owned(vec) => String::from_utf8(vec)
                .map(Cow::Owned)
                .map_err(|e| DecodeError::DecodeFailed(format!("{context} is not valid UTF-8: {e}"))),
        }
    }
}

fn sniff_raster_image_kind(data: Arc<Vec<u8>>) -> Option<resvg::usvg::ImageKind> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(resvg::usvg::ImageKind::JPEG(data));
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(resvg::usvg::ImageKind::PNG(data));
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some(resvg::usvg::ImageKind::GIF(data));
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some(resvg::usvg::ImageKind::WEBP(data));
    }
    None
}

fn load_bounded_sub_svg(
    data: &[u8],
    opts: &resvg::usvg::Options,
    tracker: &SvgBudgetTracker,
) -> Option<resvg::usvg::ImageKind> {
    if tracker.is_exceeded() {
        return None;
    }

    let new_depth = tracker.depth.fetch_add(1, Ordering::AcqRel) + 1;
    let _depth_guard = DepthGuard {
        depth: &tracker.depth,
    };
    if new_depth > MAX_SVG_NESTING_DEPTH {
        tracker.record_exceeded(format!(
            "nested SVG depth {new_depth} exceeds limit of {MAX_SVG_NESTING_DEPTH}"
        ));
        return None;
    }

    let xml = match tracker.consume_xml_utf8(data, "embedded SVG XML") {
        Ok(xml) => xml,
        Err(_) => return None,
    };

    let tree = resvg::usvg::Tree::from_str(&xml, opts).ok()?;
    if tracker.is_exceeded() {
        return None;
    }
    Some(resvg::usvg::ImageKind::SVG(tree))
}

/// Decodes SVG / SVGZ into crisp Retina-ready RGBA8 via `resvg`.
/// Enforces a single shared cumulative XML size cap (`budget.max_svg_xml_bytes`) and finite
/// nesting depth (`MAX_SVG_NESTING_DEPTH`) across the top-level SVG and all embedded `data:`
/// sub-SVGs, validates UTF-8 before passing XML to `usvg::Tree::from_str` (never `from_data`),
/// blocks all external/local filesystem `<image href="...">` lookups while preserving
/// embedded `data:` URI raster and SVG images, and validates output pixmap dimensions against `budget`.
pub fn decode_svg(
    bytes: &[u8],
    budget: DecodeBudget,
    target_max_edge: Option<u32>,
) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let tracker = Arc::new(SvgBudgetTracker::new(budget.max_svg_xml_bytes));
    let xml = tracker.consume_xml_utf8(bytes, "top-level SVG XML")?;

    static FONT_DB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    let fontdb = FONT_DB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    });

    let mut options = resvg::usvg::Options {
        fontdb: Arc::clone(fontdb),
        ..Default::default()
    };
    // Security: never read arbitrary local/external files referenced by SVG `<image href="..."/>`.
    options.image_href_resolver.resolve_string = Box::new(|_href, _opts| None);

    // Security: enforce shared cumulative XML budget & finite nesting depth on embedded `data:`
    // sub-SVGs while still supporting normal embedded raster (`png`/`jpeg`/`gif`/`webp`) and SVG.
    let data_tracker = Arc::clone(&tracker);
    options.image_href_resolver.resolve_data = Box::new(move |mime, data, opts| {
        if data_tracker.is_exceeded() {
            return None;
        }
        let media_type = mime
            .split(';')
            .next()
            .unwrap_or(mime)
            .trim()
            .to_ascii_lowercase();
        match media_type.as_str() {
            "image/jpg" | "image/jpeg" => Some(resvg::usvg::ImageKind::JPEG(data)),
            "image/png" => Some(resvg::usvg::ImageKind::PNG(data)),
            "image/gif" => Some(resvg::usvg::ImageKind::GIF(data)),
            "image/webp" => Some(resvg::usvg::ImageKind::WEBP(data)),
            "image/svg+xml" => load_bounded_sub_svg(&data, opts, &data_tracker),
            "text/plain" | "" => {
                if let Some(raster) = sniff_raster_image_kind(Arc::clone(&data)) {
                    Some(raster)
                } else {
                    load_bounded_sub_svg(&data, opts, &data_tracker)
                }
            }
            _ => None,
        }
    });

    let tree_result = resvg::usvg::Tree::from_str(&xml, &options);
    if let Some(reason) = tracker.take_exceeded_reason() {
        return Err(DecodeError::BudgetExceeded(reason));
    }
    let tree =
        tree_result.map_err(|e| DecodeError::DecodeFailed(format!("SVG parse error: {e}")))?;

    let sz = tree.size();
    let src_w = sz.width().max(1.0);
    let src_h = sz.height().max(1.0);

    let max_dim_u32 = budget.max_dimension.clamp(1, 4096);
    let max_dim = max_dim_u32 as f32;
    let target_max = match target_max_edge {
        Some(edge) => (edge.max(16) as f32).min(max_dim),
        None => {
            if src_w.max(src_h) < 1024.0 {
                2048.0_f32.min(max_dim)
            } else {
                src_w.max(src_h).min(max_dim)
            }
        }
    };
    let scale = target_max / src_w.max(src_h);
    let out_w = ((src_w * scale).round() as u32).clamp(1, max_dim_u32);
    let out_h = ((src_h * scale).round() as u32).clamp(1, max_dim_u32);

    budget.validate_dimensions(out_w, out_h)?;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(out_w, out_h)
        .ok_or_else(|| DecodeError::DecodeFailed("failed to allocate SVG pixmap".to_string()))?;

    let transform = resvg::tiny_skia::Transform::from_scale(
        out_w as f32 / src_w,
        out_h as f32 / src_h,
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny-skia renders premultiplied RGBA; convert to straight RGBA8
    let mut rgba = pixmap.take();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = a as u32;
            px[0] = (((px[0] as u32) * 255 + af / 2) / af).min(255) as u8;
            px[1] = (((px[1] as u32) * 255 + af / 2) / af).min(255) as u8;
            px[2] = (((px[2] as u32) * 255 + af / 2) / af).min(255) as u8;
        }
    }

    Ok((out_w, out_h, rgba))
}

/// Decodes Photoshop `.psd` composite image via pure-Rust `psd` crate, validating header
/// dimensions against `budget` first and isolating panics inside `catch_unwind`.
pub fn decode_psd(bytes: &[u8], budget: DecodeBudget) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    if let Some((w, h)) = peek_psd_dimensions(bytes) {
        budget.validate_dimensions(w, h)?;
    }

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let psd = psd::Psd::from_bytes(bytes)
            .map_err(|e| DecodeError::DecodeFailed(format!("PSD decode error: {e}")))?;
        let w = psd.width();
        let h = psd.height();
        budget.validate_dimensions(w, h)?;
        let rgba = psd.rgba();
        Ok::<(u32, u32, Vec<u8>), DecodeError>((w, h, rgba))
    }));

    match caught {
        Ok(res) => res,
        Err(_) => Err(DecodeError::DecodeFailed(
            "PSD parser panicked on malformed input".to_string(),
        )),
    }
}

/// Pure-Rust JPEG XL fallback decoder via `jxl-oxide`.
/// Attaches an `AllocTracker` limit from initialization, incrementally parses ONLY the header
/// first to enforce `DecodeBudget` before feeding remaining codestream bytes or rendering.
pub fn decode_jxl_rust(
    bytes: &[u8],
    budget: DecodeBudget,
) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    use jxl_oxide::{AllocTracker, InitializeResult, JxlImage};

    // f32 RGBA framebuffers take 4× RGBA8 bytes; attach tracker from initialization.
    let tracker_limit = budget.max_rgba_bytes.saturating_mul(4);
    let tracker = AllocTracker::with_limit(tracker_limit);
    let mut uninit = JxlImage::builder().alloc_tracker(tracker).build_uninit();

    // Feed small chunks until the JXL header is parsed so we validate dimensions BEFORE
    // feeding the entire frame payload or allocating full frame buffers.
    const HEADER_CHUNK: usize = 4096;
    let mut offset = 0usize;
    let mut image = loop {
        if offset >= bytes.len() {
            return Err(DecodeError::DecodeFailed(
                "JXL input ended before image header".to_string(),
            ));
        }
        let end = (offset + HEADER_CHUNK).min(bytes.len());
        uninit.feed_bytes(&bytes[offset..end]).map_err(|e| {
            let msg = e.to_string();
            if msg.to_ascii_lowercase().contains("memory")
                || msg.to_ascii_lowercase().contains("alloc")
            {
                DecodeError::BudgetExceeded(format!("JXL alloc limit: {msg}"))
            } else {
                DecodeError::DecodeFailed(format!("JXL feed error: {msg}"))
            }
        })?;
        offset = end;
        match uninit.try_init() {
            Ok(InitializeResult::NeedMoreData(next)) => {
                uninit = next;
            }
            Ok(InitializeResult::Initialized(img)) => break img,
            Err(e) => {
                let msg = e.to_string();
                if msg.to_ascii_lowercase().contains("memory")
                    || msg.to_ascii_lowercase().contains("alloc")
                {
                    return Err(DecodeError::BudgetExceeded(format!("JXL alloc limit: {msg}")));
                }
                return Err(DecodeError::DecodeFailed(format!("JXL header error: {msg}")));
            }
        }
    };

    let header = image.image_header();
    let w = header.size.width;
    let h = header.size.height;
    let rgba_bytes = budget.validate_dimensions(w, h)?;

    // Feed remaining codestream bytes only after header dimensions pass `DecodeBudget`.
    if offset < bytes.len() {
        image.feed_bytes(&bytes[offset..]).map_err(|e| {
            let msg = e.to_string();
            if msg.to_ascii_lowercase().contains("memory")
                || msg.to_ascii_lowercase().contains("alloc")
            {
                DecodeError::BudgetExceeded(format!("JXL alloc limit: {msg}"))
            } else {
                DecodeError::DecodeFailed(format!("JXL feed error: {msg}"))
            }
        })?;
    }

    let render = image.render_frame(0).map_err(|e| {
        let msg = e.to_string();
        if msg.to_ascii_lowercase().contains("memory")
            || msg.to_ascii_lowercase().contains("alloc")
        {
            DecodeError::BudgetExceeded(format!("JXL render alloc limit: {msg}"))
        } else {
            DecodeError::DecodeFailed(format!("JXL render error: {msg}"))
        }
    })?;

    let fb = render.image_all_channels();
    let rw = fb.width() as u32;
    let rh = fb.height() as u32;
    let _ = budget.validate_dimensions(rw, rh)?;
    let channels = fb.channels();
    let buf = fb.buf();

    let mut rgba = Vec::with_capacity(rgba_bytes);
    for px in buf.chunks_exact(channels) {
        let (r, g, b, a) = match channels {
            1 => (px[0], px[0], px[0], 1.0),
            2 => (px[0], px[0], px[0], px[1]),
            3 => (px[0], px[1], px[2], 1.0),
            _ => (px[0], px[1], px[2], px[3]),
        };
        rgba.push(float_srgb_to_u8(r));
        rgba.push(float_srgb_to_u8(g));
        rgba.push(float_srgb_to_u8(b));
        rgba.push((a.clamp(0.0, 1.0) * 255.0).round() as u8);
    }

    Ok((rw, rh, rgba))
}

/// Converts floating-point linear HDR pixels (from OpenEXR / Radiance HDR) into
/// natural-looking sRGB RGBA8 using ACES filmic tone mapping.
pub fn tonemap_hdr_to_rgba8(dynamic: image::DynamicImage) -> (u32, u32, Vec<u8>) {
    let rgba32f = dynamic.into_rgba32f();
    let (w, h) = rgba32f.dimensions();
    let raw = rgba32f.into_raw();
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);

    for px in raw.as_chunks::<4>().0 {
        let r = linear_to_srgb_u8(aces_filmic(px[0].max(0.0)));
        let g = linear_to_srgb_u8(aces_filmic(px[1].max(0.0)));
        let b = linear_to_srgb_u8(aces_filmic(px[2].max(0.0)));
        let a = (px[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        out.extend_from_slice(&[r, g, b, a]);
    }
    (w, h, out)
}

#[inline]
fn aces_filmic(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
}

#[inline]
fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn float_srgb_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(target_os = "macos")]
mod sqlite_ffi {
    use std::ffi::{c_char, c_int, c_uchar, c_void};

    pub const SQLITE_OK: c_int = 0;
    pub const SQLITE_ROW: c_int = 100;
    pub const SQLITE_OPEN_READONLY: c_int = 0x00000001;
    pub const SQLITE_OPEN_MEMORY: c_int = 0x00000080;
    pub const SQLITE_DESERIALIZE_READONLY: u32 = 4;

    #[repr(C)]
    pub struct Sqlite3 {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub struct Sqlite3Stmt {
        _private: [u8; 0],
    }

    #[link(name = "sqlite3")]
    unsafe extern "C" {
        pub fn sqlite3_open_v2(
            filename: *const c_char,
            pp_db: *mut *mut Sqlite3,
            flags: c_int,
            z_vfs: *const c_char,
        ) -> c_int;
        pub fn sqlite3_deserialize(
            db: *mut Sqlite3,
            z_schema: *const c_char,
            p_data: *mut c_uchar,
            sz_db: i64,
            sz_buf: i64,
            m_flags: u32,
        ) -> c_int;
        pub fn sqlite3_prepare_v2(
            db: *mut Sqlite3,
            z_sql: *const c_char,
            n_byte: c_int,
            pp_stmt: *mut *mut Sqlite3Stmt,
            pz_tail: *mut *const c_char,
        ) -> c_int;
        pub fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
        pub fn sqlite3_column_blob(stmt: *mut Sqlite3Stmt, i_col: c_int) -> *const c_void;
        pub fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, i_col: c_int) -> c_int;
        pub fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
        pub fn sqlite3_close(db: *mut Sqlite3) -> c_int;
    }

    /// RAII guard for a `sqlite3*` handle; unconditionally calls `sqlite3_close` on drop
    /// if the handle is non-null (even when `sqlite3_open_v2` returned an error).
    pub struct SqliteDbGuard {
        raw: *mut Sqlite3,
    }

    impl SqliteDbGuard {
        pub fn open_v2(filename: &std::ffi::CStr, flags: c_int) -> Result<Self, c_int> {
            let mut db: *mut Sqlite3 = std::ptr::null_mut();
            let rc = unsafe { sqlite3_open_v2(filename.as_ptr(), &mut db, flags, std::ptr::null()) };
            // Construct RAII guard immediately so even a failed open with non-null `db` is closed!
            let guard = Self { raw: db };
            if rc != SQLITE_OK || guard.raw.is_null() {
                drop(guard);
                return Err(rc);
            }
            Ok(guard)
        }

        pub fn as_ptr(&self) -> *mut Sqlite3 {
            self.raw
        }
    }

    impl Drop for SqliteDbGuard {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                unsafe {
                    sqlite3_close(self.raw);
                }
                self.raw = std::ptr::null_mut();
            }
        }
    }

    /// RAII guard for a `sqlite3_stmt*` prepared statement.
    pub struct SqliteStmtGuard {
        raw: *mut Sqlite3Stmt,
    }

    impl SqliteStmtGuard {
        pub fn prepare(db: &SqliteDbGuard, sql: &std::ffi::CStr) -> Result<Self, c_int> {
            let mut stmt: *mut Sqlite3Stmt = std::ptr::null_mut();
            let rc = unsafe {
                sqlite3_prepare_v2(db.as_ptr(), sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
            };
            let guard = Self { raw: stmt };
            if rc != SQLITE_OK || guard.raw.is_null() {
                drop(guard);
                return Err(rc);
            }
            Ok(guard)
        }

        pub fn as_ptr(&self) -> *mut Sqlite3Stmt {
            self.raw
        }
    }

    impl Drop for SqliteStmtGuard {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                unsafe {
                    sqlite3_finalize(self.raw);
                }
                self.raw = std::ptr::null_mut();
            }
        }
    }
}

/// Extracts the embedded high-resolution composite PNG preview from a Clip Studio Paint (`.clip`) file.
/// `.clip` files embed a SQLite3 database (`CanvasPreview.ImageData`) inside a `CSFCHUNK` container.
#[cfg(target_os = "macos")]
pub fn extract_clip_preview_png(bytes: &[u8]) -> Result<Vec<u8>, DecodeError> {
    use sqlite_ffi::*;
    use std::ffi::c_uchar;

    const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
    let offset = bytes
        .windows(SQLITE_MAGIC.len())
        .position(|w| w == SQLITE_MAGIC)
        .ok_or_else(|| {
            DecodeError::DecodeFailed("No SQLite database found in .clip file".to_string())
        })?;

    let sqlite_slice = &bytes[offset..];
    let db_len = sqlite_slice.len() as i64;

    let db = SqliteDbGuard::open_v2(c":memory:", SQLITE_OPEN_READONLY | SQLITE_OPEN_MEMORY)
        .map_err(|rc| DecodeError::DecodeFailed(format!("sqlite3_open_v2 failed ({rc})")))?;

    unsafe {
        // Safety: SQLITE_DESERIALIZE_READONLY guarantees SQLite never mutates or frees `sqlite_slice`.
        let rc = sqlite3_deserialize(
            db.as_ptr(),
            c"main".as_ptr(),
            sqlite_slice.as_ptr() as *mut c_uchar,
            db_len,
            db_len,
            SQLITE_DESERIALIZE_READONLY,
        );
        if rc != SQLITE_OK {
            return Err(DecodeError::DecodeFailed(format!(
                "sqlite3_deserialize failed ({rc})"
            )));
        }

        let stmt = SqliteStmtGuard::prepare(
            &db,
            c"SELECT ImageData FROM CanvasPreview WHERE ImageData IS NOT NULL LIMIT 1",
        )
        .map_err(|_| DecodeError::DecodeFailed("CLIP CanvasPreview table not found".to_string()))?;

        if sqlite3_step(stmt.as_ptr()) == SQLITE_ROW {
            let blob_ptr = sqlite3_column_blob(stmt.as_ptr(), 0);
            let blob_len = sqlite3_column_bytes(stmt.as_ptr(), 0);
            if !blob_ptr.is_null() && blob_len > 0 {
                let len = blob_len as usize;
                if len > MAX_CLIP_PREVIEW_BYTES {
                    return Err(DecodeError::BudgetExceeded(format!(
                        "CLIP preview size {len} exceeds {MAX_CLIP_PREVIEW_BYTES} byte limit"
                    )));
                }
                let slice = std::slice::from_raw_parts(blob_ptr as *const u8, len);
                return Ok(slice.to_vec());
            }
        }

        Err(DecodeError::DecodeFailed(
            "No preview image inside .clip CanvasPreview".to_string(),
        ))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn extract_clip_preview_png(_bytes: &[u8]) -> Result<Vec<u8>, DecodeError> {
    Err(DecodeError::UnsupportedFormat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn sqlite_open_failure_with_non_null_handle_is_cleaned_up_by_raii() {
        // Opening a non-existent path with READONLY makes SQLite allocate a handle and return
        // SQLITE_CANTOPEN (14) with a non-null `db` pointer; `SqliteDbGuard::open_v2` must
        // close it cleanly via RAII without leaking.
        let res = sqlite_ffi::SqliteDbGuard::open_v2(
            c"/nonexistent_dir_kkulpix_test/does_not_exist.sqlite",
            sqlite_ffi::SQLITE_OPEN_READONLY,
        );
        assert!(res.is_err());
    }
}
