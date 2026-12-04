use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use image::{imageops::FilterType, DynamicImage, ImageBuffer, Rgb};
use tempfile::TempDir;

use nonodup::cli::{resolve_default_trash_dir, MediaFilter};
use nonodup::model::Action;
use nonodup::scanner::{run_scan, ScanConfig};
use nonodup::trash::{move_to_trash, undo_trash};
use nonodup::video::{ffmpeg_available, ffprobe_available};

fn make_textured_image(w: u32, h: u32, pattern: u8) -> DynamicImage {
    let buf = ImageBuffer::from_fn(w, h, |x, y| {
        let xf = x as f32 / w as f32;
        let yf = y as f32 / h as f32;
        match pattern {
            0 => {
                // Multi-region photo-like composition: sky, sun disc, mountain silhouette
                let dx = xf - 0.72;
                let dy = yf - 0.25;
                let in_sun = (dx * dx + dy * dy) < 0.012;
                let mountain = 0.45 + 0.15 * (xf * 7.0).sin() + 0.08 * (xf * 19.0).cos();
                if in_sun {
                    Rgb([255, 220, 90])
                } else if yf < mountain {
                    Rgb([
                        (40.0 + yf * 120.0) as u8,
                        (90.0 + yf * 110.0) as u8,
                        (210.0 - xf * 50.0) as u8,
                    ])
                } else {
                    Rgb([
                        (30.0 + xf * 40.0) as u8,
                        (55.0 + (1.0 - yf) * 70.0) as u8,
                        (35.0 + yf * 60.0) as u8,
                    ])
                }
            }
            1 => {
                // High-contrast vertical stripes + wave (very different pHash/dHash)
                let stripe = if (x / 16) % 2 == 0 { 240 } else { 15 };
                let wave = ((yf * 10.0).sin() * 100.0 + 128.0) as u8;
                Rgb([stripe, wave, 255 - stripe])
            }
            _ => {
                // Checkerboard blocks (distinct from 0 and 1)
                let blk = if ((x / 32) + (y / 32)) % 2 == 0 {
                    250
                } else {
                    10
                };
                Rgb([blk, blk / 2, 255 - blk])
            }
        }
    });
    DynamicImage::ImageRgb8(buf)
}

fn save_png(path: &Path, img: &DynamicImage) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    img.save(path).unwrap();
}

