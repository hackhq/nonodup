use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;

use crate::model::{Action, DuplicateGroup, MediaItem, MediaKind, ScoreBreakdown};

static STEM_SEQ_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?)(\d+)$").expect("valid regex"));

static COPY_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\(\d+\)|[-_\s](copy|dup|duplicate|edited)(\s*\d*)?)$").expect("valid regex")
});

static CHAT_FILENAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(received_\d+|img-\d{8}-wa\d+|fb_img_\d+|[0-9a-f]{16,}|[0-9a-f]{8}-[0-9a-f-]{27})$",
    )
    .expect("valid regex")
});

const CLUTTER_DIRS: &[&str] = &[
    "downloads",
    "download",
    "misc",
    "temp",
    "tmp",
    "unsorted",
    "whatsapp",
    "line",
    "telegram",
    "messenger",
    "desktop",
    "duplicates",
    "copy",
];

const THIRTY_MIN_SECS: i64 = 30 * 60;

#[derive(Debug, Clone)]
struct ParsedStem {
    prefix: String,
    number: Option<u64>,
    is_copy_name: bool,
    is_chat_name: bool,
}

fn parse_stem(stem: &str) -> ParsedStem {
    let is_copy_name = COPY_SUFFIX_RE.is_match(stem);
    let is_chat_name = CHAT_FILENAME_RE.is_match(stem);

    // Strip trailing copy indicator only for recognizing clutter; series detection intentionally
    // requires clean prefix+digits (so `IMG_1042 (1)` does NOT join `IMG_1041..1043`).
    if !is_copy_name {
        if let Some(caps) = STEM_SEQ_RE.captures(stem) {
            let prefix = caps
                .get(1)
                .map(|m| m.as_str().to_ascii_lowercase())
                .unwrap_or_default();
            let num = caps.get(2).and_then(|m| m.as_str().parse::<u64>().ok());
            if let Some(number) = num {
                return ParsedStem {
                    prefix,
                    number: Some(number),
                    is_copy_name,
                    is_chat_name,
                };
            }
        }
    }

    ParsedStem {
        prefix: stem.to_ascii_lowercase(),
        number: None,
        is_copy_name,
        is_chat_name,
    }
}

struct FolderIndex {
    series_numbers: HashMap<String, BTreeSet<u64>>,
    prefix_counts: HashMap<String, usize>,
    exif_timestamps: Vec<i64>,
    exif_day_counts: HashMap<NaiveDate, usize>,
    mtime_timestamps: Vec<i64>,
}

impl FolderIndex {
    fn new() -> Self {
        Self {
            series_numbers: HashMap::new(),
            prefix_counts: HashMap::new(),
            exif_timestamps: Vec::new(),
            exif_day_counts: HashMap::new(),
            mtime_timestamps: Vec::new(),
        }
    }
}

/// Folder-wide context built from *all* discovered images (including non-duplicates)
/// so neighboring photos in a series protect a matching photo inside the series.
pub struct SeriesContext {
    folders: HashMap<PathBuf, FolderIndex>,
}

impl SeriesContext {
    pub fn build(all_items: &[MediaItem]) -> Self {
        let mut folders: HashMap<PathBuf, FolderIndex> = HashMap::new();

        for item in all_items {
            let idx = folders
                .entry(item.parent_dir.clone())
                .or_insert_with(FolderIndex::new);

            let parsed = parse_stem(&item.stem);
            if let Some(num) = parsed.number {
                idx.series_numbers
                    .entry(parsed.prefix.clone())
                    .or_default()
                    .insert(num);
                *idx.prefix_counts.entry(parsed.prefix).or_insert(0) += 1;
            }

            if let Some(exif_dt) = item.exif_datetime {
                idx.exif_timestamps.push(exif_dt.and_utc().timestamp());
                *idx.exif_day_counts.entry(exif_dt.date()).or_insert(0) += 1;
            } else if let Some(mtime) = item.mtime {
                idx.mtime_timestamps.push(mtime.timestamp());
            }
        }

        for folder in folders.values_mut() {
            folder.exif_timestamps.sort_unstable();
            folder.mtime_timestamps.sort_unstable();
        }

        Self { folders }
    }

    fn count_nearby_timestamps(sorted: &[i64], ts: i64) -> usize {
        if sorted.is_empty() {
            return 0;
        }
        let low = sorted.partition_point(|&t| t < ts - THIRTY_MIN_SECS);
        let high = sorted.partition_point(|&t| t <= ts + THIRTY_MIN_SECS);
        // Subtract 1 to exclude the item itself.
        high.saturating_sub(low).saturating_sub(1)
    }

