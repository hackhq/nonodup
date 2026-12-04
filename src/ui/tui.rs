use std::collections::{HashMap, VecDeque};
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Gauge, List, ListItem, ListState, Paragraph, Row,
    Sparkline, Table, Wrap,
};
use ratatui::{Frame, Terminal};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::StatefulImage;

use crate::decode::decode_image_oriented;
use crate::exif::read_exif_info;
use crate::model::{
    format_bytes, format_duration, Action, DuplicateGroup, MatchKind, MediaItem, MediaKind,
    ScanEvent, ScanPhase, ScanResult,
};
use crate::scanner::{run_scan_with_pause, ScanConfig};
use crate::trash::{move_to_trash, MoveReport};
use crate::ui::cli_view;
use crate::video::extract_video_preview;

mod theme {
    use ratatui::style::Color;

    pub const PRIMARY: Color = Color::Rgb(168, 85, 247); // #A855F7 Amethyst
    pub const PRIMARY_LIGHT: Color = Color::Rgb(216, 180, 254); // #D8B4FE Soft Lavender
    pub const ACCENT_ORCHID: Color = Color::Rgb(232, 121, 249); // #E879F9 Bright Orchid
    pub const BORDER: Color = Color::Rgb(107, 70, 155); // #6B469B Muted Plum
    pub const SURFACE: Color = Color::Rgb(46, 26, 71); // #2E1A47 Deep Violet
    pub const TEXT: Color = Color::Rgb(243, 238, 255); // #F3EEFF Lavender White
    pub const TEXT_MUTED: Color = Color::Rgb(167, 155, 194); // #A79BC2 Cool Lavender-Gray
    pub const KEEP: Color = Color::Rgb(74, 222, 128); // #4ADE80 Mint Emerald
    pub const TRASH: Color = Color::Rgb(251, 113, 133); // #FB7185 Rose Coral
    pub const WARN: Color = Color::Rgb(251, 191, 36); // #FBBF24 Warm Amber
}

fn themed_block<'a>(title: impl Into<ratatui::text::Line<'a>>) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::BORDER))
        .title_style(
            Style::default()
                .fg(theme::PRIMARY_LIGHT)
                .add_modifier(Modifier::BOLD),
        )
        .title(title)
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        prev(info);
    }));
}

enum Screen {
    Scanning,
    Review,
    ConfirmModal,
    Done(MoveReport),
}

struct App {
    config: ScanConfig,
    dry_run: bool,
    screen: Screen,
    phase: ScanPhase,
    discovered: usize,
    hashed_done: usize,
    error_count: usize,
    started_at: Instant,
    paused: bool,
    paused_at: Option<Instant>,
    paused_total: Duration,
    last_tick: Instant,
    last_done_sample: usize,
    speed_history: VecDeque<u64>,
    current_speed: u64,
    peak_speed: u64,
    recent_files: VecDeque<(String, bool)>,
    result: Option<ScanResult>,
    groups: Vec<DuplicateGroup>,
    filtered_indices: Vec<usize>,
    filter_query: String,
    filter_editing: bool,
    selected_filtered: usize,
    selected_member: usize,
    group_list_state: ListState,
    picker: Picker,
    image_cache: HashMap<PathBuf, Result<StatefulProtocol, String>>,
    status_notice: Option<String>,
    should_quit: bool,
}

impl App {
    fn new(config: ScanConfig, dry_run: bool, picker: Picker) -> Self {
        let mut group_list_state = ListState::default();
        group_list_state.select(Some(0));
        Self {
            config,
            dry_run,
            screen: Screen::Scanning,
            phase: ScanPhase::Discovering,
            discovered: 0,
            hashed_done: 0,
            error_count: 0,
            started_at: Instant::now(),
            paused: false,
            paused_at: None,
            paused_total: Duration::ZERO,
            last_tick: Instant::now(),
            last_done_sample: 0,
            speed_history: VecDeque::with_capacity(512),
            current_speed: 0,
            peak_speed: 0,
            recent_files: VecDeque::with_capacity(300),
            result: None,
            groups: Vec::new(),
            filtered_indices: Vec::new(),
            filter_query: String::new(),
            filter_editing: false,
            selected_filtered: 0,
            selected_member: 0,
            group_list_state,
            picker,
            image_cache: HashMap::new(),
            status_notice: None,
            should_quit: false,
        }
    }

