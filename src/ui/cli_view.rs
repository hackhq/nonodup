use std::io::{self, Write};
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use indicatif::{ProgressBar, ProgressStyle};
use owo_colors::OwoColorize;

use crate::model::{
    format_bytes, format_duration, Action, MatchKind, MediaKind, ScanEvent, ScanPhase, ScanResult,
};
use crate::scanner::{run_scan, ScanConfig};
use crate::trash::move_to_trash;

pub fn run_cli_mode(config: ScanConfig, dry_run: bool, auto_yes: bool) -> Result<()> {
    let (tx, rx) = mpsc::channel::<ScanEvent>();
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cfg = config.clone();
    let cancel_worker = Arc::clone(&cancel);

    let handle = thread::spawn(move || {
        if let Err(err) = run_scan(&scan_cfg, cancel_worker, Some(&tx)) {
            let _ = tx.send(ScanEvent::Failed(err.to_string()));
        }
    });

    println!(
        "{} {}",
        "nonodup".bold().purple(),
        format!("scanning {}", config.target_dir.display()).dimmed()
    );

    let discover_pb = ProgressBar::new_spinner();
    discover_pb.set_style(
        ProgressStyle::with_template("  {spinner:.magenta} {msg}")
            .unwrap()
            .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]),
    );
    discover_pb.set_message("[1/3] Discovering images...");
    discover_pb.enable_steady_tick(Duration::from_millis(80));

    let mut hash_pb: Option<ProgressBar> = None;
    let mut cluster_pb: Option<ProgressBar> = None;
    let mut final_result: Option<ScanResult> = None;

    for ev in rx {
        match ev {
            ScanEvent::Discovered(count) => {
                discover_pb.finish_with_message(format!(
                    "[1/3] Discovered {} images",
                    count.to_string().bold()
                ));
                let pb = ProgressBar::new(count as u64);
                pb.set_style(
                    ProgressStyle::with_template(
                        "  [{bar:32.magenta/black}] {pos}/{len} ({per_sec} · ETA {eta}) {msg}",
                    )
                    .unwrap()
                    .progress_chars("█▓░"),
                );
                pb.set_message("Hashing & reading EXIF...");
                hash_pb = Some(pb);
            }
            ScanEvent::Hashed { done, rel_path, .. } => {
                if let Some(ref pb) = hash_pb {
                    pb.set_position(done as u64);
                    let short = truncate_left(&rel_path, 32);
                    pb.set_message(short);
                }
            }
            ScanEvent::PhaseChanged(ScanPhase::Clustering) => {
                if let Some(pb) = hash_pb.take() {
                    pb.finish_with_message("Hashed & parsed EXIF");
                }
                let pb = ProgressBar::new_spinner();
                pb.set_style(
                    ProgressStyle::with_template("  {spinner:.magenta} {msg}")
                        .unwrap()
                        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]),
                );
                pb.set_message("[3/3] Clustering & scoring series continuity...");
                pb.enable_steady_tick(Duration::from_millis(80));
                cluster_pb = Some(pb);
            }
            ScanEvent::PhaseChanged(ScanPhase::Done) => {
                if let Some(pb) = cluster_pb.take() {
                    pb.finish_with_message("[3/3] Clustering & series scoring complete");
                }
            }
            ScanEvent::Finished(res) => {
                final_result = Some(res);
                break;
            }
            ScanEvent::Failed(msg) => {
                if let Some(pb) = hash_pb.take() {
                    pb.finish_and_clear();
                }
                if let Some(pb) = cluster_pb.take() {
                    pb.finish_and_clear();
                }
                discover_pb.finish_and_clear();
                let _ = handle.join();
                anyhow::bail!("{msg}");
            }
            ScanEvent::Cancelled => {
                let _ = handle.join();
                anyhow::bail!("Scan cancelled");
            }
            ScanEvent::PhaseChanged(_) => {}
        }
    }

    let _ = handle.join();

    let result = final_result.ok_or_else(|| anyhow::anyhow!("Scan did not produce a result"))?;
    print_scan_summary(&result, dry_run, auto_yes)
}

