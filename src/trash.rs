use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::model::{Action, DuplicateGroup};

pub const MANIFEST_FILENAME: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashedEntry {
    pub original_path: PathBuf,
    pub trash_path: PathBuf,
    pub size_bytes: u64,
    pub moved_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashManifest {
    pub version: u32,
    pub created_at: DateTime<Utc>,
    pub source_root: PathBuf,
    pub trash_dir: PathBuf,
    pub entries: Vec<TrashedEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct MoveReport {
    pub moved_count: usize,
    pub moved_bytes: u64,
    pub trash_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UndoReport {
    pub restored_count: usize,
    pub restored_bytes: u64,
    pub skipped: Vec<String>,
    pub remaining_entries: usize,
}

/// Move all members marked `Action::Trash` to `<trash_dir>/<rel_path>` and write/append `manifest.json`.
pub fn move_to_trash(
    groups: &[DuplicateGroup],
    source_root: &Path,
    trash_dir: &Path,
    dry_run: bool,
) -> Result<MoveReport> {
    let mut report = MoveReport {
        trash_dir: trash_dir.to_path_buf(),
        manifest_path: trash_dir.join(MANIFEST_FILENAME),
        ..Default::default()
    };

    let targets: Vec<_> = groups
        .iter()
        .flat_map(|g| g.members.iter())
        .filter(|m| m.action == Action::Trash)
        .collect();

    if targets.is_empty() {
        return Ok(report);
    }

    if dry_run {
        for m in &targets {
            report.moved_count += 1;
            report.moved_bytes += m.item.size_bytes;
        }
        return Ok(report);
    }

    fs::create_dir_all(trash_dir)
        .with_context(|| format!("Failed to create trash directory {}", trash_dir.display()))?;

    let mut manifest = if report.manifest_path.exists() {
        let raw = fs::read_to_string(&report.manifest_path)
            .with_context(|| format!("Failed to read {}", report.manifest_path.display()))?;
        serde_json::from_str::<TrashManifest>(&raw).unwrap_or_else(|_| TrashManifest {
            version: 1,
            created_at: Utc::now(),
            source_root: source_root.to_path_buf(),
            trash_dir: trash_dir.to_path_buf(),
            entries: Vec::new(),
        })
    } else {
        TrashManifest {
            version: 1,
            created_at: Utc::now(),
            source_root: source_root.to_path_buf(),
            trash_dir: trash_dir.to_path_buf(),
            entries: Vec::new(),
        }
    };

    for m in targets {
        if !m.item.path.exists() {
            report
                .skipped
                .push(format!("Missing source file: {}", m.item.path.display()));
            continue;
        }

        let desired_dest = trash_dir.join(&m.item.rel_path);
        let move_step = (|| -> Result<PathBuf> {
            if let Some(parent) = desired_dest.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Failed to create {}", parent.display()))?;
            }
            let dest = unique_destination(&desired_dest);
            move_file_safe(&m.item.path, &dest, m.item.size_bytes)?;
            Ok(dest)
        })();

        let dest = match move_step {
            Ok(dest) => dest,
            Err(err) => {
                if report.moved_count > 0 {
                    let _ = write_manifest_atomic(&report.manifest_path, &manifest);
                }
                return Err(err);
            }
        };

        manifest.entries.push(TrashedEntry {
            original_path: m.item.path.clone(),
            trash_path: dest,
            size_bytes: m.item.size_bytes,
            moved_at: Utc::now(),
        });
        report.moved_count += 1;
        report.moved_bytes += m.item.size_bytes;
    }

    if report.moved_count > 0 {
        write_manifest_atomic(&report.manifest_path, &manifest)?;
    }

    Ok(report)
}

/// Restore files recorded in `<trash_dir>/manifest.json` back to their original paths.
pub fn undo_trash(trash_dir: &Path, dry_run: bool) -> Result<UndoReport> {
    let manifest_path = trash_dir.join(MANIFEST_FILENAME);
    let raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("No manifest found at {}", manifest_path.display()))?;
    let mut manifest: TrashManifest = serde_json::from_str(&raw)
        .with_context(|| format!("Invalid manifest format in {}", manifest_path.display()))?;

    let mut report = UndoReport::default();
    let mut unmoved = Vec::new();
    let mut iter = manifest.entries.into_iter().rev();

    while let Some(entry) = iter.next() {
        if !entry.trash_path.exists() {
            report.skipped.push(format!(
                "Missing trashed file: {}",
                entry.trash_path.display()
            ));
            continue;
        }

        if entry.original_path.exists() {
            report.skipped.push(format!(
                "Original path already exists (will not overwrite): {}",
                entry.original_path.display()
            ));
            unmoved.push(entry);
            continue;
        }

        if !dry_run {
            let restore_step = (|| -> Result<()> {
                if let Some(parent) = entry.original_path.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("Failed to create {}", parent.display()))?;
                }
                move_file_safe(&entry.trash_path, &entry.original_path, entry.size_bytes)?;
                Ok(())
            })();

            if let Err(err) = restore_step {
                unmoved.push(entry);
                unmoved.extend(iter);
                unmoved.reverse();
                manifest.entries = unmoved;
                let _ = write_manifest_atomic(&manifest_path, &manifest);
                return Err(err);
            }
        } else {
            unmoved.push(entry.clone());
        }

        report.restored_count += 1;
        report.restored_bytes += entry.size_bytes;
    }

    if !dry_run {
        unmoved.reverse();
        report.remaining_entries = unmoved.len();
        if unmoved.is_empty() {
            let _ = fs::remove_file(&manifest_path);
            cleanup_empty_dirs(trash_dir);
        } else {
            manifest.entries = unmoved;
            write_manifest_atomic(&manifest_path, &manifest)?;
        }
    } else {
        report.remaining_entries = unmoved.len();
    }

    Ok(report)
}