    fn record_speed_sample(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        if dt >= 0.25 {
            let delta = self.hashed_done.saturating_sub(self.last_done_sample);
            let rate = ((delta as f64) / dt).round() as u64;
            self.current_speed = rate;
            if rate > self.peak_speed {
                self.peak_speed = rate;
            }
            self.speed_history.push_back(rate);
            if self.speed_history.len() > 512 {
                self.speed_history.pop_front();
            }
            self.last_done_sample = self.hashed_done;
            self.last_tick = now;
        }
    }

    fn total_trash_files(&self) -> usize {
        self.groups.iter().map(|g| g.trash_count()).sum()
    }

    fn total_reclaimable_bytes(&self) -> u64 {
        self.groups.iter().map(|g| g.reclaimable_bytes()).sum()
    }

    fn selected_group_idx(&self) -> Option<usize> {
        self.filtered_indices.get(self.selected_filtered).copied()
    }

    fn current_group(&self) -> Option<&DuplicateGroup> {
        self.selected_group_idx()
            .and_then(|idx| self.groups.get(idx))
    }

    fn current_group_mut(&mut self) -> Option<&mut DuplicateGroup> {
        self.selected_group_idx()
            .and_then(|idx| self.groups.get_mut(idx))
    }

    fn rebuild_filter(&mut self) {
        let q = self.filter_query.trim().to_ascii_lowercase();
        self.filtered_indices = self
            .groups
            .iter()
            .enumerate()
            .filter(|(_, g)| {
                if q.is_empty() {
                    return true;
                }
                g.members.iter().any(|m| {
                    let path_match = m
                        .item
                        .rel_path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&q);
                    let reason_match = m
                        .score
                        .reasons
                        .iter()
                        .any(|r| r.to_ascii_lowercase().contains(&q));
                    let kind_match = match m.item.kind {
                        MediaKind::Image => "image img".contains(&q),
                        MediaKind::Video => "video vid".contains(&q),
                    };
                    path_match || reason_match || kind_match
                })
            })
            .map(|(i, _)| i)
            .collect();

        if self.filtered_indices.is_empty() {
            self.selected_filtered = 0;
            self.group_list_state.select(None);
        } else {
            if self.selected_filtered >= self.filtered_indices.len() {
                self.selected_filtered = 0;
            }
            self.group_list_state.select(Some(self.selected_filtered));
        }
        self.selected_member =
            usize::from(self.current_group().is_some_and(|g| g.members.len() > 1));
    }

    fn ensure_preview_loaded(&mut self, item: &MediaItem) {
        if self.image_cache.contains_key(&item.path) {
            return;
        }
        // Keep cache bounded so browsing large sets stays light on RAM.
        if self.image_cache.len() > 24 {
            self.image_cache.clear();
        }
        let loaded = load_preview_protocol(&self.picker, item);
        self.image_cache.insert(item.path.clone(), loaded);
    }

    fn preload_selected_previews(&mut self) {
        let mut items = Vec::new();
        if let Some(group) = self.current_group() {
            if let Some(keep_idx) = group.primary_keep_index() {
                items.push(group.members[keep_idx].item.clone());
            }
            if let Some(sel) = group.members.get(self.selected_member) {
                items.push(sel.item.clone());
            }
        }
        for item in &items {
            self.ensure_preview_loaded(item);
        }
    }
}

fn load_preview_protocol(picker: &Picker, item: &MediaItem) -> Result<StatefulProtocol, String> {
    let oriented = match item.kind {
        MediaKind::Image => {
            let exif = read_exif_info(&item.path);
            decode_image_oriented(&item.path, exif.orientation).map_err(|e| e.to_string())?
        }
        MediaKind::Video => {
            let dur = item
                .video_meta
                .as_ref()
                .map(|v| v.duration_secs)
                .unwrap_or(0.0);
            extract_video_preview(&item.path, dur).map_err(|e| e.to_string())?
        }
    };
    Ok(picker.new_resize_protocol(oriented))
}

