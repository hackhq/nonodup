```text
 ╭────────╮     ███╗   ██╗  ██████╗  ███╗   ██╗  ██████╗  ██████╗  ██╗   ██╗ ██████╗ 
 │ ╭──────┴─╮   ████╗  ██║ ██╔═══██╗ ████╗  ██║ ██╔═══██╗ ██╔══██╗ ██║   ██║ ██╔══██╗
 │ │  /\  o │   ██╔██╗ ██║ ██║   ██║ ██╔██╗ ██║ ██║   ██║ ██║  ██║ ██║   ██║ ██████╔╝
 │ │ /  \/\ │   ██║╚██╗██║ ██║   ██║ ██║╚██╗██║ ██║   ██║ ██║  ██║ ██║   ██║ ██╔═══╝ 
 ╰─┤/      \│   ██║ ╚████║ ╚██████╔╝ ██║ ╚████║ ╚██████╔╝ ██████╔╝ ╚██████╔╝ ██║     
   ╰────────╯   ╚═╝  ╚═══╝  ╚═════╝  ╚═╝  ╚═══╝  ╚═════╝  ╚═════╝   ╚═════╝  ╚═╝     
```

<div align="center">

**Series-aware visual duplicate image & video finder written in Rust — keep your albums intact, quarantine duplicates to `<target>_trash/`, and review side-by-side in your terminal.**

