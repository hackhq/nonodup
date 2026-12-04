use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "nonodup",
    version,
    about = "Series-aware visual duplicate image & video finder with safe <target>_trash quarantine"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MediaFilter {
    All,
    Images,
    Videos,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Scan a folder for visual/exact duplicate images & videos and move lower-priority duplicates to <target>_trash/
    Scan(ScanArgs),
    /// Restore previously moved files from a trash directory using its manifest.json
    Undo(UndoArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ScanArgs {
    /// Target directory to scan for duplicate images & videos
    pub path: PathBuf,

    /// Maximum perceptual hash Hamming distance (0..=64); 0 = 100% visual pHash match (default), higher values allow looser matches (e.g., 2-6 for recompressed/resized photos)
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=64))]
    pub threshold: u32,

    /// Only match byte-for-byte identical files using BLAKE3 (skips perceptual hashing; much faster)
    #[arg(long)]
    pub exact: bool,

    /// Custom trash directory (defaults to <target>_trash next to the target directory)
    #[arg(long)]
    pub trash_dir: Option<PathBuf>,

    /// Use rich CLI progress and summary output instead of the interactive TUI
    #[arg(long)]
    pub cli: bool,

    /// Preview duplicates and scoring without moving any files
    #[arg(long)]
    pub dry_run: bool,

    /// Automatically confirm moving files in --cli mode (ignored with --dry-run)
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// Ignore media files smaller than this size in bytes
    #[arg(long, default_value_t = 1024)]
    pub min_size: u64,

    /// Media types to scan: all (images + videos), images, or videos
    #[arg(long, value_enum, default_value_t = MediaFilter::All)]
    pub media: MediaFilter,

    /// Disable the persistent hash cache and recompute everything
    #[arg(long)]
    pub no_cache: bool,

    /// Custom path for the persistent hash cache file
    #[arg(long)]
    pub cache_file: Option<PathBuf>,

    /// Number of worker threads (defaults to Rayon's automatic core count)
    #[arg(long)]
    pub threads: Option<usize>,
}

#[derive(Debug, Clone, Args)]
pub struct UndoArgs {
    /// Trash directory containing manifest.json (e.g. ./Photos_trash)
    pub trash_dir: PathBuf,

    /// Preview what would be restored without moving any files
    #[arg(long)]
    pub dry_run: bool,
}

/// Resolve the default sibling trash directory `<parent>/<target_name>_trash`.
///
/// Normalizes trailing slashes and relative paths like `.` so the trash directory
/// always sits beside the target directory rather than inside it.
pub fn resolve_default_trash_dir(target: &Path) -> Result<PathBuf> {
    let canonical = target
        .canonicalize()
        .with_context(|| format!("Failed to access target path: {}", target.display()))?;

    let name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("nonodup");

    let parent = canonical
        .parent()
        .context("Cannot determine parent directory for root path")?;

    Ok(parent.join(format!("{name}_trash")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_trash_dir_is_sibling_and_handles_trailing_slash() {
        let tmp = TempDir::new().unwrap();
        let photos = tmp.path().join("Photos");
        std::fs::create_dir(&photos).unwrap();

        let with_slash = PathBuf::from(format!("{}/", photos.display()));
        let resolved = resolve_default_trash_dir(&with_slash).unwrap();
        assert_eq!(
            resolved,
            tmp.path().canonicalize().unwrap().join("Photos_trash")
        );
    }

    #[test]
    fn default_threshold_is_zero_and_exact_flag_parses() {
        let cli_default = Cli::parse_from(["nonodup", "scan", "."]);
        match cli_default.command {
            Command::Scan(args) => {
                assert_eq!(args.threshold, 0);
                assert!(!args.exact);
                assert_eq!(args.media, MediaFilter::All);
                assert!(!args.no_cache);
            }
            _ => panic!("expected scan command"),
        }

        let cli_exact = Cli::parse_from([
            "nonodup",
            "scan",
            ".",
            "--exact",
            "--media",
            "videos",
            "--no-cache",
        ]);
        match cli_exact.command {
            Command::Scan(args) => {
                assert!(args.exact);
                assert_eq!(args.media, MediaFilter::Videos);
                assert!(args.no_cache);
            }
            _ => panic!("expected scan command"),
        }
    }
}
