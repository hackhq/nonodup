# nonodup

Series-aware visual duplicate image finder written in Rust.

`nonodup` detects both exact (`BLAKE3`) and visually similar (`pHash` + `dHash`) duplicate images, then uses **Series-First Scoring** to keep photos belonging to an existing numbered sequence or EXIF time cluster while moving lower-priority duplicates safely to `<target>_trash/` (never permanently deleting on first pass).

## Features

- **Exact + Visual Matching**: Fast `BLAKE3` exact deduplication plus 64-bit DCT `pHash` & `dHash` indexed via a BK-Tree.
- **Series-First Scoring**:
  - Protects photos that sit inside a filename sequence (e.g. `IMG_1041.jpg`, `IMG_1042.jpg`, `IMG_1043.jpg`) or EXIF time cluster.
  - Penalizes copy suffixes (`(1)`, `-copy`, `-edited`), chat/app names (`received_*`, `IMG-*-WA*`), and temp/download folders.
  - Uses resolution, format tier, compression density, and EXIF presence as secondary quality signals.
- **Safe Quarantine (`<target>_trash/`) + Undo**: Preserves relative paths and writes `manifest.json` so any move can be restored with `nonodup undo`.
- **Two Modes**:
  - **Interactive TUI** (default): Live scan dashboard with progress gauge & throughput sparkline, followed by side-by-side terminal image preview (`ratatui-image`) before moving files.
  - **Rich CLI (`--cli`)**: Styled progress bars (`indicatif`) and colorized group table.

## Usage

```bash
# Interactive TUI scan & review (moves selected duplicates to ./Photos_trash/)
nonodup scan ./Photos

# Dry-run without moving any files
nonodup scan ./Photos --dry-run

# Rich CLI mode with automatic confirmation
nonodup scan ./Photos --cli --yes

# Adjust visual similarity sensitivity (default: 8, lower = stricter)
nonodup scan ./Photos --threshold 6

# Restore moved files back to their original locations
nonodup undo ./Photos_trash
```

## TUI Review Keybindings

| Key | Action |
| --- | --- |
| `↑` / `↓` or `j` / `k` | Switch duplicate group |
| `←` / `→` or `h` / `l` / `Tab` | Select file inside group |
| `Space` | Toggle `KEEP` / `TRASH` for selected file |
| `a` | Reset group to Series-First recommendation |
| `s` | Mark all files in current group as `KEEP` |
| `Enter` | Open confirmation prompt to move to `<target>_trash/` |
| `q` / `Esc` | Quit without moving |