fn open_externally(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg("start").arg("").arg(path);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn run_tui_mode(config: ScanConfig, dry_run: bool, auto_yes: bool) -> Result<()> {
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        return cli_view::run_cli_mode(config, dry_run, auto_yes);
    }

    install_panic_hook();
    let _guard = TerminalGuard::enter()?;

    // Query terminal graphics capabilities after entering alternate screen.
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::from_fontsize((8, 16)));

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let (tx, rx) = mpsc::channel::<ScanEvent>();
    let cancel = Arc::new(AtomicBool::new(false));
    let pause = Arc::new(AtomicBool::new(false));
    let scan_cfg = config.clone();
    let cancel_worker = Arc::clone(&cancel);
    let pause_worker = Arc::clone(&pause);

    let handle = thread::spawn(move || {
        if let Err(err) = run_scan_with_pause(&scan_cfg, cancel_worker, pause_worker, Some(&tx)) {
            let _ = tx.send(ScanEvent::Failed(err.to_string()));
        }
    });

    let mut app = App::new(config, dry_run, picker);

    while !app.should_quit {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                ScanEvent::PhaseChanged(phase) => {
                    app.phase = phase;
                }
                ScanEvent::Discovered(total) => {
                    app.discovered = total;
                }
                ScanEvent::Hashed {
                    done,
                    total,
                    rel_path,
                    resolution,
                    exif_label,
                    had_error,
                } => {
                    app.discovered = total;
                    app.hashed_done = done;
                    if had_error {
                        app.error_count += 1;
                    }
                    let line = if had_error {
                        format!("! {rel_path} ({exif_label})")
                    } else {
                        format!("{rel_path} ({resolution}, {exif_label})")
                    };
                    if app.recent_files.len() >= 300 {
                        app.recent_files.pop_front();
                    }
                    app.recent_files.push_back((line, had_error));
                }
                ScanEvent::Finished(res) => {
                    app.groups = res.groups.clone();
                    app.result = Some(res);
                    app.screen = Screen::Review;
                    app.filter_query.clear();
                    app.filter_editing = false;
                    app.selected_filtered = 0;
                    app.rebuild_filter();
                    app.preload_selected_previews();
                }
                ScanEvent::Failed(msg) => {
                    app.status_notice = Some(format!("Error: {msg}"));
                    app.should_quit = true;
                }
                ScanEvent::Cancelled => {
                    app.should_quit = true;
                }
            }
        }

        if matches!(app.screen, Screen::Scanning) && !app.paused {
            app.record_speed_sample();
        }

        terminal.draw(|f| draw_ui(f, &mut app))?;

        if event::poll(Duration::from_millis(60))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    handle_key(&mut app, key.code, &cancel, &pause)?;
                }
            }
        }
    }

    cancel.store(true, Ordering::Relaxed);
    pause.store(false, Ordering::Relaxed);
    let _ = handle.join();
    Ok(())
}

