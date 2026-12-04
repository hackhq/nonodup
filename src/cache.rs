use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::model::{MediaKind, VideoFingerprint, VideoMetadata, VisualHash};

const CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedEntry {
    pub size_bytes: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub format_label: String,
    pub format_rank: u8,
    pub blake3: [u8; 32],
    pub visual_hash: VisualHash,
    pub video_fingerprint: Option<VideoFingerprint>,
    pub video_meta: Option<VideoMetadata>,
    pub exif_datetime: Option<NaiveDateTime>,
    pub has_exif: bool,
    pub has_visual_data: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashCache {
    pub version: u32,
    pub entries: HashMap<PathBuf, CachedEntry>,
}

impl Default for HashCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            entries: HashMap::new(),
        }
    }
}

impl HashCache {
    /// Load cache from disk, returning an empty cache if missing, corrupt, or version-mismatched.
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(cache) if cache.version == CACHE_VERSION => cache,
            _ => Self::default(),
        }
    }

    /// Look up a cached entry matching `(path, size, mtime)`.
    ///
    /// When `require_visual` is true, entries created during `--exact` mode (`!has_visual_data`)
    /// are treated as cache misses so they get upgraded with full perceptual hashes.
    pub fn get_valid(
        &self,
        path: &Path,
        size_bytes: u64,
        mtime_secs: i64,
        mtime_nanos: u32,
        require_visual: bool,
    ) -> Option<&CachedEntry> {
        let entry = self.entries.get(path)?;
        if entry.size_bytes != size_bytes
            || entry.mtime_secs != mtime_secs
            || entry.mtime_nanos != mtime_nanos
        {
            return None;
        }
        if require_visual && !entry.has_visual_data {
            return None;
        }
        Some(entry)
    }

    pub fn upsert(&mut self, path: PathBuf, entry: CachedEntry) {
        self.entries.insert(path, entry);
    }

    /// Atomically persist the cache via a sibling temporary file + rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create cache dir {}", parent.display()))?;
        }
        let tmp_path = path.with_extension("json.tmp");
        let payload = serde_json::to_string(self)?;
        fs::write(&tmp_path, payload)
            .with_context(|| format!("Failed to write cache temp file {}", tmp_path.display()))?;
        fs::rename(&tmp_path, path)
            .with_context(|| format!("Failed to commit cache file {}", path.display()))?;
        Ok(())
    }
}

/// Extract `(secs, nanos)` mtime from file metadata for cache key comparison.
pub fn file_mtime_parts(meta: &fs::Metadata) -> Option<(i64, u32)> {
    let modified = meta.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => Some((d.as_secs() as i64, d.subsec_nanos())),
        Err(err) => {
            let d = err.duration();
            Some((-(d.as_secs() as i64), d.subsec_nanos()))
        }
    }
}

/// Resolve the default per-user cache file path using standard OS environment variables.
pub fn default_cache_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return Some(PathBuf::from(local).join("nonodup").join("cache_v1.json"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return Some(
                PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("nonodup")
                    .join("cache_v1.json"),
            );
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("nonodup").join("cache_v1.json"));
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".cache")
            .join("nonodup")
            .join("cache_v1.json")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn cache_roundtrip_and_visual_upgrade_check() {
        let tmp = TempDir::new().unwrap();
        let cache_file = tmp.path().join("nested/cache.json");
        let item_path = PathBuf::from("/tmp/photo.png");

        let mut cache = HashCache::default();
        cache.upsert(
            item_path.clone(),
            CachedEntry {
                size_bytes: 1234,
                mtime_secs: 100,
                mtime_nanos: 50,
                kind: MediaKind::Image,
                width: 800,
                height: 600,
                format_label: "PNG".to_string(),
                format_rank: 8,
                blake3: [7; 32],
                visual_hash: VisualHash { phash: 0, dhash: 0 },
                video_fingerprint: None,
                video_meta: None,
                exif_datetime: None,
                has_exif: false,
                has_visual_data: false,
            },
        );
        cache.save(&cache_file).unwrap();

        let loaded = HashCache::load(&cache_file);
        assert!(loaded.get_valid(&item_path, 1234, 100, 50, false).is_some());
        assert!(loaded.get_valid(&item_path, 1234, 100, 50, true).is_none());
        assert!(loaded.get_valid(&item_path, 9999, 100, 50, false).is_none());
    }
}
