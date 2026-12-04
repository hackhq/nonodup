use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::cache::{default_cache_path, file_mtime_parts, CachedEntry, HashCache};
use crate::cli::MediaFilter;
use crate::cluster::cluster_duplicates;
use crate::decode::{decode_image_oriented, read_image_dimensions};
pub use crate::decode::{image_format_tier, is_supported_image};
use crate::exif::read_exif_info;
use crate::hasher::compute_visual_hash;
use crate::model::{
    format_duration, MediaItem, MediaKind, ScanEvent, ScanPhase, ScanResult, ScanWarning,
    VisualHash,
};
use crate::series::score_groups;
use crate::video::{
    compute_video_fingerprint, ffprobe_available, is_supported_video, probe_video,
    video_format_tier,
};

#[derive(Debug, Clone)]
pub struct ScanConfig {
    pub target_dir: PathBuf,
    pub trash_dir: PathBuf,
    pub threshold: u32,
    pub exact_only: bool,
    pub media_filter: MediaFilter,
    pub use_cache: bool,
    pub cache_path: Option<PathBuf>,
    pub min_size: u64,
    pub threads: Option<usize>,
}

struct CandidateFile {
    path: PathBuf,
    kind: MediaKind,
    size_bytes: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
    mtime: Option<DateTime<Utc>>,
}

pub fn run_scan(
    config: &ScanConfig,
    cancel: Arc<AtomicBool>,
    events: Option<&mpsc::Sender<ScanEvent>>,
) -> Result<ScanResult> {
    run_scan_with_pause(config, cancel, Arc::new(AtomicBool::new(false)), events)
}

struct PauseTracker<'a> {
    pause: &'a AtomicBool,
    cancel: &'a AtomicBool,
    active_since: Mutex<Option<Instant>>,
    paused_ms: AtomicU64,
}

impl<'a> PauseTracker<'a> {
    fn new(pause: &'a AtomicBool, cancel: &'a AtomicBool) -> Self {
        Self {
            pause,
            cancel,
            active_since: Mutex::new(None),
            paused_ms: AtomicU64::new(0),
        }
    }

    fn wait(&self) {
        if !self.pause.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut guard) = self.active_since.lock() {
            guard.get_or_insert_with(Instant::now);
        }
        while self.pause.load(Ordering::Relaxed) && !self.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Ok(mut guard) = self.active_since.lock() {
            if let Some(t) = guard.take() {
                let ms = t.elapsed().as_millis().min(u64::MAX as u128) as u64;
                self.paused_ms.fetch_add(ms, Ordering::Relaxed);
            }
        }
    }

    fn total_paused(&self) -> Duration {
        let extra = self
            .active_since
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .map(|t| t.elapsed().as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        Duration::from_millis(self.paused_ms.load(Ordering::Relaxed).saturating_add(extra))
    }
}

