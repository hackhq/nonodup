use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, NaiveDateTime};
use image::DynamicImage;
use serde_json::Value;

use crate::hasher::{compute_visual_hash, hamming_distance};
use crate::model::{VideoFingerprint, VideoMetadata};

pub const SUPPORTED_VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "flv", "ts", "mts", "m2ts", "3gp",
];

static FFMPEG_OK: LazyLock<bool> = LazyLock::new(|| command_succeeds("ffmpeg", &["-version"]));
static FFPROBE_OK: LazyLock<bool> = LazyLock::new(|| command_succeeds("ffprobe", &["-version"]));

fn command_succeeds(bin: &str, args: &[&str]) -> bool {
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn ffmpeg_available() -> bool {
    *FFMPEG_OK
}

pub fn ffprobe_available() -> bool {
    *FFPROBE_OK
}

pub fn is_supported_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| SUPPORTED_VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn video_format_tier(path: &Path) -> (String, u8) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mov" => ("MOV".to_string(), 8),
        "mkv" => ("MKV".to_string(), 8),
        "mp4" | "m4v" => ("MP4".to_string(), 7),
        "webm" => ("WebM".to_string(), 6),
        "mts" | "m2ts" | "ts" => ("TS".to_string(), 6),
        "avi" => ("AVI".to_string(), 5),
        other => (other.to_ascii_uppercase(), 4),
    }
}

/// Probe video dimensions, codec, FPS, bitrate, duration, audio presence, and creation_time via `ffprobe`.
pub fn probe_video(path: &Path) -> Result<(u32, u32, VideoMetadata, Option<NaiveDateTime>)> {
    if !ffprobe_available() {
        bail!("ffprobe not found in PATH");
    }

    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("Failed to invoke ffprobe on {}", path.display()))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("ffprobe failed for {}: {}", path.display(), stderr.trim());
    }

    let root: Value = serde_json::from_slice(&out.stdout)
        .with_context(|| format!("Invalid ffprobe JSON for {}", path.display()))?;

    let streams = root
        .get("streams")
        .and_then(Value::as_array)
        .context("Missing streams array from ffprobe")?;

    let video_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("video"))
        .context("No video stream found")?;

    let has_audio = streams
        .iter()
        .any(|s| s.get("codec_type").and_then(Value::as_str) == Some("audio"));

    let mut width = video_stream
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let mut height = video_stream
        .get("height")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;

    let rotation = extract_rotation(video_stream);
    if rotation == 90 || rotation == 270 {
        std::mem::swap(&mut width, &mut height);
    }

    let codec = video_stream
        .get("codec_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    let fps = video_stream
        .get("avg_frame_rate")
        .and_then(Value::as_str)
        .and_then(parse_fraction)
        .filter(|f| *f > 0.0)
        .or_else(|| {
            video_stream
                .get("r_frame_rate")
                .and_then(Value::as_str)
                .and_then(parse_fraction)
        })
        .unwrap_or(0.0);

    let format_obj = root.get("format");
    let duration_secs = format_obj
        .and_then(|f| f.get("duration"))
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            video_stream
                .get("duration")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);

    let bitrate = video_stream
        .get("bit_rate")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| {
            format_obj
                .and_then(|f| f.get("bit_rate"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<u64>().ok())
        })
        .unwrap_or(0);

    let creation_time = format_obj
        .and_then(|f| f.get("tags"))
        .and_then(|t| t.get("creation_time"))
        .and_then(Value::as_str)
        .and_then(parse_creation_time);

    Ok((
        width,
        height,
        VideoMetadata {
            duration_secs,
            bitrate,
            fps,
            codec,
            has_audio,
        },
        creation_time,
    ))
}

fn extract_rotation(stream: &Value) -> i64 {
    if let Some(rot) = stream
        .get("tags")
        .and_then(|t| t.get("rotate"))
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<i64>().ok())
    {
        return rot.rem_euclid(360);
    }
    if let Some(side_data) = stream.get("side_data_list").and_then(Value::as_array) {
        for item in side_data {
            if let Some(rot) = item.get("rotation").and_then(Value::as_i64) {
                return rot.rem_euclid(360);
            }
        }
    }
    0
}

fn parse_fraction(raw: &str) -> Option<f64> {
    let mut parts = raw.split('/');
    let num: f64 = parts.next()?.parse().ok()?;
    let den: f64 = parts.next().unwrap_or("1").parse().ok()?;
    if den == 0.0 {
        None
    } else {
        Some(num / den)
    }
}

