//! Specialized decoders for SVG, PSD, JXL (pure Rust fallback), EXR/HDR ACES tone-mapping,
//! and Clip Studio Paint (`.clip`) composite preview extraction via system `libsqlite3`.

use crate::DecodeError;
use std::io::Cursor;
use std::sync::OnceLock;

/// Checks if bytes look like a Clip Studio Paint (`.clip`) container (`CSFCHUNK`).
pub fn is_clip(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && &bytes[..8] == b"CSFCHUNK"
}

/// Checks if bytes look like a Photoshop `.psd` file (`8BPS`).
pub fn is_psd(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && &bytes[..4] == b"8BPS"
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

/// Decodes SVG / SVGZ into crisp Retina-ready RGBA8 via `resvg`.
pub fn decode_svg(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    static FONT_DB: OnceLock<std::sync::Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    let fontdb = FONT_DB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        std::sync::Arc::new(db)
    });

    let options = resvg::usvg::Options {
        fontdb: std::sync::Arc::clone(fontdb),
        ..Default::default()
    };

    let tree = resvg::usvg::Tree::from_data(bytes, &options)
        .map_err(|e| DecodeError::DecodeFailed(format!("SVG parse error: {e}")))?;

    let sz = tree.size();
    let src_w = sz.width().max(1.0);
    let src_h = sz.height().max(1.0);

    // Rasterize small SVGs up to 2048px max edge for razor-sharp HiDPI viewing,
    // while capping massive viewBoxes at 4096px.
    let target_max = if src_w.max(src_h) < 1024.0 {
        2048.0_f32
    } else {
        src_w.max(src_h).min(4096.0)
    };
    let scale = target_max / src_w.max(src_h);
    let out_w = ((src_w * scale).round() as u32).clamp(1, 4096);
    let out_h = ((src_h * scale).round() as u32).clamp(1, 4096);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(out_w, out_h)
        .ok_or_else(|| DecodeError::DecodeFailed("failed to allocate SVG pixmap".to_string()))?;

    let transform = resvg::tiny_skia::Transform::from_scale(
        out_w as f32 / src_w,
        out_h as f32 / src_h,
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny-skia renders premultiplied RGBA; convert to straight RGBA8
    let mut rgba = pixmap.take();
    for px in rgba.chunks_exact_mut(4) {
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

/// Decodes Photoshop `.psd` composite image via pure-Rust `psd` crate.
pub fn decode_psd(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let psd = psd::Psd::from_bytes(bytes)
        .map_err(|e| DecodeError::DecodeFailed(format!("PSD decode error: {e}")))?;
    let w = psd.width();
    let h = psd.height();
    let rgba = psd.rgba();
    Ok((w, h, rgba))
}

/// Pure-Rust JPEG XL fallback decoder via `jxl-oxide`.
pub fn decode_jxl_rust(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), DecodeError> {
    let image = jxl_oxide::JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|e| DecodeError::DecodeFailed(format!("JXL header error: {e}")))?;

    let render = image
        .render_frame(0)
        .map_err(|e| DecodeError::DecodeFailed(format!("JXL render error: {e}")))?;

    let fb = render.image_all_channels();
    let w = fb.width() as u32;
    let h = fb.height() as u32;
    let channels = fb.channels();
    let buf = fb.buf();

    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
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

    Ok((w, h, rgba))
}

/// Converts floating-point linear HDR pixels (from OpenEXR / Radiance HDR) into
/// natural-looking sRGB RGBA8 using ACES filmic tone mapping.
pub fn tonemap_hdr_to_rgba8(dynamic: image::DynamicImage) -> (u32, u32, Vec<u8>) {
    let rgba32f = dynamic.into_rgba32f();
    let (w, h) = rgba32f.dimensions();
    let raw = rgba32f.into_raw();
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);

    for px in raw.chunks_exact(4) {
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

/// Extracts the embedded high-resolution composite PNG preview from a Clip Studio Paint (`.clip`) file.
/// `.clip` files embed a SQLite3 database (`CanvasPreview.ImageData`) inside a `CSFCHUNK` container.
#[cfg(target_os = "macos")]
pub fn extract_clip_preview_png(bytes: &[u8]) -> Result<Vec<u8>, DecodeError> {
    use std::ffi::{CStr, c_char, c_int, c_uchar, c_void};

    const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
    let offset = bytes
        .windows(SQLITE_MAGIC.len())
        .position(|w| w == SQLITE_MAGIC)
        .ok_or_else(|| DecodeError::DecodeFailed("No SQLite database found in .clip file".to_string()))?;

    let sqlite_slice = &bytes[offset..];
    let db_len = sqlite_slice.len() as i64;

    const SQLITE_OK: c_int = 0;
    const SQLITE_ROW: c_int = 100;
    const SQLITE_OPEN_READONLY: c_int = 0x00000001;
    const SQLITE_OPEN_MEMORY: c_int = 0x00000080;
    const SQLITE_DESERIALIZE_READONLY: u32 = 4;

    #[repr(C)]
    struct Sqlite3 {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct Sqlite3Stmt {
        _private: [u8; 0],
    }

    #[link(name = "sqlite3")]
    unsafe extern "C" {
        fn sqlite3_open_v2(
            filename: *const c_char,
            pp_db: *mut *mut Sqlite3,
            flags: c_int,
            z_vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_deserialize(
            db: *mut Sqlite3,
            z_schema: *const c_char,
            p_data: *mut c_uchar,
            sz_db: i64,
            sz_buf: i64,
            m_flags: u32,
        ) -> c_int;
        fn sqlite3_prepare_v2(
            db: *mut Sqlite3,
            z_sql: *const c_char,
            n_byte: c_int,
            pp_stmt: *mut *mut Sqlite3Stmt,
            pz_tail: *mut *const c_char,
        ) -> c_int;
        fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
        fn sqlite3_column_blob(stmt: *mut Sqlite3Stmt, i_col: c_int) -> *const c_void;
        fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, i_col: c_int) -> c_int;
        fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
        fn sqlite3_close(db: *mut Sqlite3) -> c_int;
    }

    let mut db: *mut Sqlite3 = std::ptr::null_mut();
    let mem_name = CStr::from_bytes_with_nul(b":memory:\0").unwrap();
    let main_schema = CStr::from_bytes_with_nul(b"main\0").unwrap();
    let query =
        CStr::from_bytes_with_nul(b"SELECT ImageData FROM CanvasPreview WHERE ImageData IS NOT NULL LIMIT 1\0")
            .unwrap();

    unsafe {
        let rc = sqlite3_open_v2(
            mem_name.as_ptr(),
            &mut db,
            SQLITE_OPEN_READONLY | SQLITE_OPEN_MEMORY,
            std::ptr::null(),
        );
        if rc != SQLITE_OK || db.is_null() {
            return Err(DecodeError::DecodeFailed(format!(
                "sqlite3_open_v2 failed ({rc})"
            )));
        }

        // Safety: SQLITE_DESERIALIZE_READONLY guarantees SQLite never mutates or frees `sqlite_slice`.
        let rc = sqlite3_deserialize(
            db,
            main_schema.as_ptr(),
            sqlite_slice.as_ptr() as *mut c_uchar,
            db_len,
            db_len,
            SQLITE_DESERIALIZE_READONLY,
        );
        if rc != SQLITE_OK {
            sqlite3_close(db);
            return Err(DecodeError::DecodeFailed(format!(
                "sqlite3_deserialize failed ({rc})"
            )));
        }

        let mut stmt: *mut Sqlite3Stmt = std::ptr::null_mut();
        let rc = sqlite3_prepare_v2(db, query.as_ptr(), -1, &mut stmt, std::ptr::null_mut());
        if rc != SQLITE_OK || stmt.is_null() {
            sqlite3_close(db);
            return Err(DecodeError::DecodeFailed(
                "CLIP CanvasPreview table not found".to_string(),
            ));
        }

        let mut png_bytes: Option<Vec<u8>> = None;
        if sqlite3_step(stmt) == SQLITE_ROW {
            let blob_ptr = sqlite3_column_blob(stmt, 0);
            let blob_len = sqlite3_column_bytes(stmt, 0);
            if !blob_ptr.is_null() && blob_len > 0 {
                let slice = std::slice::from_raw_parts(blob_ptr as *const u8, blob_len as usize);
                png_bytes = Some(slice.to_vec());
            }
        }

        sqlite3_finalize(stmt);
        sqlite3_close(db);

        png_bytes.ok_or_else(|| {
            DecodeError::DecodeFailed("No preview image inside .clip CanvasPreview".to_string())
        })
    }
}

#[cfg(not(target_os = "macos"))]
pub fn extract_clip_preview_png(_bytes: &[u8]) -> Result<Vec<u8>, DecodeError> {
    Err(DecodeError::UnsupportedFormat)
}