pub fn run_scan_with_pause(
    config: &ScanConfig,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    events: Option<&mpsc::Sender<ScanEvent>>,
) -> Result<ScanResult> {
    let started = Instant::now();
    let pause_tracker = PauseTracker::new(&pause, &cancel);
    let emit = |ev: ScanEvent| {
        if let Some(tx) = events {
            let _ = tx.send(ev);
        }
    };

    let source_root = config.target_dir.canonicalize().with_context(|| {
        format!(
            "Target directory not found: {}",
            config.target_dir.display()
        )
    })?;
    anyhow::ensure!(
        source_root.is_dir(),
        "Target path is not a directory: {}",
        source_root.display()
    );

    let trash_canonical = config.trash_dir.canonicalize().ok();

    emit(ScanEvent::PhaseChanged(ScanPhase::Discovering));

    let mut candidates: Vec<CandidateFile> = Vec::new();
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
        pause_tracker.wait();
        if cancel.load(Ordering::Relaxed) {
            emit(ScanEvent::Cancelled);
            anyhow::bail!("Scan cancelled");
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let kind = match classify_media(path, config.media_filter) {
            Some(k) => k,
            None => continue,
        };
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() < config.min_size {
            continue;
        }
        let (mtime_secs, mtime_nanos) = file_mtime_parts(&meta).unwrap_or((0, 0));
        let mtime = meta.modified().ok().map(DateTime::<Utc>::from);
        candidates.push(CandidateFile {
            path: path.to_path_buf(),
            kind,
            size_bytes: meta.len(),
            mtime_secs,
            mtime_nanos,
            mtime,
        });
    }

    candidates.sort_by(|a, b| a.path.cmp(&b.path));
    let total_discovered = candidates.len();
    emit(ScanEvent::Discovered(total_discovered));
    emit(ScanEvent::PhaseChanged(ScanPhase::Hashing));

    let resolved_cache_path = if config.use_cache {
        config.cache_path.clone().or_else(default_cache_path)
    } else {
        None
    };
    let mut cache = resolved_cache_path
        .as_deref()
        .map(HashCache::load)
        .unwrap_or_default();

    let processed_count = AtomicUsize::new(0);
    let cache_hits_count = AtomicUsize::new(0);
    let warnings = Mutex::new(Vec::<ScanWarning>::new());
    let require_visual = !config.exact_only;

    type CacheUpdate = (PathBuf, CachedEntry);
    type WorkerOutcome = (Option<MediaItem>, Option<CacheUpdate>);

    let process_all = || -> Vec<WorkerOutcome> {
        candidates
            .par_iter()
            .enumerate()
            .map(|(id, cand)| {
                pause_tracker.wait();
                if cancel.load(Ordering::Relaxed) {
                    return (None, None);
                }
                let rel_path = cand
                    .path
                    .strip_prefix(&source_root)
                    .unwrap_or(&cand.path)
                    .to_path_buf();
                let rel_str = rel_path.to_string_lossy().to_string();

                if config.use_cache {
                    if let Some(cached) = cache.get_valid(
                        &cand.path,
                        cand.size_bytes,
                        cand.mtime_secs,
                        cand.mtime_nanos,
                        require_visual,
                    ) {
                        cache_hits_count.fetch_add(1, Ordering::Relaxed);
                        let item = item_from_cache(id, cand, &rel_path, cached);
                        let done = processed_count.fetch_add(1, Ordering::Relaxed) + 1;
                        emit_hashed(&emit, done, total_discovered, &rel_str, &item);
                        return (Some(item), None);
                    }
                }

                match process_candidate(id, cand, &rel_path, config.exact_only) {
                    Ok((item, new_cache_entry)) => {
                        let done = processed_count.fetch_add(1, Ordering::Relaxed) + 1;
                        emit_hashed(&emit, done, total_discovered, &rel_str, &item);
                        (Some(item), Some((cand.path.clone(), new_cache_entry)))
                    }
                    Err(err) => {
                        let done = processed_count.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Ok(mut w) = warnings.lock() {
                            w.push(ScanWarning {
                                path: cand.path.clone(),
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
                        (None, None)
                    }
                }
            })
            .collect()
    };

    let raw_results = if let Some(threads) = config.threads {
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

    let mut items = Vec::with_capacity(raw_results.len());
    let mut cache_dirty = false;
    for (maybe_item, maybe_entry) in raw_results {
        if let Some(item) = maybe_item {
            items.push(item);
        }
        if let Some((path, entry)) = maybe_entry {
            cache.upsert(path, entry);
            cache_dirty = true;
        }
    }

    if cache_dirty {
        if let Some(ref cache_file) = resolved_cache_path {
            if let Err(err) = cache.save(cache_file) {
                if let Ok(mut w) = warnings.lock() {
                    w.push(ScanWarning {
                        path: cache_file.clone(),
                        message: format!("Failed to persist hash cache: {err}"),
                    });
                }
            }
        }
    }

    for (idx, item) in items.iter_mut().enumerate() {
        item.id = idx;
    }

    let total_processed = items.len();
    let cache_hits = cache_hits_count.load(Ordering::Relaxed);

    emit(ScanEvent::PhaseChanged(ScanPhase::Clustering));
    let mut groups = cluster_duplicates(&items, config.threshold, config.exact_only);

    emit(ScanEvent::PhaseChanged(ScanPhase::Scoring));
    score_groups(&items, &mut groups);

    emit(ScanEvent::PhaseChanged(ScanPhase::Done));

    let elapsed_secs = started
        .elapsed()
        .saturating_sub(pause_tracker.total_paused())
        .as_secs_f64();

    let warnings = warnings.into_inner().unwrap_or_default();
    let result = ScanResult {
        source_root,
        trash_dir: config.trash_dir.clone(),
        total_discovered,
        total_processed,
        cache_hits,
        warnings,
        groups,
        elapsed_secs,
    };
    emit(ScanEvent::Finished(result.clone()));
    Ok(result)
}

fn classify_media(path: &Path, filter: MediaFilter) -> Option<MediaKind> {
    match filter {
        MediaFilter::Images => is_supported_image(path).then_some(MediaKind::Image),
        MediaFilter::Videos => is_supported_video(path).then_some(MediaKind::Video),
        MediaFilter::All => {
            if is_supported_image(path) {
                Some(MediaKind::Image)
            } else if is_supported_video(path) {
                Some(MediaKind::Video)
            } else {
                None
            }
        }
    }
}

fn emit_hashed<F: Fn(ScanEvent)>(
    emit: &F,
    done: usize,
    total: usize,
    rel_str: &str,
    item: &MediaItem,
) {
    let resolution = match item.kind {
        MediaKind::Image => format!("{}x{}", item.width, item.height),
        MediaKind::Video => {
            let dur = item
                .video_meta
                .as_ref()
                .map(|v| format_duration(v.duration_secs))
                .unwrap_or_else(|| "-".to_string());
            format!("{}x{} · {dur}", item.width, item.height)
        }
    };
    emit(ScanEvent::Hashed {
        done,
        total,
        rel_path: rel_str.to_string(),
        resolution,
        exif_label: item.display_timestamp(),
        had_error: false,
    });
}

fn item_from_cache(
    id: usize,
    cand: &CandidateFile,
    rel_path: &Path,
    cached: &CachedEntry,
) -> MediaItem {
    let (file_name, stem, parent_dir) = path_parts(&cand.path, rel_path);
    MediaItem {
        id,
        path: cand.path.clone(),
        rel_path: rel_path.to_path_buf(),
        parent_dir,
        file_name,
        stem,
        kind: cached.kind,
        size_bytes: cand.size_bytes,
        width: cached.width,
        height: cached.height,
        format_label: cached.format_label.clone(),
        format_rank: cached.format_rank,
        blake3: cached.blake3,
        visual_hash: cached.visual_hash,
        video_meta: cached.video_meta.clone(),
        video_fingerprint: cached.video_fingerprint.clone(),
        exif_datetime: cached.exif_datetime,
        mtime: cand.mtime,
        has_exif: cached.has_exif,
    }
}

fn process_candidate(
    id: usize,
    cand: &CandidateFile,
    rel_path: &Path,
    exact_only: bool,
) -> Result<(MediaItem, CachedEntry)> {
    let blake3 = hash_file_blake3(&cand.path)?;
    let (file_name, stem, parent_dir) = path_parts(&cand.path, rel_path);

    let item = match cand.kind {
        MediaKind::Image => {
            let exif_info = read_exif_info(&cand.path);
            let (width, height, visual_hash) = if exact_only {
                let (w, h) = read_image_dimensions(&cand.path, exif_info.orientation)?;
                (w, h, VisualHash { phash: 0, dhash: 0 })
            } else {
                let oriented = decode_image_oriented(&cand.path, exif_info.orientation)?;
                let w = oriented.width();
                let h = oriented.height();
                let vh = compute_visual_hash(&oriented);
                (w, h, vh)
            };
            let (format_label, format_rank) = image_format_tier(&cand.path);

            MediaItem {
                id,
                path: cand.path.clone(),
                rel_path: rel_path.to_path_buf(),
                parent_dir,
                file_name,
                stem,
                kind: MediaKind::Image,
                size_bytes: cand.size_bytes,
                width,
                height,
                format_label,
                format_rank,
                blake3,
                visual_hash,
                video_meta: None,
                video_fingerprint: None,
                exif_datetime: exif_info.datetime,
                mtime: cand.mtime,
                has_exif: exif_info.has_exif,
            }
        }
        MediaKind::Video => {
            let (width, height, video_meta, creation_time) = if ffprobe_available() {
                let (w, h, meta, ct) = probe_video(&cand.path)?;
                (w, h, Some(meta), ct)
            } else if exact_only {
                (0, 0, None, None)
            } else {
                anyhow::bail!(
                    "Video visual scanning requires `ffprobe` and `ffmpeg` in PATH (or pass --exact)"
                );
            };

            let (visual_hash, video_fingerprint) = if exact_only {
                (VisualHash { phash: 0, dhash: 0 }, None)
            } else {
                let dur = video_meta.as_ref().map(|m| m.duration_secs).unwrap_or(0.0);
                let fp = compute_video_fingerprint(&cand.path, dur)?;
                let rep = fp
                    .frame_hashes
                    .get(fp.frame_hashes.len() / 2)
                    .copied()
                    .unwrap_or(VisualHash { phash: 0, dhash: 0 });
                (rep, Some(fp))
            };

            let (format_label, format_rank) = video_format_tier(&cand.path);

            MediaItem {
                id,
                path: cand.path.clone(),
                rel_path: rel_path.to_path_buf(),
                parent_dir,
                file_name,
                stem,
                kind: MediaKind::Video,
                size_bytes: cand.size_bytes,
                width,
                height,
                format_label,
                format_rank,
                blake3,
                visual_hash,
                video_meta,
                video_fingerprint,
                exif_datetime: creation_time,
                mtime: cand.mtime,
                has_exif: creation_time.is_some(),
            }
        }
    };

    let cache_entry = CachedEntry {
        size_bytes: cand.size_bytes,
        mtime_secs: cand.mtime_secs,
        mtime_nanos: cand.mtime_nanos,
        kind: item.kind,
        width: item.width,
        height: item.height,
        format_label: item.format_label.clone(),
        format_rank: item.format_rank,
        blake3: item.blake3,
        visual_hash: item.visual_hash,
        video_fingerprint: item.video_fingerprint.clone(),
        video_meta: item.video_meta.clone(),
        exif_datetime: item.exif_datetime,
        has_exif: item.has_exif,
        has_visual_data: !exact_only,
    };

    Ok((item, cache_entry))
}

fn path_parts(path: &Path, rel_path: &Path) -> (String, String, PathBuf) {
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
    let parent_dir = rel_path.parent().map(Path::to_path_buf).unwrap_or_default();
    (file_name, stem, parent_dir)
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