fn parse_creation_time(raw: &str) -> Option<NaiveDateTime> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw.trim()) {
        return Some(dt.naive_utc());
    }
    NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M:%S").ok()
}

/// Extract a single PNG frame from `path` at `timestamp_secs`, scaled to `max_width` preserving aspect ratio.
pub fn extract_video_frame(
    path: &Path,
    timestamp_secs: f64,
    max_width: u32,
) -> Result<DynamicImage> {
    if !ffmpeg_available() {
        bail!("ffmpeg not found in PATH");
    }

    let ts = format!("{:.3}", timestamp_secs.max(0.0));
    let scale_filter = format!("scale={max_width}:-2");

    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &ts, "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &scale_filter,
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "-",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("Failed to invoke ffmpeg on {}", path.display()))?;

    if !out.status.success() || out.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "ffmpeg frame extraction failed for {}: {}",
            path.display(),
            stderr.trim()
        );
    }

    image::load_from_memory(&out.stdout)
        .with_context(|| format!("Failed to decode extracted frame for {}", path.display()))
}

/// Compute a 5-frame proportional visual fingerprint for a video file.
pub fn compute_video_fingerprint(path: &Path, duration_secs: f64) -> Result<VideoFingerprint> {
    let timestamps: Vec<f64> = if duration_secs >= 0.5 {
        [0.10, 0.30, 0.50, 0.70, 0.90]
            .into_iter()
            .map(|pct| duration_secs * pct)
            .collect()
    } else {
        vec![0.0]
    };

    let mut frame_hashes = Vec::with_capacity(timestamps.len());
    for ts in timestamps {
        if let Ok(frame) = extract_video_frame(path, ts, 320) {
            frame_hashes.push(compute_visual_hash(&frame));
        }
    }

    if frame_hashes.is_empty() {
        // Last-resort attempt right at start of stream.
        let frame = extract_video_frame(path, 0.0, 320)?;
        frame_hashes.push(compute_visual_hash(&frame));
    }

    Ok(VideoFingerprint { frame_hashes })
}

/// Extract a 640px-wide thumbnail for TUI side-by-side preview.
pub fn extract_video_preview(path: &Path, duration_secs: f64) -> Result<DynamicImage> {
    let ts = if duration_secs >= 0.5 {
        duration_secs * 0.3
    } else {
        0.0
    };
    extract_video_frame(path, ts, 640).or_else(|_| extract_video_frame(path, 0.0, 640))
}

/// Compare two video fingerprints by paired frame Hamming distance (`(avg_phash, avg_dhash)`).
pub fn video_fingerprint_distance(
    a: &VideoFingerprint,
    b: &VideoFingerprint,
) -> Option<(u32, u32)> {
    let count = a.frame_hashes.len().min(b.frame_hashes.len());
    if count == 0 {
        return None;
    }

    let mut phash_sum = 0_u64;
    let mut dhash_sum = 0_u64;
    for (fa, fb) in a.frame_hashes.iter().zip(b.frame_hashes.iter()).take(count) {
        phash_sum += u64::from(hamming_distance(fa.phash, fb.phash));
        dhash_sum += u64::from(hamming_distance(fa.dhash, fb.dhash));
    }

    Some((
        (phash_sum / count as u64) as u32,
        (dhash_sum / count as u64) as u32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VisualHash;

    #[test]
    fn parses_ffprobe_fractions_and_creation_time() {
        assert!((parse_fraction("60000/1001").unwrap() - 59.94).abs() < 0.02);
        assert!(parse_fraction("0/0").is_none());
        assert!(parse_creation_time("2025-04-12T14:22:09.000000Z").is_some());
    }

    #[test]
    fn averages_video_fingerprint_distances() {
        let a = VideoFingerprint {
            frame_hashes: vec![
                VisualHash { phash: 0, dhash: 0 },
                VisualHash {
                    phash: 0b11,
                    dhash: 0b1111,
                },
            ],
        };
        let b = VideoFingerprint {
            frame_hashes: vec![
                VisualHash { phash: 0, dhash: 0 },
                VisualHash {
                    phash: 0b01,
                    dhash: 0b0011,
                },
            ],
        };
        let (p, d) = video_fingerprint_distance(&a, &b).unwrap();
        assert_eq!(p, 0); // (0 + 1) / 2 = 0
        assert_eq!(d, 1); // (0 + 2) / 2 = 1
    }
}