![Rust](https://img.shields.io/badge/Rust-1.88%2B-A855F7?style=flat-square&logo=rust&logoColor=white)
![License](https://img.shields.io/badge/License-MIT-D8B4FE?style=flat-square)
![CI](https://img.shields.io/github/actions/workflow/status/hackhq/nonodup/ci.yml?style=flat-square&color=A855F7)
[![Release](https://img.shields.io/github/v/release/hackhq/nonodup?style=flat-square&color=A855F7)](https://github.com/hackhq/nonodup/releases/latest)
![Interface](https://img.shields.io/badge/UI-TUI%20%2B%20CLI-E879F9?style=flat-square)
![Platform](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS%20%7C%20Windows-6B469B?style=flat-square)

</div>

---

## Why `nonodup`?

Most duplicate finders only compare file hashes or resolution, which often breaks numbered photo albums (`IMG_1041`, `IMG_1042`, `IMG_1043`) by keeping a stray copy in `Downloads/` instead of the original inside your trip folder.

**`nonodup` is built around two core ideas:**

1. **Series-First Scoring** — Scans *all* photos in your folder tree so neighboring sequence files (`IMG_1041` & `IMG_1043`) and EXIF time clusters protect `IMG_1042` from being marked as a duplicate.
2. **Safe `<target>_trash/` Quarantine + 1-Command Undo** — Never deletes permanently on first pass. Moved files keep their original directory hierarchy inside a sibling `<target>_trash/` folder alongside a `manifest.json` so you can inspect or restore everything anytime with `nonodup undo`.

---

## Key Features

- **Images + Videos + HEIC/RAW**
  - **Images:** Native `JPEG`, `PNG`, `WebP`, `GIF`, `BMP`, `TIFF`, `AVIF`, plus **HEIC/HEIF** (`heif-convert`/`magick`/`ffmpeg`) and **Camera RAW** (`DNG`, `CR2`, `CR3`, `NEF`, `ARW`, `ORF`, `RW2`, `RAF`, `PEF`, `SRW` via `magick`/`ffmpeg`/`dcraw`).
  - **Videos:** Multi-frame proportional visual fingerprinting (`10%..90%` via `ffmpeg`/`ffprobe`) + duration & codec/bitrate/FPS/audio scoring across `MP4`, `MKV`, `MOV`, `AVI`, `WebM`, `M4V`, `TS`.
- **Visual 100% Default (`--threshold 0`) + Exact Mode (`--exact`)**
  - Default mode combines **BLAKE3** exact hashing with **64-bit DCT `pHash` + `dHash`** indexed in a **BK-Tree** — catching identical files, re-saved formats (`PNG` ↔ `JPEG`), and exact visual matches without mixing up burst shots.
  - Want looser matching for resized/recompressed media? Raise `--threshold 2..8`.
  - Want pure byte-for-byte speed? Pass `--exact` to skip full pixel/video decoding and match via `BLAKE3` only.
- **Persistent Hash Cache** — Automatically caches hashes by `(path, size, mtime)` in your OS cache directory so repeat scans finish in seconds (`--no-cache` or `--cache-file` available).
- **Amethyst Dusk Interactive TUI**
  - **Live Scan Dashboard:** Progress gauge, real-time throughput sparkline, peak speed, and dynamic recent-files feed.
  - **Side-by-Side Terminal Preview:** Compare the primary `[KEEP]` image or video thumbnail against each candidate inside the terminal (`Kitty`, `Ghostty`, `WezTerm`, `iTerm2`, `Sixel`, or automatic Unicode halfblocks fallback), with live filter (`/`), external viewer (`o`), and per-component score breakdown.
- **Rich CLI Mode (`--cli`)** — Styled `indicatif` progress bars and colorized group summaries for headless runs or quick piping.
- **Metadata-Aware** — Reads EXIF `DateTimeOriginal`/`Orientation` for images and container `creation_time`/rotation for videos.

---

## Preview

### Interactive TUI — Scan Dashboard

![nonodup TUI Scan Dashboard](assets/tui-scan.png)

### Interactive TUI — Side-by-Side Image Review

![nonodup TUI Side-by-Side Review](assets/tui-review.png)

### Rich CLI Mode (`--cli`)

```text
Group #1 (Visual match 100% (pHash Δ≤0))
  [KEEP]  trip/IMG_1042.png                      4032×3024 · 4.2 MB · score 112 · Series 1041..1043, EXIF cluster (24 nearby)
  [MOVE]  Downloads/IMG_1042 (1).png             4032×3024 · 4.2 MB · score -25 · Copy filename, Temp/chat folder
```

---

## How Series-First Scoring Works

Every duplicate group is ranked using the full folder context (including non-duplicate neighbors):

| Signal | What it checks | Weight |
| --- | --- | --- |
| **Series Continuity** | Sequential neighbors (`n-1` / `n+1`, `±5`) & shared filename prefix in the same folder | **Highest** (`+25` to `+80`) |
| **Temporal Clustering** | EXIF `DateTimeOriginal` within `±30 min` of nearby photos or same-day album | **High** (`+12` to `+42`) |
| **Copy & Clutter Penalties** | `(1)`, `-copy`, `-edited`, chat/app names (`received_*`, `IMG-*-WA*`), `Downloads/` / `LINE/` / `temp/` | **Penalty** (`-15` to `-70`) |
| **Image Quality** | Relative resolution, lossless format tier (`TIFF`/`PNG` > `WebP` > `JPEG` > `GIF`), byte density, EXIF | **Secondary** (`0` to `+40`) |
| **Tie-breaker** | Older timestamp and shallower folder depth | **Up to `+5`** |

The highest-scoring file in each group is marked **`KEEP`**; all others are marked **`TRASH`** (fully toggleable in the TUI before moving).

---

## Installation

### Download prebuilt binary (Recommended)

Grab the latest archive for your platform from [GitHub Releases](https://github.com/hackhq/nonodup/releases/latest) — no Rust toolchain required:

| Platform | Architecture | Archive |
| --- | --- | --- |
| **Linux** | x86_64 | `nonodup-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| **macOS** | Apple Silicon (M1–M4) | `nonodup-<version>-aarch64-apple-darwin.tar.gz` |
| **macOS** | Intel | `nonodup-<version>-x86_64-apple-darwin.tar.gz` |
| **Windows** | x86_64 | `nonodup-<version>-x86_64-pc-windows-msvc.zip` |

#### Linux / macOS

```bash
# Replace <version> and <target> with the archive you downloaded
tar -xzf nonodup-<version>-<target>.tar.gz
cd nonodup-<version>-<target>

# Install into ~/.local/bin (or run ./nonodup directly)
mkdir -p ~/.local/bin
install -m 755 nonodup ~/.local/bin/nonodup
```

> **macOS note:** Because the release binary is unsigned, if Gatekeeper blocks it on first run, clear the quarantine attribute with `xattr -d com.apple.quarantine ~/.local/bin/nonodup`.

#### Windows (PowerShell)

```powershell
Expand-Archive .\nonodup-<version>-x86_64-pc-windows-msvc.zip -DestinationPath .
.\nonodup-<version>-x86_64-pc-windows-msvc\nonodup.exe --help
```

*(Optional)* Verify integrity against `SHA256SUMS.txt` from the same release (`sha256sum -c --ignore-missing SHA256SUMS.txt` on Linux, or compare `shasum -a 256 nonodup-*.tar.gz` against `SHA256SUMS.txt` on macOS).

> **Optional runtime dependencies:** Native images (`JPEG`, `PNG`, `WebP`, `GIF`, `BMP`, `TIFF`, `AVIF`) work out of the box. Install `ffmpeg` (includes `ffprobe`) for **video** fingerprinting, and `heif-convert` / `magick` / `dcraw` for **HEIC & Camera RAW** support.

### Install from source

Requires **Rust 1.88+** (`cargo` / `rustc`).

```bash
git clone https://github.com/hackhq/nonodup.git
cd nonodup
cargo install --path .
```

### Or build a standalone release binary

```bash
cargo build --release
# Binary is at ./target/release/nonodup
```

---

## Usage

### Common Recipes

```bash
# 1. Interactive TUI scan (images + videos, Visual 100% default -> moves to ./Photos_trash/)
nonodup scan ./Photos

# 2. Scan only videos or only images
nonodup scan ./Media --media videos --threshold 4
nonodup scan ./Photos --media images

# 3. Preview matches safely without moving anything
nonodup scan ./Photos --dry-run

# 4. Fast byte-for-byte exact deduplication (skips pixel/frame decoding)
nonodup scan ./Photos --exact

# 5. Bypass or customize the persistent hash cache
nonodup scan ./Photos --no-cache
nonodup scan ./Photos --cache-file ./.nonodup-cache.json

# 6. Rich CLI output with auto-confirm (great for scripts)
nonodup scan ./Photos --cli --yes

# 7. Restore all quarantined files back to their original paths
nonodup undo ./Photos_trash
```

### Threshold Guide

| Setting | Behavior | Best for |
| --- | --- | --- |
| `--threshold 0` *(default)* | **100% visual pHash match** + exact BLAKE3 | Keeping series/burst shots separate while catching exact visual matches |
| `--threshold 2` – `4` | Strict visual similarity (94%–97%) | Catching resized or re-saved JPEG/PNG/WebP copies |
| `--threshold 6` – `8` | Moderate visual similarity (87%–91%) | Heavily compressed chat/social-media copies (review in TUI first!) |
| `--exact` | **Byte-for-byte BLAKE3 only** | Fastest possible scan of large archives for exact file copies |

---

## CLI Reference

### `nonodup scan <PATH>`

| Flag | Default | Description |
| --- | --- | --- |
| `--threshold <0..=64>` | `0` | Max pHash Hamming distance (`0` = 100% visual match) |
| `--exact` | `false` | Match byte-for-byte identical files via BLAKE3 only (skips perceptual hashing) |
| `--media <MODE>` | `all` | Media types to scan: `all`, `images`, or `videos` |
| `--no-cache` | `false` | Disable persistent hash cache and recompute everything |
| `--cache-file <PATH>` | OS cache dir | Custom path for the persistent hash cache file |
| `--trash-dir <PATH>` | `<target>_trash` | Custom quarantine directory (default sits beside `<PATH>`) |
| `--cli` | `false` | Use rich CLI progress bars & summary instead of the TUI |
| `--dry-run` | `false` | Inspect groups and scores without moving any files |
| `-y, --yes` | `false` | Skip confirmation prompt in `--cli` mode |
| `--min-size <BYTES>` | `1024` | Ignore media files smaller than this size |
| `--threads <N>` | Auto | Number of Rayon worker threads |

### `nonodup undo <TRASH_DIR>`

| Flag | Default | Description |
| --- | --- | --- |
| `--dry-run` | `false` | Preview which files would be restored without moving them |

---

## TUI Keybindings

| Key | Action |
| --- | --- |
| `p` / `Space` | Pause or resume an active scan |
| `↑` / `↓` or `j` / `k` | Switch duplicate group |
| `←` / `→` or `h` / `l` / `Tab` | Select file inside current group |
| `Space` | Toggle `KEEP` / `TRASH` for selected file |
| `o` | Open selected image or video in system viewer |
| `/` | Filter groups live by path, reason, or `image`/`video` |
| `a` | Reset current group to Series-First recommendations |
| `s` | Mark all files in current group as `KEEP` |
| `Enter` | Open confirmation modal to move marked files to `<target>_trash/` |
| `q` / `Esc` | Clear active filter or quit without moving files |

> **Terminal Image Previews:** Powered by [`ratatui-image`](https://github.com/benjajaja/ratatui-image). Works natively in **Kitty**, **Ghostty**, **WezTerm**, **iTerm2**, and **Sixel** terminals, and automatically falls back to crisp Unicode halfblocks elsewhere.

---

## Safe Quarantine & Undo Structure

When moving duplicates from `./Photos`, `nonodup` creates `./Photos_trash/` beside it:

```text
./Photos_trash/
├── manifest.json
├── Downloads/
│   └── IMG_1042 (1).png
└── LINE/
    └── received_998123.jpg
```

Running `nonodup undo ./Photos_trash` reads `manifest.json`, restores files back to their exact original paths (never overwriting if a file already exists there), and cleans up empty directories. Multiple scan runs append safely to the same `manifest.json`.

---

## Supported Media Formats

- **Images (Native):** `JPEG` · `PNG` · `WebP` · `GIF` · `BMP` · `TIFF` · `AVIF`
- **Images (HEIC / Camera RAW, via `heif-convert` / `magick` / `ffmpeg` / `dcraw`):** `HEIC` · `HEIF` · `DNG` · `CR2` · `CR3` · `NEF` · `ARW` · `ORF` · `RW2` · `RAF` · `PEF` · `SRW`
- **Videos (via `ffmpeg` / `ffprobe`):** `MP4` · `MKV` · `MOV` · `AVI` · `WebM` · `M4V` · `WMV` · `FLV` · `TS` · `MTS` · `M2TS` · `3GP`

## Roadmap

- [x] **Video Visual Fingerprinting** — Multi-frame sampling + duration comparison via `ffmpeg` / `ffprobe`
- [x] **Persistent Hash Cache** — Skip re-hashing unchanged files across repeat scans
- [x] **HEIC / RAW Support** — Decode Apple HEIC and camera RAW formats
- [x] **TUI Review Enhancements** — Live group filter (`/`), open externally (`o`), and live score breakdown
- [x] **Real TUI Screenshots in README** — Live terminal screenshots added above
- [x] **Prebuilt Release Binaries** — Automated GitHub Releases for Linux / macOS / Windows

## License

[MIT](LICENSE) © 2026 Sirapoj Preedaphon
