use anyhow::Result;
use clap::Parser;
use owo_colors::OwoColorize;

use nonodup::cli::{resolve_default_trash_dir, Cli, Command};
use nonodup::model::format_bytes;
use nonodup::scanner::ScanConfig;
use nonodup::trash::undo_trash;
use nonodup::ui::{cli_view, tui};

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Scan(args) => {
            let trash_dir = match args.trash_dir {
                Some(dir) => dir,
                None => resolve_default_trash_dir(&args.path)?,
            };

            let config = ScanConfig {
                target_dir: args.path,
                trash_dir,
                threshold: args.threshold,
                exact_only: args.exact,
                media_filter: args.media,
                use_cache: !args.no_cache,
                cache_path: args.cache_file,
                min_size: args.min_size,
                threads: args.threads,
            };

            if args.cli {
                cli_view::run_cli_mode(config, args.dry_run, args.yes)
            } else {
                tui::run_tui_mode(config, args.dry_run, args.yes)
            }
        }
        Command::Undo(args) => {
            let report = undo_trash(&args.trash_dir, args.dry_run)?;
            if args.dry_run {
                println!(
                    "{} Dry-run: would restore {} files ({}) from {}",
                    "ℹ".magenta().bold(),
                    report.restored_count,
                    format_bytes(report.restored_bytes),
                    args.trash_dir.display()
                );
            } else {
                println!(
                    "{} Restored {} files ({})",
                    "✓".green().bold(),
                    report.restored_count,
                    format_bytes(report.restored_bytes)
                );
            }
            for skip in &report.skipped {
                println!("  {} {skip}", "!".yellow());
            }
            Ok(())
        }
    }
}