fn handle_key(
    app: &mut App,
    code: KeyCode,
    cancel: &Arc<AtomicBool>,
    pause: &Arc<AtomicBool>,
) -> Result<()> {
    match app.screen {
        Screen::Scanning => match code {
            KeyCode::Char('p') | KeyCode::Char(' ') => {
                app.paused = !app.paused;
                pause.store(app.paused, Ordering::Relaxed);
                if app.paused {
                    app.paused_at = Some(Instant::now());
                } else {
                    if let Some(t) = app.paused_at.take() {
                        app.paused_total += t.elapsed();
                    }
                    app.last_tick = Instant::now();
                }
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                cancel.store(true, Ordering::Relaxed);
                pause.store(false, Ordering::Relaxed);
                app.should_quit = true;
            }
            _ => {}
        },
        Screen::Review if app.filter_editing => match code {
            KeyCode::Esc => {
                app.filter_query.clear();
                app.filter_editing = false;
                app.rebuild_filter();
                app.preload_selected_previews();
                app.status_notice = None;
            }
            KeyCode::Enter => {
                app.filter_editing = false;
                app.preload_selected_previews();
            }
            KeyCode::Backspace => {
                app.filter_query.pop();
                app.rebuild_filter();
                app.preload_selected_previews();
            }
            KeyCode::Char(c) => {
                app.filter_query.push(c);
                app.rebuild_filter();
                app.preload_selected_previews();
            }
            _ => {}
        },
        Screen::Review => match code {
            KeyCode::Char('q') => {
                app.should_quit = true;
            }
            KeyCode::Esc => {
                if !app.filter_query.is_empty() {
                    app.filter_query.clear();
                    app.rebuild_filter();
                    app.preload_selected_previews();
                    app.status_notice = Some("Cleared filter".to_string());
                } else {
                    app.should_quit = true;
                }
            }
            KeyCode::Char('/') => {
                app.filter_editing = true;
                app.status_notice = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !app.filtered_indices.is_empty()
                    && app.selected_filtered + 1 < app.filtered_indices.len()
                {
                    app.selected_filtered += 1;
                    app.group_list_state.select(Some(app.selected_filtered));
                    app.selected_member =
                        usize::from(app.current_group().is_some_and(|g| g.members.len() > 1));
                    app.status_notice = None;
                    app.preload_selected_previews();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if app.selected_filtered > 0 {
                    app.selected_filtered -= 1;
                    app.group_list_state.select(Some(app.selected_filtered));
                    app.selected_member =
                        usize::from(app.current_group().is_some_and(|g| g.members.len() > 1));
                    app.status_notice = None;
                    app.preload_selected_previews();
                }
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                if let Some(group) = app.current_group() {
                    if !group.members.is_empty() {
                        app.selected_member = (app.selected_member + 1) % group.members.len();
                        app.preload_selected_previews();
                    }
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(group) = app.current_group() {
                    if !group.members.is_empty() {
                        app.selected_member = if app.selected_member == 0 {
                            group.members.len() - 1
                        } else {
                            app.selected_member - 1
                        };
                        app.preload_selected_previews();
                    }
                }
            }
            KeyCode::Char('o') => {
                if let Some(sel) = app
                    .current_group()
                    .and_then(|g| g.members.get(app.selected_member))
                    .map(|m| m.item.path.clone())
                {
                    match open_externally(&sel) {
                        Ok(()) => {
                            app.status_notice = Some(format!("Opened {}", sel.display()));
                        }
                        Err(err) => {
                            app.status_notice = Some(format!("Open failed: {err}"));
                        }
                    }
                }
            }
            KeyCode::Char(' ') => {
                let sel = app.selected_member;
                if let Some(group) = app.current_group_mut() {
                    if let Some(m) = group.members.get_mut(sel) {
                        m.action = match m.action {
                            Action::Keep => Action::Trash,
                            Action::Trash => Action::Keep,
                        };
                    }
                }
                app.status_notice = None;
                app.preload_selected_previews();
            }
            KeyCode::Char('a') => {
                if let Some(group) = app.current_group_mut() {
                    group.reset_to_recommended();
                }
                app.status_notice = Some("Reset group to Series-First recommendations".to_string());
                app.preload_selected_previews();
            }
            KeyCode::Char('s') => {
                if let Some(group) = app.current_group_mut() {
                    group.keep_all();
                }
                app.status_notice = Some("Kept all files in this group".to_string());
            }
            KeyCode::Enter => {
                if app.groups.is_empty() {
                    app.should_quit = true;
                } else if app.dry_run {
                    app.status_notice = Some(
                        "Dry-run mode active: re-run without --dry-run to move files".to_string(),
                    );
                } else if app.total_trash_files() == 0 {
                    app.status_notice = Some("No files are marked [TRASH]".to_string());
                } else {
                    app.screen = Screen::ConfirmModal;
                }
            }
            _ => {}
        },
        Screen::ConfirmModal => match code {
            KeyCode::Char('y') | KeyCode::Enter => {
                if let Some(ref res) = app.result {
                    let report =
                        move_to_trash(&app.groups, &res.source_root, &res.trash_dir, false)?;
                    app.screen = Screen::Done(report);
                }
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                app.screen = Screen::Review;
            }
            _ => {}
        },
        Screen::Done(_) => {
            if matches!(code, KeyCode::Char('q') | KeyCode::Enter | KeyCode::Esc) {
                app.should_quit = true;
            }
        }
    }
    Ok(())
}

fn draw_ui(f: &mut Frame<'_>, app: &mut App) {
    match &app.screen {
        Screen::Scanning => draw_scanning(f, app),
        Screen::Review => draw_review(f, app),
        Screen::ConfirmModal => {
            draw_review(f, app);
            draw_confirm_modal(f, app);
        }
        Screen::Done(report) => draw_done(f, report.clone()),
    }
}

fn draw_scanning(f: &mut Frame<'_>, app: &App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(4),
            Constraint::Length(6),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .margin(1)
        .split(area);

    let exact_badge = if app.config.exact_only {
        " [EXACT]"
    } else {
        ""
    };
    let paused_badge = if app.paused { " [PAUSED]" } else { "" };
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " nonodup ",
            Style::default()
                .fg(theme::TEXT)
                .bg(theme::PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  Scanning ", Style::default().fg(theme::TEXT_MUTED)),
        Span::styled(
            app.config.target_dir.display().to_string(),
            Style::default().fg(theme::WARN),
        ),
        Span::styled("  →  Trash: ", Style::default().fg(theme::TEXT_MUTED)),
        Span::styled(
            format!("{}{exact_badge}", app.config.trash_dir.display()),
            Style::default().fg(theme::ACCENT_ORCHID),
        ),
        Span::styled(
            paused_badge,
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD),
        ),
    ]))
    .block(themed_block(" Scan Dashboard "));
    f.render_widget(header, chunks[0]);

    let ratio = if app.discovered > 0 {
        (app.hashed_done as f64 / app.discovered as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let paused_so_far = app.paused_total + app.paused_at.map_or(Duration::ZERO, |t| t.elapsed());
    let elapsed = app
        .started_at
        .elapsed()
        .saturating_sub(paused_so_far)
        .as_secs();
    let eta_str = if app.paused {
        "PAUSED".to_string()
    } else if app.hashed_done > 0 && app.discovered > app.hashed_done && app.current_speed > 0 {
        let rem = (app.discovered - app.hashed_done) as u64 / app.current_speed.max(1);
        format!("{:02}:{:02}", rem / 60, rem % 60)
    } else {
        "--:--".to_string()
    };

    let (gauge_color, gauge_label_fg) = if app.paused {
        (theme::WARN, Color::Rgb(14, 10, 22))
    } else {
        (theme::PRIMARY, theme::TEXT)
    };
    let gauge = Gauge::default()
        .block(themed_block(format!(
            " {}{} ",
            app.phase.label(),
            paused_badge
        )))
        .gauge_style(Style::default().fg(gauge_color).bg(theme::SURFACE))
        .ratio(ratio)
        .label(Span::styled(
            format!(
                "{:.1}%  ({}/{})  ·  {} img/s  ·  Elapsed {:02}:{:02}  ·  ETA {}",
                ratio * 100.0,
                app.hashed_done,
                app.discovered,
                app.current_speed,
                elapsed / 60,
                elapsed % 60,
                eta_str
            ),
            Style::default()
                .fg(gauge_label_fg)
                .add_modifier(Modifier::BOLD),
        ));
    f.render_widget(gauge, chunks[1]);

    let spark_width = chunks[2].width.saturating_sub(2) as usize;
    let spark_skip = app.speed_history.len().saturating_sub(spark_width);
    let spark_data: Vec<u64> = app.speed_history.iter().skip(spark_skip).copied().collect();
    let sparkline = Sparkline::default()
        .block(themed_block(format!(
            " Throughput (img+vid/s) · Peak: {} · Warnings: {} ",
            app.peak_speed, app.error_count
        )))
        .data(&spark_data)
        .style(Style::default().fg(theme::ACCENT_ORCHID));
    f.render_widget(sparkline, chunks[2]);

    let visible_rows = chunks[3].height.saturating_sub(2) as usize;
    let skip_recent = app.recent_files.len().saturating_sub(visible_rows);
    let shown_count = app.recent_files.len().saturating_sub(skip_recent);
    let recent_items: Vec<ListItem> = app
        .recent_files
        .iter()
        .skip(skip_recent)
        .map(|(text, had_error)| {
            if *had_error {
                ListItem::new(Line::from(Span::styled(
                    text.as_str(),
                    Style::default().fg(theme::WARN),
                )))
            } else {
                ListItem::new(Line::from(vec![
                    Span::styled("• ", Style::default().fg(theme::PRIMARY_LIGHT)),
                    Span::styled(text.as_str(), Style::default().fg(theme::TEXT)),
                ]))
            }
        })
        .collect();
    let recent = List::new(recent_items).block(themed_block(format!(
        " Recent Files (latest {shown_count} · {} processed) ",
        app.hashed_done
    )));
    f.render_widget(recent, chunks[3]);

    let pause_label = if app.paused { "Resume   " } else { "Pause   " };
    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            " [p] ",
            Style::default()
                .fg(theme::PRIMARY_LIGHT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(pause_label, Style::default().fg(theme::TEXT_MUTED)),
        Span::styled(
            "[q] ",
            Style::default()
                .fg(theme::PRIMARY_LIGHT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("Cancel scan", Style::default().fg(theme::TEXT_MUTED)),
    ]));
    f.render_widget(footer, chunks[4]);
}

fn draw_review(f: &mut Frame<'_>, app: &mut App) {
    let area = f.area();
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(2),
        ])
        .split(area);

    let result = app.result.as_ref();
    let processed = result.map(|r| r.total_processed).unwrap_or(0);
    let cache_hits = result.map(|r| r.cache_hits).unwrap_or(0);
    let elapsed = result.map(|r| r.elapsed_secs).unwrap_or(0.0);
    let dry_badge = if app.dry_run { " [DRY-RUN]" } else { "" };
    let exact_badge = if app.config.exact_only {
        " [EXACT]"
    } else {
        ""
    };
    let cache_note = if cache_hits > 0 {
        format!(" ({cache_hits} cached)")
    } else {
        String::new()
    };

    let top = Paragraph::new(Line::from(vec![
        Span::styled(
            " nonodup ",
            Style::default()
                .fg(theme::TEXT)
                .bg(theme::PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  {processed} items{cache_note} ({elapsed:.2}s)  ·  Groups: {}  ·  Move: {} files ({})  ·  Trash: ",
                app.groups.len(),
                app.total_trash_files(),
                format_bytes(app.total_reclaimable_bytes()),
            ),
            Style::default().fg(theme::TEXT),
        ),
        Span::styled(
            format!("{}{exact_badge}{dry_badge}", app.config.trash_dir.display()),
            Style::default().fg(theme::ACCENT_ORCHID),
        ),
    ]))
    .block(themed_block(" Review "));
    f.render_widget(top, outer[0]);

    if app.groups.is_empty() {
        let empty = Paragraph::new("\nNo duplicate groups found!\n\nPress [q] to exit.")
            .style(Style::default().fg(theme::TEXT))
            .alignment(Alignment::Center)
            .block(themed_block(" Clean "));
        f.render_widget(empty, outer[1]);
    } else {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(28), Constraint::Percentage(72)])
            .split(outer[1]);

        let list_items: Vec<ListItem> = app
            .filtered_indices
            .iter()
            .filter_map(|&idx| app.groups.get(idx))
            .map(|g| {
                let first = g.members.first();
                let first_name = first.map(|m| m.item.file_name.as_str()).unwrap_or("-");
                let kind_badge = match first.map(|m| m.item.kind) {
                    Some(MediaKind::Video) => "VID ",
                    _ => "",
                };
                let label = format!(
                    "#{} {}{} ({}f · {}% · -{})",
                    g.id,
                    kind_badge,
                    truncate_end(first_name, 12),
                    g.members.len(),
                    g.similarity_pct,
                    format_bytes(g.reclaimable_bytes())
                );
                ListItem::new(label).style(Style::default().fg(theme::TEXT))
            })
            .collect();

        let list_title = if app.filter_query.is_empty() {
            format!(" Groups ({}) ", app.groups.len())
        } else {
            format!(
                " Groups ({}/{}) [/{}] ",
                app.filtered_indices.len(),
                app.groups.len(),
                app.filter_query
            )
        };

        let left_area = if app.filter_editing {
            let left_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(4)])
                .split(body[0]);
            let filter_input = Paragraph::new(format!("/{}", app.filter_query))
                .style(Style::default().fg(theme::TEXT))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(theme::ACCENT_ORCHID))
                        .title_style(
                            Style::default()
                                .fg(theme::ACCENT_ORCHID)
                                .add_modifier(Modifier::BOLD),
                        )
                        .title(" Filter (Enter apply · Esc clear) "),
                );
            f.render_widget(filter_input, left_chunks[0]);
            left_chunks[1]
        } else {
            body[0]
        };

        let group_list = List::new(list_items)
            .block(themed_block(list_title))
            .highlight_style(
                Style::default()
                    .bg(theme::PRIMARY)
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        f.render_stateful_widget(group_list, left_area, &mut app.group_list_state);

        if app.current_group().is_some() {
            let right = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Percentage(52),
                    Constraint::Min(6),
                    Constraint::Length(3),
                ])
                .split(body[1]);

            draw_preview_pair(f, app, right[0]);
            draw_member_table(f, app, right[1]);
            draw_score_breakdown(f, app, right[2]);
        } else {
            let no_match = Paragraph::new(format!(
                "\nNo groups match filter \"{}\"\n\nPress [Esc] to clear filter.",
                app.filter_query
            ))
            .style(Style::default().fg(theme::TEXT_MUTED))
            .alignment(Alignment::Center)
            .block(themed_block(" Filtered "));
            f.render_widget(no_match, body[1]);
        }
    }

    let notice = if app.filter_editing {
        "Type to filter by path, reason, or image/video  ·  [Backspace] Delete  ·  [Enter] Apply  ·  [Esc] Clear"
    } else {
        app.status_notice.as_deref().unwrap_or(
            "[↑/↓] Group  [←/→] File  [Space] Toggle  [o] Open  [/] Filter  [a] Auto  [s] Keep All  [Enter] Move  [q] Quit",
        )
    };
    let footer = Paragraph::new(format!(" {notice}"))
        .style(Style::default().fg(theme::TEXT_MUTED))
        .wrap(Wrap { trim: true });
    f.render_widget(footer, outer[2]);
}