fn print_scan_summary(result: &ScanResult, dry_run: bool, auto_yes: bool) -> Result<()> {
    println!();
    println!(
        "{}",
        "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".dimmed()
    );

    if !result.warnings.is_empty() {
        println!(
            "  {} {} unreadable/unsupported files skipped",
            "!".yellow().bold(),
            result.warnings.len()
        );
    }

    let cache_note = if result.cache_hits > 0 {
        format!(" ({} cached)", result.cache_hits)
    } else {
        String::new()
    };

    if result.groups.is_empty() {
        println!(
            "  {} Scanned {} files{cache_note} in {:.2}s — no duplicate groups found!",
            "✓".green().bold(),
            result.total_processed,
            result.elapsed_secs
        );
        println!(
            "{}",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".dimmed()
        );
        return Ok(());
    }

    let total_trash_files: usize = result.groups.iter().map(|g| g.trash_count()).sum();
    let total_reclaimable: u64 = result.groups.iter().map(|g| g.reclaimable_bytes()).sum();

    println!(
        "  Found {} duplicate groups ({} scanned{cache_note}) · {} files to move ({}) in {:.2}s",
        result.groups.len().to_string().bold().purple(),
        result.total_processed,
        total_trash_files.to_string().bold().yellow(),
        format_bytes(total_reclaimable).bold().green(),
        result.elapsed_secs
    );
    println!(
        "  Trash destination: {}",
        result.trash_dir.display().magenta()
    );
    println!(
        "{}",
        "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━".dimmed()
    );

    for group in &result.groups {
        let match_label = match group.match_kind {
            MatchKind::Exact => "Exact match 100%".to_string(),
            MatchKind::Visual { max_distance } => {
                format!(
                    "Visual match {}% (pHash Δ≤{max_distance})",
                    group.similarity_pct
                )
            }
        };
        println!(
            "\n{} {}",
            format!("Group #{}", group.id).bold(),
            format!("({match_label})").dimmed()
        );

        for member in &group.members {
            let tag = match member.action {
                Action::Keep => "[KEEP]".green().bold().to_string(),
                Action::Trash => "[MOVE]".red().bold().to_string(),
            };
            let kind_tag = match member.item.kind {
                MediaKind::Image => "IMG",
                MediaKind::Video => "VID",
            };
            let extra = match (&member.item.kind, &member.item.video_meta) {
                (MediaKind::Video, Some(vm)) => format!(
                    " · {} · {}",
                    format_duration(vm.duration_secs),
                    vm.codec.to_ascii_uppercase()
                ),
                _ => String::new(),
            };
            let reasons = if member.score.reasons.is_empty() {
                String::new()
            } else {
                format!(" · {}", member.score.reasons.join(", "))
            };
            println!(
                "  {tag} [{kind_tag}] {:<34} {}×{} · {}{} · score {}{}",
                truncate_left(&member.item.rel_path.to_string_lossy(), 34),
                member.item.width,
                member.item.height,
                format_bytes(member.item.size_bytes),
                extra,
                member.score.total.to_string().bold(),
                reasons.dimmed()
            );
        }
    }

    println!();
    if dry_run {
        println!(
            "{} Dry-run mode: no files were moved. Re-run without --dry-run to move {} files to {}",
            "ℹ".magenta().bold(),
            total_trash_files,
            result.trash_dir.display()
        );
        return Ok(());
    }

    let confirmed = if auto_yes {
        true
    } else {
        print!(
            "Move {} files ({}) to {} ? [y/N]: ",
            total_trash_files,
            format_bytes(total_reclaimable),
            result.trash_dir.display()
        );
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    };

    if !confirmed {
        println!("Cancelled — no files were moved.");
        return Ok(());
    }

    let report = move_to_trash(
        &result.groups,
        &result.source_root,
        &result.trash_dir,
        false,
    )?;
    println!(
        "\n{} Moved {} files ({}) to {}",
        "✓".green().bold(),
        report.moved_count,
        format_bytes(report.moved_bytes),
        report.trash_dir.display()
    );
    println!(
        "  To restore: {}",
        format!("nonodup undo \"{}\"", report.trash_dir.display()).magenta()
    );
    for skip in &report.skipped {
        println!("  {} {skip}", "!".yellow());
    }
    Ok(())
}

fn truncate_left(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = s.chars().skip(count - keep).collect();
    format!("…{tail}")
}