fn write_manifest_atomic(path: &Path, manifest: &TrashManifest) -> Result<()> {
    let json = serde_json::to_string_pretty(manifest)?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, json)
        .with_context(|| format!("Failed to write {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| format!("Failed to commit {}", path.display()))?;
    Ok(())
}

fn unique_destination(desired: &Path) -> PathBuf {
    if !desired.exists() {
        return desired.to_path_buf();
    }
    let parent = desired.parent().unwrap_or_else(|| Path::new(""));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = desired.extension().and_then(|e| e.to_str());

    let mut n = 1_u32;
    loop {
        let candidate_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem}_{n}.{e}"),
            _ => format!("{stem}_{n}"),
        };
        let candidate = parent.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

fn move_file_safe(src: &Path, dst: &Path, expected_size: u64) -> Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device(&err) => {
            let copied = fs::copy(src, dst).with_context(|| {
                format!(
                    "Failed cross-device copy from {} to {}",
                    src.display(),
                    dst.display()
                )
            })?;
            anyhow::ensure!(
                copied == expected_size,
                "Cross-device copy size mismatch ({copied} != {expected_size}) for {}",
                src.display()
            );
            fs::remove_file(src).with_context(|| {
                format!(
                    "Copied to {} but failed to remove {}",
                    dst.display(),
                    src.display()
                )
            })?;
            Ok(())
        }
        Err(err) => Err(err)
            .with_context(|| format!("Failed to move {} to {}", src.display(), dst.display())),
    }
}

