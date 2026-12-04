use std::path::PathBuf;

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Image,
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualHash {
    pub phash: u64,
    pub dhash: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMetadata {
    pub duration_secs: f64,
    pub bitrate: u64,
    pub fps: f64,
    pub codec: String,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoFingerprint {
    pub frame_hashes: Vec<VisualHash>,
}

#[derive(Debug, Clone)]
pub struct MediaItem {
    pub id: usize,
    pub path: PathBuf,
    pub rel_path: PathBuf,
    pub parent_dir: PathBuf,
    pub file_name: String,
    pub stem: String,
    pub kind: MediaKind,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub format_label: String,
    pub format_rank: u8,
    pub blake3: [u8; 32],
    pub visual_hash: VisualHash,
    pub video_meta: Option<VideoMetadata>,
    pub video_fingerprint: Option<VideoFingerprint>,
    pub exif_datetime: Option<NaiveDateTime>,
    pub mtime: Option<DateTime<Utc>>,
    pub has_exif: bool,
}

impl MediaItem {
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub fn best_timestamp(&self) -> Option<i64> {
        if let Some(exif_dt) = self.exif_datetime {
            return Some(exif_dt.and_utc().timestamp());
        }
        self.mtime.map(|dt| dt.timestamp())
    }

    pub fn display_timestamp(&self) -> String {
        if let Some(exif_dt) = self.exif_datetime {
            return exif_dt.format("%Y-%m-%d %H:%M:%S").to_string();
        }
        if let Some(mtime) = self.mtime {
            return mtime.format("%Y-%m-%d %H:%M (mtime)").to_string();
        }
        "unknown".to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Exact,
    Visual { max_distance: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Keep,
    Trash,
}

#[derive(Debug, Clone)]
pub struct ScoreBreakdown {
    pub series_score: i32,
    pub temporal_score: i32,
    pub quality_score: i32,
    pub penalty: i32,
    pub tiebreaker: i32,
    pub total: i32,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GroupMember {
    pub item: MediaItem,
    pub score: ScoreBreakdown,
    pub action: Action,
    pub recommended: Action,
}

#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    pub id: usize,
    pub match_kind: MatchKind,
    pub similarity_pct: u8,
    pub members: Vec<GroupMember>,
}

impl DuplicateGroup {
    pub fn reclaimable_bytes(&self) -> u64 {
        self.members
            .iter()
            .filter(|m| m.action == Action::Trash)
            .map(|m| m.item.size_bytes)
            .sum()
    }

    pub fn trash_count(&self) -> usize {
        self.members
            .iter()
            .filter(|m| m.action == Action::Trash)
            .count()
    }

    pub fn keep_count(&self) -> usize {
        self.members
            .iter()
            .filter(|m| m.action == Action::Keep)
            .count()
    }

    pub fn primary_keep_index(&self) -> Option<usize> {
        self.members.iter().position(|m| m.action == Action::Keep)
    }

    pub fn reset_to_recommended(&mut self) {
        for member in &mut self.members {
            member.action = member.recommended;
        }
    }

    pub fn keep_all(&mut self) {
        for member in &mut self.members {
            member.action = Action::Keep;
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScanWarning {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ScanResult {
    pub source_root: PathBuf,
    pub trash_dir: PathBuf,
    pub total_discovered: usize,
    pub total_processed: usize,
    pub cache_hits: usize,
    pub warnings: Vec<ScanWarning>,
    pub groups: Vec<DuplicateGroup>,
    pub elapsed_secs: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanPhase {
    Discovering,
    Hashing,
    Clustering,
    Scoring,
    Done,
}

impl ScanPhase {
    pub fn label(self) -> &'static str {
        match self {
            ScanPhase::Discovering => "Phase 1/4: Discovering media",
            ScanPhase::Hashing => "Phase 2/4: Hashing & metadata",
            ScanPhase::Clustering => "Phase 3/4: Visual clustering",
            ScanPhase::Scoring => "Phase 4/4: Series-first scoring",
            ScanPhase::Done => "Complete",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ScanEvent {
    PhaseChanged(ScanPhase),
    Discovered(usize),
    Hashed {
        done: usize,
        total: usize,
        rel_path: String,
        resolution: String,
        exif_label: String,
        had_error: bool,
    },
    Finished(ScanResult),
    Failed(String),
    Cancelled,
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".to_string();
    }
    if secs < 60.0 {
        return format!("{secs:.1}s");
    }
    let total = secs.round() as u64;
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let rem = total % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}