fn draw_preview_pair(f: &mut Frame<'_>, app: &mut App, area: Rect) {
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);

    let (keep_info, sel_info) = {
        let Some(group) = app.current_group() else {
            return;
        };
        let keep_idx = group.primary_keep_index().unwrap_or(0);
        let sel_idx = app
            .selected_member
            .min(group.members.len().saturating_sub(1));

        let k = &group.members[keep_idx];
        let s = &group.members[sel_idx];

        (
            (
                k.item.path.clone(),
                format!(
                    " ✓ KEEP · {} ({}×{}, {}) ",
                    truncate_end(&k.item.file_name, 20),
                    k.item.width,
                    k.item.height,
                    format_bytes(k.item.size_bytes)
                ),
                theme::KEEP,
            ),
            (
                s.item.path.clone(),
                format!(
                    " {} SELECTED · {} ({}×{}, {}) ",
                    match s.action {
                        Action::Keep => "✓ KEEP",
                        Action::Trash => "✗ TRASH",
                    },
                    truncate_end(&s.item.file_name, 18),
                    s.item.width,
                    s.item.height,
                    format_bytes(s.item.size_bytes)
                ),
                match s.action {
                    Action::Keep => theme::KEEP,
                    Action::Trash => theme::TRASH,
                },
            ),
        )
    };

    render_cached_image(
        f,
        &mut app.image_cache,
        panes[0],
        &keep_info.0,
        &keep_info.1,
        keep_info.2,
    );
    render_cached_image(
        f,
        &mut app.image_cache,
        panes[1],
        &sel_info.0,
        &sel_info.1,
        sel_info.2,
    );
}