    pub fn score_member(
        &self,
        item: &MediaItem,
        max_pixels_in_group: u64,
        max_bpp_in_group: f64,
        max_bitrate_in_group: u64,
        oldest_ts_in_group: Option<i64>,
    ) -> ScoreBreakdown {
        let mut reasons = Vec::new();
        let parsed = parse_stem(&item.stem);
        let folder = self.folders.get(&item.parent_dir);

        // 1. Series continuity (highest priority)
        let mut series_score = 0_i32;
        if let (Some(folder), Some(num)) = (folder, parsed.number) {
            if let Some(nums) = folder.series_numbers.get(&parsed.prefix) {
                let has_prev = num.checked_sub(1).is_some_and(|n| nums.contains(&n));
                let has_next = num.checked_add(1).is_some_and(|n| nums.contains(&n));

                if has_prev && has_next {
                    series_score += 55;
                    reasons.push(format!("Series {}..{}", num - 1, num + 1));
                } else if has_prev || has_next {
                    series_score += 45;
                    let neighbor = if has_prev { num - 1 } else { num + 1 };
                    reasons.push(format!("Series neighbor #{neighbor}"));
                } else {
                    let lo = num.saturating_sub(5);
                    let hi = num.saturating_add(5);
                    let near = nums.range(lo..=hi).any(|&n| n != num);
                    if near {
                        series_score += 30;
                        reasons.push("Sequence ±5".to_string());
                    }
                }
            }

            let prefix_count = folder
                .prefix_counts
                .get(&parsed.prefix)
                .copied()
                .unwrap_or(0);
            if prefix_count >= 3 {
                series_score += 25;
                reasons.push(format!("Folder series ({prefix_count} files)"));
            }
        }

        // 2. Temporal continuity
        let mut temporal_score = 0_i32;
        if let Some(folder) = folder {
            if let Some(exif_dt) = item.exif_datetime {
                let ts = exif_dt.and_utc().timestamp();
                let nearby = Self::count_nearby_timestamps(&folder.exif_timestamps, ts);
                if nearby >= 3 {
                    temporal_score += 30;
                    reasons.push(format!("EXIF cluster ({nearby} nearby)"));
                } else if nearby >= 1 {
                    temporal_score += 18;
                    reasons.push(format!("EXIF nearby ({nearby})"));
                }

                let day_count = folder
                    .exif_day_counts
                    .get(&exif_dt.date())
                    .copied()
                    .unwrap_or(0);
                if day_count >= 5 {
                    temporal_score += 12;
                    reasons.push(format!("Same-day album ({day_count})"));
                }
            } else if let Some(mtime) = item.mtime {
                let nearby =
                    Self::count_nearby_timestamps(&folder.mtime_timestamps, mtime.timestamp());
                if nearby >= 3 {
                    temporal_score += 12;
                    reasons.push(format!("Time cluster ({nearby} nearby)"));
                } else if nearby >= 1 {
                    temporal_score += 6;
                }
            }
        }

        // 3. Copy / clutter penalties
        let mut penalty = 0_i32;
        if parsed.is_copy_name {
            penalty -= 35;
            reasons.push("Copy filename".to_string());
        }
        if parsed.is_chat_name {
            penalty -= 20;
            reasons.push("App/chat filename".to_string());
        }
        let in_clutter_dir = item.parent_dir.components().any(|comp| {
            let name = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
            CLUTTER_DIRS.contains(&name.as_str())
        });
        if in_clutter_dir {
            penalty -= 15;
            reasons.push("Temp/chat folder".to_string());
        }

        // 4. Media quality (secondary, max ~40 pts)
        let mut quality_score = 0_i32;
        match item.kind {
            MediaKind::Image => {
                if max_pixels_in_group > 0 {
                    let res_pts =
                        ((item.pixels() as f64 / max_pixels_in_group as f64) * 20.0).round() as i32;
                    quality_score += res_pts.clamp(0, 20);
                }
                quality_score += i32::from(item.format_rank);

                if item.pixels() > 0 && max_bpp_in_group > 0.0 {
                    let bpp = item.size_bytes as f64 / item.pixels() as f64;
                    let bpp_pts = ((bpp / max_bpp_in_group) * 7.0).round() as i32;
                    quality_score += bpp_pts.clamp(0, 7);
                }
                if item.has_exif {
                    quality_score += 5;
                    reasons.push("Has EXIF".to_string());
                }
            }
            MediaKind::Video => {
                if max_pixels_in_group > 0 {
                    let res_pts =
                        ((item.pixels() as f64 / max_pixels_in_group as f64) * 16.0).round() as i32;
                    quality_score += res_pts.clamp(0, 16);
                }
                if let Some(ref vm) = item.video_meta {
                    if max_bitrate_in_group > 0 && vm.bitrate > 0 {
                        let br_pts = ((vm.bitrate as f64 / max_bitrate_in_group as f64) * 10.0)
                            .round() as i32;
                        quality_score += br_pts.clamp(0, 10);
                    }
                    let codec_lower = vm.codec.to_ascii_lowercase();
                    let codec_pts = match codec_lower.as_str() {
                        "av1" | "hevc" | "h265" | "prores" => 6,
                        "vp9" | "h264" | "avc1" => 5,
                        _ => 2,
                    };
                    quality_score += codec_pts;

                    let fps_pts = if vm.fps >= 50.0 {
                        3
                    } else if vm.fps >= 29.0 {
                        2
                    } else {
                        1
                    };
                    quality_score += fps_pts;

                    if vm.has_audio {
                        quality_score += 5;
                        reasons.push("Has audio".to_string());
                    }
                    if !vm.codec.is_empty() && vm.codec != "unknown" {
                        reasons.push(format!(
                            "{} {:.0}fps",
                            vm.codec.to_ascii_uppercase(),
                            vm.fps
                        ));
                    }
                } else {
                    quality_score += i32::from(item.format_rank);
                }
            }
        }

        // 5. Tiebreaker (max 5 pts): older capture/mtime & shallower path
        let mut tiebreaker = 0_i32;
        if let (Some(ts), Some(oldest)) = (item.best_timestamp(), oldest_ts_in_group) {
            if ts == oldest {
                tiebreaker += 3;
            } else if ts <= oldest + 60 {
                tiebreaker += 1;
            }
        }
        let depth = item.rel_path.components().count();
        if depth <= 2 {
            tiebreaker += 2;
        } else if depth == 3 {
            tiebreaker += 1;
        }

        let total = series_score + temporal_score + quality_score + penalty + tiebreaker;

        ScoreBreakdown {
            series_score,
            temporal_score,
            quality_score,
            penalty,
            tiebreaker,
            total,
            reasons,
        }
    }
}

