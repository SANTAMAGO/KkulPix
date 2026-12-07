use exif::{In, Tag, Value};
use hv_core::{ExifOrientation, ExifSummary};
use std::io::Cursor;

/// Extracts EXIF orientation and key photography metadata from raw image bytes.
/// Runs quickly on the header only and safely returns defaults if EXIF is absent.
pub fn parse_exif(bytes: &[u8]) -> (ExifOrientation, ExifSummary) {
    let mut cursor = Cursor::new(bytes);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut cursor) else {
        return (ExifOrientation::Normal, ExifSummary::default());
    };

    let orientation = exif
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .map(|v| ExifOrientation::from_u16(v as u16))
        .unwrap_or(ExifOrientation::Normal);

    let get_str = |tag: Tag| -> Option<String> {
        exif.get_field(tag, In::PRIMARY).map(|f| {
            f.display_value()
                .with_unit(&exif)
                .to_string()
                .trim_matches('"')
                .trim()
                .to_string()
        })
    };

    let gps_lat_lon = parse_gps(&exif);

    let summary = ExifSummary {
        camera_make: get_str(Tag::Make),
        camera_model: get_str(Tag::Model),
        lens_model: get_str(Tag::LensModel),
        exposure_time: get_str(Tag::ExposureTime),
        f_number: get_str(Tag::FNumber),
        iso: get_str(Tag::PhotographicSensitivity),
        focal_length: get_str(Tag::FocalLength),
        date_time: get_str(Tag::DateTimeOriginal).or_else(|| get_str(Tag::DateTime)),
        gps_lat_lon,
    };

    (orientation, summary)
}

fn parse_gps(exif: &exif::Exif) -> Option<(f64, f64)> {
    let lat = dms_to_decimal(exif.get_field(Tag::GPSLatitude, In::PRIMARY)?)?;
    let lon = dms_to_decimal(exif.get_field(Tag::GPSLongitude, In::PRIMARY)?)?;

    let lat_ref = exif
        .get_field(Tag::GPSLatitudeRef, In::PRIMARY)
        .map(|f| f.display_value().to_string())
        .unwrap_or_default();
    let lon_ref = exif
        .get_field(Tag::GPSLongitudeRef, In::PRIMARY)
        .map(|f| f.display_value().to_string())
        .unwrap_or_default();

    let signed_lat = if lat_ref.contains('S') { -lat } else { lat };
    let signed_lon = if lon_ref.contains('W') { -lon } else { lon };
    Some((signed_lat, signed_lon))
}

fn dms_to_decimal(field: &exif::Field) -> Option<f64> {
    if let Value::Rational(ref rationals) = field.value
        && rationals.len() >= 3
    {
        let deg = rationals[0].to_f64();
        let min = rationals[1].to_f64();
        let sec = rationals[2].to_f64();
        if deg.is_finite() && min.is_finite() && sec.is_finite() {
            return Some(deg + min / 60.0 + sec / 3600.0);
        }
    }
    None
}
