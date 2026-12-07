use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::SystemTime;

/// Kind of image container (Folder in Phase 1, Archive in Phase 2+).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ContainerKind {
    Folder,
    Archive,
}

/// Metadata for a single image entry within an `ImageContainer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageEntry {
    pub name: String,
    pub path: PathBuf,
    pub file_size: u64,
    pub modified: Option<SystemTime>,
}

/// EXIF Orientation tag (1..=8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExifOrientation {
    #[default]
    Normal = 1,
    FlipHorizontal = 2,
    Rotate180 = 3,
    FlipVertical = 4,
    Transpose = 5,
    Rotate90CW = 6,
    Transverse = 7,
    Rotate270CW = 8,
}

impl ExifOrientation {
    pub fn from_u16(value: u16) -> Self {
        match value {
            1 => Self::Normal,
            2 => Self::FlipHorizontal,
            3 => Self::Rotate180,
            4 => Self::FlipVertical,
            5 => Self::Transpose,
            6 => Self::Rotate90CW,
            7 => Self::Transverse,
            8 => Self::Rotate270CW,
            _ => Self::Normal,
        }
    }

    /// Returns the 2x2 matrix mapping centered displayed UV `(du - 0.5, dv - 0.5)`
    /// to centered raw source texture UV `(su - 0.5, sv - 0.5)`.
    pub fn to_uv_matrix(self) -> TransformMatrix2D {
        match self {
            Self::Normal => TransformMatrix2D::IDENTITY,
            Self::FlipHorizontal => TransformMatrix2D::FLIP_H,
            Self::Rotate180 => TransformMatrix2D::ROT_180,
            Self::FlipVertical => TransformMatrix2D::FLIP_V,
            Self::Transpose => TransformMatrix2D::new(0, 1, 1, 0),
            Self::Rotate90CW => TransformMatrix2D::ROT_90_CW,
            Self::Transverse => TransformMatrix2D::new(0, -1, -1, 0),
            Self::Rotate270CW => TransformMatrix2D::ROT_270_CW,
        }
    }
}

/// 2x2 integer matrix in the dihedral group D4 for lossless 90-degree rotations and flips.
/// Maps centered displayed UV `(dx, dy)` to centered source texture UV `(sx, sy)`:
///   sx = m00 * dx + m01 * dy
///   sy = m10 * dx + m11 * dy
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformMatrix2D {
    pub m00: i32,
    pub m01: i32,
    pub m10: i32,
    pub m11: i32,
}

impl TransformMatrix2D {
    pub const IDENTITY: Self = Self::new(1, 0, 0, 1);
    pub const FLIP_H: Self = Self::new(-1, 0, 0, 1);
    pub const FLIP_V: Self = Self::new(1, 0, 0, -1);
    pub const ROT_90_CW: Self = Self::new(0, 1, -1, 0);
    pub const ROT_180: Self = Self::new(-1, 0, 0, -1);
    pub const ROT_270_CW: Self = Self::new(0, -1, 1, 0);

    pub const fn new(m00: i32, m01: i32, m10: i32, m11: i32) -> Self {
        Self { m00, m01, m10, m11 }
    }

    /// Matrix multiplication `self * rhs`.
    /// When `rhs` maps displayed -> intermediate and `self` maps intermediate -> raw,
    /// `self.mul(rhs)` maps displayed -> raw.
    pub const fn mul(self, rhs: Self) -> Self {
        Self {
            m00: self.m00 * rhs.m00 + self.m01 * rhs.m10,
            m01: self.m00 * rhs.m01 + self.m01 * rhs.m11,
            m10: self.m10 * rhs.m00 + self.m11 * rhs.m10,
            m11: self.m10 * rhs.m01 + self.m11 * rhs.m11,
        }
    }

    /// Returns true if width and height are swapped between raw texture and displayed image.
    pub const fn swaps_axes(self) -> bool {
        self.m00 == 0
    }

    pub const fn as_f32_array(self) -> [f32; 4] {
        [
            self.m00 as f32,
            self.m01 as f32,
            self.m10 as f32,
            self.m11 as f32,
        ]
    }
}

/// Summary of commonly displayed EXIF metadata.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExifSummary {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub exposure_time: Option<String>,
    pub f_number: Option<String>,
    pub iso: Option<String>,
    pub focal_length: Option<String>,
    pub date_time: Option<String>,
    pub gps_lat_lon: Option<(f64, f64)>,
}

impl ExifSummary {
    pub fn is_empty(&self) -> bool {
        self.camera_make.is_none()
            && self.camera_model.is_none()
            && self.lens_model.is_none()
            && self.exposure_time.is_none()
            && self.f_number.is_none()
            && self.iso.is_none()
            && self.focal_length.is_none()
            && self.date_time.is_none()
            && self.gps_lat_lon.is_none()
    }
}

/// Fully decoded RGBA8 image ready for GPU texture upload.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixel data (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
    pub orientation: ExifOrientation,
    pub format_name: &'static str,
    pub file_size: u64,
    pub decode_ms: f32,
    pub exif: ExifSummary,
}

impl DecodedImage {
    /// Approximate memory footprint in bytes.
    pub fn byte_size(&self) -> usize {
        self.rgba.len() + std::mem::size_of::<Self>()
    }

    /// Effective displayed dimensions after applying EXIF orientation and user transform.
    pub fn oriented_dimensions(&self, combined_matrix: TransformMatrix2D) -> (u32, u32) {
        if combined_matrix.swaps_axes() {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_orientation_rotations_compose_correctly() {
        // Rotate 90 CW 4 times returns to identity
        let r = TransformMatrix2D::ROT_90_CW;
        assert_eq!(r.mul(r), TransformMatrix2D::ROT_180);
        assert_eq!(r.mul(r).mul(r), TransformMatrix2D::ROT_270_CW);
        assert_eq!(r.mul(r).mul(r).mul(r), TransformMatrix2D::IDENTITY);

        // EXIF 6 (90 CW) swaps axes; rotating another 90 CW gives 180 (does not swap axes)
        let m6 = ExifOrientation::Rotate90CW.to_uv_matrix();
        assert!(m6.swaps_axes());
        let combined = m6.mul(TransformMatrix2D::ROT_90_CW);
        assert_eq!(combined, TransformMatrix2D::ROT_180);
        assert!(!combined.swaps_axes());
    }
}
