use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use image::ImageReader;
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::cluster::cluster_duplicates;
use crate::exif::{apply_exif_orientation, read_exif_info};
use crate::hasher::compute_visual_hash;
use crate::model::{
    MediaItem, MediaKind, ScanEvent, ScanPhase, ScanResult, ScanWarning, VisualHash,
};
use crate::series::score_groups;

pub const SUPPORTED_IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff",
];

#[derive(Debug, Clone)]
pub struct ScanConfig {
    pub target_dir: PathBuf,
    pub trash_dir: PathBuf,
    pub threshold: u32,
    pub exact_only: bool,
    pub min_size: u64,
    pub threads: Option<usize>,
}

pub fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_IMAGE_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn format_tier(path: &Path) -> (String, u8) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "tif" | "tiff" => ("TIFF".to_string(), 8),
        "png" => ("PNG".to_string(), 8),
        "bmp" => ("BMP".to_string(), 7),
        "webp" => ("WebP".to_string(), 6),
        "jpg" | "jpeg" => ("JPEG".to_string(), 5),
        "gif" => ("GIF".to_string(), 2),
        other => (other.to_ascii_uppercase(), 3),
    }
}

pub fn run_scan(
    config: &ScanConfig,
    cancel: Arc<AtomicBool>,
    events: Option<&mpsc::Sender<ScanEvent>>,
) -> Result<ScanResult> {
    let started = Instant::now();
    let emit = |ev: ScanEvent| {
        if let Some(tx) = events {
            let _ = tx.send(ev);
        }
    };

    let source_root = config
        .target_dir
        .canonicalize()
        .with_context(|| format!("Target directory not found: {}", config.target_dir.display()))?;
    anyhow::ensure!(
        source_root.is_dir(),
        "Target path is not a directory: {}",
        source_root.display()
    );

    let trash_canonical = config.trash_dir.canonicalize().ok();

    emit(ScanEvent::PhaseChanged(ScanPhase::Discovering));

    let mut candidate_paths: Vec<(PathBuf, u64)> = Vec::new();
    let walker = WalkDir::new(&source_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            let path = entry.path();
            if entry.file_type().is_dir() {
                if entry.file_name() == ".git" {
                    return false;
                }
                if path == config.trash_dir {
                    return false;
                }
                if let Some(ref tc) = trash_canonical {
                    if let Ok(canon) = path.canonicalize() {
                        if &canon == tc {
                            return false;
                        }
                    }
                }
            }
            true
        });

    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            emit(ScanEvent::Cancelled);
            anyhow::bail!("Scan cancelled");
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if !is_supported_image(path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() < config.min_size {
            continue;
        }
        candidate_paths.push((path.to_path_buf(), meta.len()));
    }

    // Deterministic discovery ordering
    candidate_paths.sort_by(|a, b| a.0.cmp(&b.0));
    let total_discovered = candidate_paths.len();
    emit(ScanEvent::Discovered(total_discovered));
    emit(ScanEvent::PhaseChanged(ScanPhase::Hashing));

    let processed_count = AtomicUsize::new(0);
    let warnings = Mutex::new(Vec::<ScanWarning>::new());

    let process_all = || -> Vec<Option<MediaItem>> {
        candidate_paths
            .par_iter()
            .enumerate()
            .map(|(id, (path, size_bytes))| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let rel_path = path
                    .strip_prefix(&source_root)
                    .unwrap_or(path)
                    .to_path_buf();
                let rel_str = rel_path.to_string_lossy().to_string();

                match process_single_image(id, path, &rel_path, *size_bytes, config.exact_only) {
                    Ok(item) => {
                        let done = processed_count.fetch_add(1, Ordering::Relaxed) + 1;
                        emit(ScanEvent::Hashed {
                            done,
                            total: total_discovered,
                            rel_path: rel_str,
                            resolution: format!("{}x{}", item.width, item.height),
                            exif_label: item.display_timestamp(),
                            had_error: false,
                        });
                        Some(item)
                    }
                    Err(err) => {
                        let done = processed_count.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Ok(mut w) = warnings.lock() {
                            w.push(ScanWarning {
                                path: path.clone(),
                                message: err.to_string(),
                            });
                        }
                        emit(ScanEvent::Hashed {
                            done,
                            total: total_discovered,
                            rel_path: rel_str,
                            resolution: "-".to_string(),
                            exif_label: "decode error".to_string(),
                            had_error: true,
                        });
                        None
                    }
                }
            })
            .collect()
    };

    let raw_items: Vec<Option<MediaItem>> = if let Some(threads) = config.threads {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads.max(1))
            .build()
            .context("Failed to configure Rayon thread pool")?;
        pool.install(process_all)
    } else {
        process_all()
    };

    if cancel.load(Ordering::Relaxed) {
        emit(ScanEvent::Cancelled);
        anyhow::bail!("Scan cancelled");
    }

    let mut items: Vec<MediaItem> = raw_items.into_iter().flatten().collect();
    // Re-assign contiguous IDs after filtering any unreadable images
    for (idx, item) in items.iter_mut().enumerate() {
        item.id = idx;
    }

    let total_processed = items.len();

    emit(ScanEvent::PhaseChanged(ScanPhase::Clustering));
    let mut groups = cluster_duplicates(&items, config.threshold, config.exact_only);

    emit(ScanEvent::PhaseChanged(ScanPhase::Scoring));
    score_groups(&items, &mut groups);

    emit(ScanEvent::PhaseChanged(ScanPhase::Done));

    let warnings = warnings.into_inner().unwrap_or_default();
    let result = ScanResult {
        source_root,
        trash_dir: config.trash_dir.clone(),
        total_discovered,
        total_processed,
        warnings,
        groups,
        elapsed_secs: started.elapsed().as_secs_f64(),
    };
    emit(ScanEvent::Finished(result.clone()));
    Ok(result)
}

fn process_single_image(
    id: usize,
    path: &Path,
    rel_path: &Path,
    size_bytes: u64,
    exact_only: bool,
) -> Result<MediaItem> {
    let blake3 = hash_file_blake3(path)?;
    let exif_info = read_exif_info(path);

    let reader = ImageReader::open(path)
        .with_context(|| format!("Failed to open image {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("Failed to detect format {}", path.display()))?;

    let (width, height, visual_hash) = if exact_only {
        let (w, h) = reader
            .into_dimensions()
            .with_context(|| format!("Failed to read dimensions {}", path.display()))?;
        let (w, h) = if (5..=8).contains(&exif_info.orientation) {
            (h, w)
        } else {
            (w, h)
        };
        (w, h, VisualHash { phash: 0, dhash: 0 })
    } else {
        let decoded = reader
            .decode()
            .with_context(|| format!("Failed to decode image {}", path.display()))?;
        let oriented = apply_exif_orientation(decoded, exif_info.orientation);
        let w = oriented.width();
        let h = oriented.height();
        let vh = compute_visual_hash(&oriented);
        (w, h, vh)
    };

    let mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from);

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    let parent_dir = rel_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let (format_label, format_rank) = format_tier(path);

    Ok(MediaItem {
        id,
        path: path.to_path_buf(),
        rel_path: rel_path.to_path_buf(),
        parent_dir,
        file_name,
        stem,
        kind: MediaKind::Image,
        size_bytes,
        width,
        height,
        format_label,
        format_rank,
        blake3,
        visual_hash,
        exif_datetime: exif_info.datetime,
        mtime,
        has_exif: exif_info.has_exif,
    })
}

fn hash_file_blake3(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path)
        .with_context(|| format!("Failed to open for hashing: {}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0_u8; 65_536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(*hasher.finalize().as_bytes())
}