#[test]
fn series_first_keeps_sequence_file_and_trashes_copy_and_resizes() {
    let tmp = TempDir::new().unwrap();
    let photos = tmp.path().join("Photos");
    fs::create_dir(&photos).unwrap();

    // Non-duplicate neighbors in the same folder form the series IMG_1041..1043
    let neighbor_a = make_textured_image(320, 240, 1);
    let neighbor_b = make_textured_image(320, 240, 2);
    save_png(&photos.join("trip/IMG_1041.png"), &neighbor_a);
    save_png(&photos.join("trip/IMG_1043.png"), &neighbor_b);

    // Target photo inside the series + exact copy in Downloads + resized visual duplicate
    let target_img = make_textured_image(400, 300, 0);
    let resized_img = target_img.resize_exact(200, 150, FilterType::Lanczos3);

    let series_file = photos.join("trip/IMG_1042.png");
    let copy_file = photos.join("Downloads/IMG_1042 (1).png");
    let resized_file = photos.join("LINE/received_998123.jpg");

    save_png(&series_file, &target_img);
    save_png(&copy_file, &target_img);
    if let Some(parent) = resized_file.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    resized_img.save(&resized_file).unwrap();

    let trash_dir = resolve_default_trash_dir(&photos).unwrap();
    assert_eq!(
        trash_dir,
        tmp.path().canonicalize().unwrap().join("Photos_trash")
    );

    let cfg = ScanConfig {
        target_dir: photos.clone(),
        trash_dir: trash_dir.clone(),
        threshold: 8,
        exact_only: false,
        media_filter: MediaFilter::Images,
        use_cache: false,
        cache_path: None,
        min_size: 100,
        threads: Some(2),
    };

    let result = run_scan(&cfg, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(result.total_discovered, 5);
    assert_eq!(result.total_processed, 5);
    // Distinct neighbors must NOT be grouped with IMG_1042
    assert_eq!(result.groups.len(), 1, "expected exactly 1 duplicate group");

    let group = &result.groups[0];
    assert_eq!(group.members.len(), 3);

    // Highest ranked member must be trip/IMG_1042.png
    let kept = group
        .members
        .iter()
        .find(|m| m.action == Action::Keep)
        .unwrap();
    assert_eq!(kept.item.rel_path, Path::new("trip/IMG_1042.png"));

    // Move duplicates to Photos_trash/
    let move_report =
        move_to_trash(&result.groups, &result.source_root, &trash_dir, false).unwrap();
    assert_eq!(move_report.moved_count, 2);
    assert!(series_file.exists());
    assert!(!copy_file.exists());
    assert!(!resized_file.exists());
    assert!(trash_dir.join("Downloads/IMG_1042 (1).png").exists());
    assert!(trash_dir.join("LINE/received_998123.jpg").exists());
    assert!(trash_dir.join("manifest.json").exists());

    // Undo must restore both moved files and clean up trash_dir
    let undo_report = undo_trash(&trash_dir, false).unwrap();
    assert_eq!(undo_report.restored_count, 2);
    assert!(copy_file.exists());
    assert!(resized_file.exists());
    assert!(!trash_dir.exists());
}

#[test]
fn exact_only_groups_identical_bytes_and_skips_resized_copy() {
    let tmp = TempDir::new().unwrap();
    let photos = tmp.path().join("Photos");
    fs::create_dir(&photos).unwrap();

    let neighbor_a = make_textured_image(320, 240, 1);
    save_png(&photos.join("trip/IMG_1041.png"), &neighbor_a);

    let target_img = make_textured_image(400, 300, 0);
    let resized_img = target_img.resize_exact(200, 150, FilterType::Lanczos3);

    let series_file = photos.join("trip/IMG_1042.png");
    let copy_file = photos.join("Downloads/IMG_1042 (1).png");
    let resized_file = photos.join("LINE/received_998123.jpg");

    save_png(&series_file, &target_img);
    // Copy exact bytes of series_file
    if let Some(parent) = copy_file.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::copy(&series_file, &copy_file).unwrap();

    if let Some(parent) = resized_file.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    resized_img.save(&resized_file).unwrap();

    let trash_dir = resolve_default_trash_dir(&photos).unwrap();
    let cfg = ScanConfig {
        target_dir: photos.clone(),
        trash_dir,
        threshold: 0,
        exact_only: true,
        media_filter: MediaFilter::Images,
        use_cache: false,
        cache_path: None,
        min_size: 100,
        threads: Some(2),
    };

    let result = run_scan(&cfg, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(result.total_discovered, 4);
    assert_eq!(result.groups.len(), 1);

    let group = &result.groups[0];
    assert_eq!(group.members.len(), 2);

    let kept = group
        .members
        .iter()
        .find(|m| m.action == Action::Keep)
        .unwrap();
    let trashed = group
        .members
        .iter()
        .find(|m| m.action == Action::Trash)
        .unwrap();

    assert_eq!(kept.item.rel_path, Path::new("trip/IMG_1042.png"));
    assert_eq!(
        trashed.item.rel_path,
        Path::new("Downloads/IMG_1042 (1).png")
    );
}

#[test]
fn hash_cache_accelerates_repeat_scan_and_upgrades_from_exact() {
    let tmp = TempDir::new().unwrap();
    let photos = tmp.path().join("Photos");
    fs::create_dir(&photos).unwrap();

    let target_img = make_textured_image(400, 300, 0);
    let resized_img = target_img.resize_exact(200, 150, FilterType::Lanczos3);

    save_png(&photos.join("trip/IMG_1042.png"), &target_img);
    save_png(&photos.join("Downloads/IMG_1042 (1).png"), &target_img);
    save_png(&photos.join("LINE/small.png"), &resized_img);

    let cache_file = tmp.path().join("cache_v1.json");
    let trash_dir = resolve_default_trash_dir(&photos).unwrap();

    // Pass 1: exact-only with cache enabled -> 0 cache hits, builds cache
    let cfg_exact = ScanConfig {
        target_dir: photos.clone(),
        trash_dir: trash_dir.clone(),
        threshold: 0,
        exact_only: true,
        media_filter: MediaFilter::Images,
        use_cache: true,
        cache_path: Some(cache_file.clone()),
        min_size: 100,
        threads: Some(2),
    };
    let r1 = run_scan(&cfg_exact, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(r1.cache_hits, 0);
    assert_eq!(r1.groups[0].members.len(), 2);
    assert!(cache_file.exists());

    // Pass 2: repeat exact-only -> all 3 files hit cache
    let r2 = run_scan(&cfg_exact, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(r2.cache_hits, 3);

    // Pass 3: switch to visual scan -> must upgrade exact-only cache entries (0 visual cache hits)
    let cfg_visual = ScanConfig {
        exact_only: false,
        threshold: 8,
        ..cfg_exact
    };
    let r3 = run_scan(&cfg_visual, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(r3.cache_hits, 0);
    assert_eq!(r3.groups.len(), 1);
    assert_eq!(r3.groups[0].members.len(), 3);

    // Pass 4: repeat visual scan -> all 3 files hit cache with full visual hashes
    let r4 = run_scan(&cfg_visual, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(r4.cache_hits, 3);
    assert_eq!(r4.groups[0].members.len(), 3);
}

#[test]
fn video_visual_duplicates_and_series_first_scoring() {
    if !ffmpeg_available() || !ffprobe_available() {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let media = tmp.path().join("Media");
    fs::create_dir_all(media.join("trip")).unwrap();
    fs::create_dir_all(media.join("Downloads")).unwrap();
    fs::create_dir_all(media.join("LINE")).unwrap();

    let vid_1001 = media.join("trip/VID_1001.mp4");
    let vid_1002 = media.join("trip/VID_1002.mp4");
    let vid_copy = media.join("Downloads/VID_1002 (1).mp4");
    let vid_reenc = media.join("LINE/received_55123.mp4");

    // Generate two visually distinct 2-second synthetic clips
    let gen = |source: &str, size: &str, out: &Path| {
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("{source}=size={size}:rate=24:duration=2"))
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(out)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "ffmpeg failed generating {}",
            out.display()
        );
    };

    gen("smptebars", "640x360", &vid_1001);
    gen("testsrc2", "640x360", &vid_1002);
    fs::copy(&vid_1002, &vid_copy).unwrap();

    // Re-encode VID_1002 at lower resolution (320x180)
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&vid_1002)
        .args(["-vf", "scale=320:180", "-c:v", "libx264", "-crf", "28"])
        .arg(&vid_reenc)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg failed re-encoding video");

    let trash_dir = resolve_default_trash_dir(&media).unwrap();
    let cfg = ScanConfig {
        target_dir: media.clone(),
        trash_dir: trash_dir.clone(),
        threshold: 8,
        exact_only: false,
        media_filter: MediaFilter::Videos,
        use_cache: false,
        cache_path: None,
        min_size: 100,
        threads: Some(2),
    };

    let result = run_scan(&cfg, Arc::new(AtomicBool::new(false)), None).unwrap();
    assert_eq!(result.total_discovered, 4);
    assert_eq!(result.groups.len(), 1);

    let group = &result.groups[0];
    assert_eq!(group.members.len(), 3);
    let kept = group
        .members
        .iter()
        .find(|m| m.action == Action::Keep)
        .unwrap();
    assert_eq!(kept.item.rel_path, Path::new("trip/VID_1002.mp4"));

    let move_rep = move_to_trash(&result.groups, &result.source_root, &trash_dir, false).unwrap();
    assert_eq!(move_rep.moved_count, 2);
    assert!(vid_1002.exists());
    assert!(!vid_copy.exists());
    assert!(!vid_reenc.exists());

    let undo_rep = undo_trash(&trash_dir, false).unwrap();
    assert_eq!(undo_rep.restored_count, 2);
    assert!(vid_copy.exists());
    assert!(vid_reenc.exists());
}