fn render_cached_image(
    f: &mut Frame<'_>,
    cache: &mut HashMap<PathBuf, Result<StatefulProtocol, String>>,
    area: Rect,
    path: &PathBuf,
    title: &str,
    border_color: Color,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .title_style(
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        )
        .title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);

    match cache.get_mut(path) {
        Some(Ok(protocol)) => {
            f.render_stateful_widget(StatefulImage::default(), inner, protocol);
        }
        Some(Err(err)) => {
            let msg = Paragraph::new(format!("Preview unavailable:\n{err}"))
                .style(Style::default().fg(theme::WARN))
                .wrap(Wrap { trim: true });
            f.render_widget(msg, inner);
        }
        None => {
            let msg =
                Paragraph::new("Loading preview...").style(Style::default().fg(theme::TEXT_MUTED));
            f.render_widget(msg, inner);
        }
    }
}

fn draw_member_table(f: &mut Frame<'_>, app: &App, area: Rect) {
    let Some(group) = app.current_group() else {
        return;
    };

    let match_label = match group.match_kind {
        MatchKind::Exact => "Exact 100%".to_string(),
        MatchKind::Visual { max_distance } => {
            format!("Visual {}% (Δ≤{max_distance})", group.similarity_pct)
        }
    };

    let rows: Vec<Row> = group
        .members
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            let is_sel = idx == app.selected_member;
            let action_cell = match m.action {
                Action::Keep => Cell::from("KEEP").style(
                    Style::default()
                        .fg(theme::KEEP)
                        .add_modifier(Modifier::BOLD),
                ),
                Action::Trash => Cell::from("TRASH").style(
                    Style::default()
                        .fg(theme::TRASH)
                        .add_modifier(Modifier::BOLD),
                ),
            };

            let row_style = if is_sel {
                Style::default().bg(theme::SURFACE).fg(theme::TEXT)
            } else {
                Style::default().fg(theme::TEXT)
            };

            let kind_badge = match m.item.kind {
                MediaKind::Image => "IMG",
                MediaKind::Video => "VID",
            };

            Row::new(vec![
                action_cell,
                Cell::from(kind_badge).style(Style::default().fg(theme::ACCENT_ORCHID)),
                Cell::from(format!("{}", m.score.total)),
                Cell::from(m.item.rel_path.to_string_lossy().to_string()),
                Cell::from(format!("{}×{}", m.item.width, m.item.height)),
                Cell::from(format_bytes(m.item.size_bytes)),
                Cell::from(m.score.reasons.join(", ")),
            ])
            .style(row_style)
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(6),
            Constraint::Length(4),
            Constraint::Length(6),
            Constraint::Percentage(28),
            Constraint::Length(11),
            Constraint::Length(10),
            Constraint::Percentage(38),
        ],
    )
    .header(
        Row::new(vec![
            "Action",
            "Type",
            "Score",
            "Path",
            "Dim",
            "Size",
            "Series & Quality Reasons",
        ])
        .style(
            Style::default()
                .fg(theme::PRIMARY_LIGHT)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(themed_block(format!(
        " Group #{} · {match_label} ",
        group.id
    )));

    f.render_widget(table, area);
}

fn draw_score_breakdown(f: &mut Frame<'_>, app: &App, area: Rect) {
    let Some(group) = app.current_group() else {
        return;
    };
    let sel_idx = app
        .selected_member
        .min(group.members.len().saturating_sub(1));
    let Some(m) = group.members.get(sel_idx) else {
        return;
    };

    let s = &m.score;
    let video_extra = match (&m.item.kind, &m.item.video_meta) {
        (MediaKind::Video, Some(vm)) => {
            let mbps = vm.bitrate as f64 / 1_000_000.0;
            format!(
                "  ·  {}  ·  {}  ·  {:.0}fps  ·  {:.1} Mbps",
                format_duration(vm.duration_secs),
                vm.codec.to_ascii_uppercase(),
                vm.fps,
                mbps
            )
        }
        _ => format!("  ·  {}", m.item.format_label),
    };

    let line = Line::from(vec![
        Span::styled(
            format!(" Score {} ", s.total),
            Style::default()
                .fg(theme::TEXT)
                .bg(theme::SURFACE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " = Series {:+} · Time {:+} · Quality {:+} · Penalty {:+} · Tie {:+}",
                s.series_score, s.temporal_score, s.quality_score, s.penalty, s.tiebreaker
            ),
            Style::default().fg(theme::PRIMARY_LIGHT),
        ),
        Span::styled(video_extra, Style::default().fg(theme::TEXT_MUTED)),
    ]);

    let bar = Paragraph::new(line).block(themed_block(" Selected Breakdown "));
    f.render_widget(bar, area);
}

fn draw_confirm_modal(f: &mut Frame<'_>, app: &App) {
    let area = centered_rect(64, 34, f.area());
    f.render_widget(Clear, area);

    let text = format!(
        "\nMove {} files ({}) to:\n{}\n\nOriginal directory structure will be preserved and a manifest.json\nwill be written so you can restore anytime with `nonodup undo`.\n\n[y / Enter] Confirm Move      [n / Esc] Back to Review",
        app.total_trash_files(),
        format_bytes(app.total_reclaimable_bytes()),
        app.config.trash_dir.display()
    );
    let modal = Paragraph::new(text)
        .style(Style::default().fg(theme::TEXT))
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme::WARN))
                .title_style(
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                )
                .title(" Confirm Move to Trash "),
        );
    f.render_widget(modal, area);
}

fn draw_done(f: &mut Frame<'_>, report: MoveReport) {
    let area = centered_rect(72, 42, f.area());
    let skipped = if report.skipped.is_empty() {
        String::new()
    } else {
        format!("\nSkipped: {}\n", report.skipped.len())
    };
    let text = format!(
        "\n✓ Moved {} files ({})\n\nTrash folder:\n  {}\n{skipped}\nTo restore all moved files later:\n  nonodup undo \"{}\"\n\nPress [Enter] or [q] to exit.",
        report.moved_count,
        format_bytes(report.moved_bytes),
        report.trash_dir.display(),
        report.trash_dir.display()
    );
    let panel = Paragraph::new(text)
        .style(Style::default().fg(theme::TEXT))
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme::KEEP))
                .title_style(
                    Style::default()
                        .fg(theme::KEEP)
                        .add_modifier(Modifier::BOLD),
                )
                .title(" Move Complete "),
        );
    f.render_widget(panel, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn truncate_end(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}