pub fn score_groups(all_items: &[MediaItem], groups: &mut [DuplicateGroup]) {
    let context = SeriesContext::build(all_items);

    for group in groups.iter_mut() {
        let max_pixels = group
            .members
            .iter()
            .map(|m| m.item.pixels())
            .max()
            .unwrap_or(0);

        let max_bpp = group
            .members
            .iter()
            .filter(|m| m.item.pixels() > 0)
            .map(|m| m.item.size_bytes as f64 / m.item.pixels() as f64)
            .fold(0.0_f64, f64::max);

        let max_bitrate = group
            .members
            .iter()
            .filter_map(|m| m.item.video_meta.as_ref().map(|v| v.bitrate))
            .max()
            .unwrap_or(0);

        let oldest_ts = group
            .members
            .iter()
            .filter_map(|m| m.item.best_timestamp())
            .min();

        for member in &mut group.members {
            member.score =
                context.score_member(&member.item, max_pixels, max_bpp, max_bitrate, oldest_ts);
        }

        // Highest total score first; deterministic tie-break on relative path.
        group.members.sort_by(|a, b| {
            b.score
                .total
                .cmp(&a.score.total)
                .then_with(|| a.item.rel_path.cmp(&b.item.rel_path))
        });

        for (idx, member) in group.members.iter_mut().enumerate() {
            let rec = if idx == 0 {
                Action::Keep
            } else {
                Action::Trash
            };
            member.recommended = rec;
            member.action = rec;
        }
    }

    // Show groups with highest reclaimable space first, then renumber IDs cleanly.
    groups.sort_by(|a, b| {
        b.reclaimable_bytes()
            .cmp(&a.reclaimable_bytes())
            .then_with(|| a.members[0].item.rel_path.cmp(&b.members[0].item.rel_path))
    });
    for (idx, group) in groups.iter_mut().enumerate() {
        group.id = idx + 1;
    }
}
