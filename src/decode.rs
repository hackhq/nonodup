use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use image::{DynamicImage, ImageReader};

use crate::exif::apply_exif_orientation;

pub const NATIVE_IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "avif",
];
pub const HEIC_EXTENSIONS: &[&str] = &["heic", "heif"];
pub const RAW_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf", "pef", "srw",
];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_supported_image(path: &Path) -> bool {
    let ext = extension_lower(path);
    NATIVE_IMAGE_EXTENSIONS.contains(&ext.as_str())
        || HEIC_EXTENSIONS.contains(&ext.as_str())
        || RAW_EXTENSIONS.contains(&ext.as_str())
}

pub fn is_heic(path: &Path) -> bool {
    let ext = extension_lower(path);
    HEIC_EXTENSIONS.contains(&ext.as_str())
}

pub fn is_raw(path: &Path) -> bool {
    let ext = extension_lower(path);
    RAW_EXTENSIONS.contains(&ext.as_str())
}

pub fn image_format_tier(path: &Path) -> (String, u8) {
    let ext = extension_lower(path);
    if RAW_EXTENSIONS.contains(&ext.as_str()) {
        return (ext.to_ascii_uppercase(), 10);
    }
    match ext.as_str() {
        "tif" | "tiff" => ("TIFF".to_string(), 8),
        "png" => ("PNG".to_string(), 8),
        "bmp" => ("BMP".to_string(), 7),
        "heic" | "heif" => (ext.to_ascii_uppercase(), 7),
        "avif" => ("AVIF".to_string(), 7),
        "webp" => ("WebP".to_string(), 6),
        "jpg" | "jpeg" => ("JPEG".to_string(), 5),
        "gif" => ("GIF".to_string(), 2),
        other => (other.to_ascii_uppercase(), 3),
    }
}

/// Read `(width, height)` as fast as possible for `--exact` mode, falling back for HEIC/RAW.
pub fn read_image_dimensions(path: &Path, exif_orientation: u32) -> Result<(u32, u32)> {
    if !is_heic(path) && !is_raw(path) {
        let reader = ImageReader::open(path)
            .with_context(|| format!("Failed to open image {}", path.display()))?
            .with_guessed_format()
            .with_context(|| format!("Failed to detect format {}", path.display()))?;
        let (w, h) = reader
            .into_dimensions()
            .with_context(|| format!("Failed to read dimensions {}", path.display()))?;
        return Ok(swap_oriented_dims(w, h, exif_orientation));
    }

    if let Ok(dims) = probe_dimensions_with_ffprobe(path) {
        return Ok(swap_oriented_dims(dims.0, dims.1, exif_orientation));
    }

    let img = decode_image_oriented(path, exif_orientation)?;
    Ok((img.width(), img.height()))
}

fn swap_oriented_dims(w: u32, h: u32, orientation: u32) -> (u32, u32) {
    if (5..=8).contains(&orientation) {
        (h, w)
    } else {
        (w, h)
    }
}

/// Decode an image (native, HEIC/HEIF, or Camera RAW) with EXIF orientation applied.
pub fn decode_image_oriented(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    if is_raw(path) {
        return decode_raw_image(path, exif_orientation);
    }

    if is_heic(path) {
        if let Ok(img) = decode_native(path, exif_orientation) {
            return Ok(img);
        }
        return decode_heic_external(path, exif_orientation);
    }

    decode_native(path, exif_orientation)
}

fn decode_native(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    let reader = ImageReader::open(path)
        .with_context(|| format!("Failed to open image {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("Failed to detect format {}", path.display()))?;
    let decoded = reader
        .decode()
        .with_context(|| format!("Failed to decode image {}", path.display()))?;
    Ok(apply_exif_orientation(decoded, exif_orientation))
}

fn decode_heic_external(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    if let Ok(img) = decode_with_heif_convert(path, exif_orientation) {
        return Ok(img);
    }
    if let Ok(img) = decode_with_magick(path) {
        return Ok(img);
    }
    if let Ok(img) = decode_with_ffmpeg(path, exif_orientation) {
        return Ok(img);
    }
    bail!(
        "Cannot decode HEIC/HEIF {} (install libheif's `heif-convert`, ImageMagick `magick`, or `ffmpeg`)",
        path.display()
    )
}

fn decode_raw_image(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    if let Ok(img) = decode_with_magick(path) {
        return Ok(img);
    }
    if let Ok(img) = decode_with_ffmpeg(path, exif_orientation) {
        return Ok(img);
    }
    if let Ok(img) = decode_with_dcraw(path, exif_orientation) {
        return Ok(img);
    }
    bail!(
        "Cannot decode RAW image {} (install ImageMagick `magick`, `ffmpeg`, or `dcraw`)",
        path.display()
    )
}

fn decode_with_heif_convert(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_png =
        std::env::temp_dir().join(format!("nonodup_heif_{}_{seq}.png", std::process::id()));
    let _guard = TempFileGuard(tmp_png.clone());

    let status = Command::new("heif-convert")
        .arg("-q")
        .arg("100")
        .arg(path)
        .arg(&tmp_png)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("heif-convert unavailable")?;

    if !status.success() || !tmp_png.exists() {
        bail!("heif-convert failed for {}", path.display());
    }

    let decoded = ImageReader::open(&tmp_png)?.decode()?;
    Ok(apply_exif_orientation(decoded, exif_orientation))
}

fn decode_with_magick(path: &Path) -> Result<DynamicImage> {
    let out = Command::new("magick")
        .arg(path)
        .arg("-auto-orient")
        .arg("png:-")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("magick unavailable")?;

    if !out.status.success() || out.stdout.is_empty() {
        bail!("magick failed for {}", path.display());
    }

    Ok(image::load_from_memory(&out.stdout)?)
}

fn decode_with_ffmpeg(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("ffmpeg unavailable")?;

    if !out.status.success() || out.stdout.is_empty() {
        bail!("ffmpeg image decode failed for {}", path.display());
    }

    let decoded = image::load_from_memory(&out.stdout)?;
    Ok(apply_exif_orientation(decoded, exif_orientation))
}

fn decode_with_dcraw(path: &Path, exif_orientation: u32) -> Result<DynamicImage> {
    let out = Command::new("dcraw")
        .args(["-c", "-e"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("dcraw unavailable")?;

    if !out.status.success() || out.stdout.is_empty() {
        bail!("dcraw failed for {}", path.display());
    }

    let decoded = image::load_from_memory(&out.stdout)?;
    Ok(apply_exif_orientation(decoded, exif_orientation))
}

fn probe_dimensions_with_ffprobe(path: &Path) -> Result<(u32, u32)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;

    if !out.status.success() {
        bail!("ffprobe failed");
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split('x');
    let w: u32 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .context("missing width")?;
    let h: u32 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .context("missing height")?;
    Ok((w, h))
}
