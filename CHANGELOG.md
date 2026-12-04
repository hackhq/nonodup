# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.0] - 2026-12-04

### Added

- **Series-First Scoring Engine:** Evaluates full folder trees so neighboring sequence files (`IMG_1041`..`IMG_1043`), EXIF time clusters, and higher-quality originals are protected while copy filenames (`(1)`, `-copy`, `-edited`), chat clutter, and temporary folders are prioritized for quarantine.
- **Image, HEIC/RAW & Video Deduplication:**
  - Native image decoding for `JPEG`, `PNG`, `WebP`, `GIF`, `BMP`, `TIFF`, and `AVIF`.
  - Apple `HEIC`/`HEIF` and Camera RAW (`DNG`, `CR2`, `CR3`, `NEF`, `ARW`, `ORF`, `RW2`, `RAF`, `PEF`, `SRW`) support via `heif-convert` / `magick` / `ffmpeg` / `dcraw`.
  - Multi-frame proportional video fingerprinting (`10%..90%`) and stream metadata scoring via `ffmpeg` / `ffprobe` (`MP4`, `MKV`, `MOV`, `AVI`, `WebM`, `M4V`, `TS`, etc.).
- **Visual 100% Default & Exact BLAKE3 Modes:** Combines `BLAKE3` exact hashing with 64-bit DCT `pHash` + `dHash` indexed in a BK-Tree (`--threshold 0..=64`), plus a fast `--exact` byte-for-byte mode.
- **Persistent Hash Cache:** Caches hashes by `(path, size, mtime)` in the OS cache directory with automatic upgrades from `--exact` entries when switching to visual mode (`--no-cache`, `--cache-file`).
- **Amethyst Dusk Interactive TUI & Rich CLI:**
  - Live scan dashboard with progress gauge, throughput sparkline, peak speed, pause/resume (`p` / `Space`), and recent-files feed.
  - Side-by-side image and video thumbnail preview (`Kitty`, `Ghostty`, `WezTerm`, `iTerm2`, `Sixel`, or Unicode halfblocks fallback), live group filtering (`/`), external viewer (`o`), and per-component score breakdown.
  - `--cli` mode with `indicatif` progress bars and `--dry-run` / `--yes` support.
- **Safe `<target>_trash/` Quarantine & 1-Command Undo:** Moves duplicates while preserving directory hierarchy, writes `manifest.json` atomically (including partial-failure protection), never overwrites existing files on restore, and provides `nonodup undo`.
- **Automated Cross-Platform GitHub Releases:** GitHub Actions release pipeline producing `.tar.gz`/`.zip` archives and `SHA256SUMS.txt` for Linux (`x86_64`), macOS (`aarch64` & `x86_64`), and Windows (`x86_64`).
