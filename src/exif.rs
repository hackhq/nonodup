use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use chrono::NaiveDateTime;
use exif::{In, Reader, Tag};
use image::DynamicImage;

#[derive(Debug, Clone, Copy, Default)]
pub struct ExifInfo {
    pub datetime: Option<NaiveDateTime>,
    pub orientation: u32,
    pub has_exif: bool,
}

/// Extract capture timestamp and orientation from EXIF metadata when present.
///
/// Missing or malformed EXIF never fails the scan; defaults are returned instead.
pub fn read_exif_info(path: &Path) -> ExifInfo {
    let Ok(file) = File::open(path) else {
        return ExifInfo::default();
    };
    let mut reader = BufReader::new(file);
    let Ok(exif_data) = Reader::new().read_from_container(&mut reader) else {
        return ExifInfo::default();
    };

    let orientation = exif_data
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .filter(|v| (1..=8).contains(v))
        .unwrap_or(1);

    let datetime = [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime]
        .into_iter()
        .find_map(|tag| {
            exif_data
                .get_field(tag, In::PRIMARY)
                .and_then(|field| parse_exif_datetime(&field.display_value().to_string()))
        });

    ExifInfo {
        datetime,
        orientation,
        has_exif: true,
    }
}

fn parse_exif_datetime(raw: &str) -> Option<NaiveDateTime> {
    let cleaned = raw.trim().trim_matches('"');
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y:%m:%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(cleaned, fmt) {
            return Some(dt);
        }
    }
    None
}

/// Normalize image pixel orientation according to EXIF Orientation tags 1..=8.
pub fn apply_exif_orientation(img: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_exif_datetime_formats() {
        assert!(parse_exif_datetime("2025:04:12 14:22:09").is_some());
        assert!(parse_exif_datetime("2025-04-12 14:22:09").is_some());
        assert!(parse_exif_datetime("not a date").is_none());
    }
}