fn is_cross_device(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(18)
    }
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(17)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn cleanup_empty_dirs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            cleanup_empty_dirs(&path);
        }
    }
    let _ = fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupMember, MatchKind, MediaItem, MediaKind, ScoreBreakdown, VisualHash};
    use tempfile::TempDir;

    fn make_trash_member(source_root: &Path, rel_path: &str, bytes: &[u8]) -> GroupMember {
        let path = source_root.join(rel_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, bytes).unwrap();
        let rel = PathBuf::from(rel_path);
        let file_name = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        let stem = rel
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string();
        let parent_dir = path.parent().unwrap_or(source_root).to_path_buf();

        GroupMember {
            item: MediaItem {
                id: 0,
                path,
                rel_path: rel,
                parent_dir,
                file_name,
                stem,
                kind: MediaKind::Image,
                size_bytes: bytes.len() as u64,
                width: 100,
                height: 100,
                format_label: "JPEG".to_string(),
                format_rank: 1,
                blake3: [0; 32],
                visual_hash: VisualHash { phash: 0, dhash: 0 },
                video_meta: None,
                video_fingerprint: None,
                exif_datetime: None,
                mtime: None,
                has_exif: false,
            },
            score: ScoreBreakdown {
                series_score: 0,
                temporal_score: 0,
                quality_score: 0,
                penalty: 0,
                tiebreaker: 0,
                total: 0,
                reasons: Vec::new(),
            },
            action: Action::Trash,
            recommended: Action::Trash,
        }
    }

    fn make_group(members: Vec<GroupMember>) -> DuplicateGroup {
        DuplicateGroup {
            id: 1,
            match_kind: MatchKind::Exact,
            similarity_pct: 100,
            members,
        }
    }

    #[test]
    fn unique_destination_and_undo_never_overwrites_existing_file() {
        let tmp = TempDir::new().unwrap();
        let source_root = tmp.path().join("Photos");
        let trash_dir = tmp.path().join("Photos_trash");

        let g1 = vec![make_group(vec![make_trash_member(
            &source_root,
            "dup/img.jpg",
            b"first",
        )])];
        let rep1 = move_to_trash(&g1, &source_root, &trash_dir, false).unwrap();
        assert_eq!(rep1.moved_count, 1);
        assert!(trash_dir.join("dup/img.jpg").exists());

        let g2 = vec![make_group(vec![make_trash_member(
            &source_root,
            "dup/img.jpg",
            b"second",
        )])];
        let rep2 = move_to_trash(&g2, &source_root, &trash_dir, false).unwrap();
        assert_eq!(rep2.moved_count, 1);
        assert!(trash_dir.join("dup/img_1.jpg").exists());

        // Recreate original path so undo refuses to overwrite it
        let orig = source_root.join("dup/img.jpg");
        fs::write(&orig, b"existing").unwrap();

        let undo = undo_trash(&trash_dir, false).unwrap();
        assert_eq!(undo.restored_count, 0);
        assert_eq!(undo.remaining_entries, 2);
        assert_eq!(undo.skipped.len(), 2);
        assert_eq!(fs::read(&orig).unwrap(), b"existing");
        assert!(trash_dir.join(MANIFEST_FILENAME).exists());
    }

    #[test]
    fn undo_dry_run_preserves_manifest_and_trashed_files() {
        let tmp = TempDir::new().unwrap();
        let source_root = tmp.path().join("Photos");
        let trash_dir = tmp.path().join("Photos_trash");

        let groups = vec![make_group(vec![make_trash_member(
            &source_root,
            "a/photo.jpg",
            b"payload",
        )])];
        move_to_trash(&groups, &source_root, &trash_dir, false).unwrap();

        let dry = undo_trash(&trash_dir, true).unwrap();
        assert_eq!(dry.restored_count, 1);
        assert_eq!(dry.remaining_entries, 1);
        assert!(!source_root.join("a/photo.jpg").exists());
        assert!(trash_dir.join("a/photo.jpg").exists());
        assert!(trash_dir.join(MANIFEST_FILENAME).exists());
    }

    #[test]
    fn move_to_trash_flushes_manifest_on_partial_failure() {
        let tmp = TempDir::new().unwrap();
        let source_root = tmp.path().join("Photos");
        let trash_dir = tmp.path().join("Photos_trash");
        fs::create_dir_all(&trash_dir).unwrap();
        // Pre-create a regular file named `blocker` so `create_dir_all(trash_dir/blocker)` fails
        fs::write(trash_dir.join("blocker"), b"not-a-dir").unwrap();

        let groups = vec![make_group(vec![
            make_trash_member(&source_root, "ok/a.jpg", b"aaa"),
            make_trash_member(&source_root, "blocker/b.jpg", b"bbb"),
        ])];

        let err = move_to_trash(&groups, &source_root, &trash_dir, false).unwrap_err();
        assert!(err.to_string().contains("Failed to create"));
        assert!(!source_root.join("ok/a.jpg").exists());
        assert!(source_root.join("blocker/b.jpg").exists());
        assert!(trash_dir.join("ok/a.jpg").exists());
        assert!(trash_dir.join(MANIFEST_FILENAME).exists());

        // Remove blocker file and verify undo restores ok/a.jpg cleanly
        fs::remove_file(trash_dir.join("blocker")).unwrap();
        let undo = undo_trash(&trash_dir, false).unwrap();
        assert_eq!(undo.restored_count, 1);
        assert!(source_root.join("ok/a.jpg").exists());
        assert!(!trash_dir.exists());
    }
}
