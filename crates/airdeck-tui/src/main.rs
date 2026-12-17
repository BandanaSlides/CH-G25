use airdeck_core::{
    format_timecode, AirDeckCore, AirStatus, CoreCommand, CoreEvent, CoreSnapshot, MpvOutputMode,
    OperatingMode, ScheduleStore, SegmentKind,
};
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, List, ListItem, ListState, Paragraph, Tabs};
use ratatui::{Frame, Terminal};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(
    name = "airdeck-tui",
    version,
    about = "Lightweight Ratatui terminal broadcast deck powered by airdeck-core + libmpv"
)]
struct CliArgs {
    /// Custom configuration directory (defaults to XDG ~/.config/airdeck)
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Starting mode: `channel` or `standard`
    #[arg(long, value_parser = ["channel", "standard"])]
    mode: Option<String>,

    /// Index a local media folder on launch
    #[arg(long)]
    folder: Option<PathBuf>,

    /// Use null audio output (useful for headless testing without PipeWire/PulseAudio)
    #[arg(long)]
    null_audio: bool,

    /// Local media files or stream URLs to open
    inputs: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightPaneTab {
    Library,
    AdPool,
    Cast,
}

impl RightPaneTab {
    fn index(self) -> usize {
        match self {
            Self::Library => 0,
            Self::AdPool => 1,
            Self::Cast => 2,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Library => Self::AdPool,
            Self::AdPool => Self::Cast,
            Self::Cast => Self::Library,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusPane {
    Rundown,
    RightPane,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Normal,
    EnterStreamUrl,
    EditChannelLabel,
}

struct TuiState {
    focus: FocusPane,
    right_tab: RightPaneTab,
    rundown_sel: usize,
    right_sel: usize,
    input_mode: InputMode,
    input_buffer: String,
    status_line: String,
}

impl Default for TuiState {
    fn default() -> Self {
        Self {
            focus: FocusPane::Rundown,
            right_tab: RightPaneTab::Library,
            rundown_sel: 0,
            right_sel: 0,
            input_mode: InputMode::Normal,
            input_buffer: String::new(),
            status_line: "Ready — press Space to Play, Enter to TAKE, b for Commercial Break, q to quit"
                .to_string(),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = CliArgs::parse();
    let store = match args.config_dir {
        Some(dir) => ScheduleStore::with_dir(dir),
        None => ScheduleStore::default_store(),
    };

    let output_mode = if args.null_audio {
        MpvOutputMode::HeadlessNull
    } else {
        MpvOutputMode::HeadlessAudio
    };

    let core = AirDeckCore::start_with_mpv(output_mode, store)?;

    if let Some(ref m) = args.mode {
        let mode = if m == "standard" {
            OperatingMode::Standard
        } else {
            OperatingMode::Channel
        };
        let _ = core.dispatch(CoreCommand::SetMode(mode));
    }

    if let Some(ref folder) = args.folder {
        let _ = core.dispatch(CoreCommand::AddIndexedFolder(folder.clone()));
    }

    for (i, input) in args.inputs.iter().enumerate() {
        let play_now = i == 0;
        if input.contains("://") {
            let _ = core.dispatch(CoreCommand::OpenStreamUrl {
                url: input.clone(),
                title: None,
                play_immediately: play_now,
            });
        } else {
            let _ = core.dispatch(CoreCommand::OpenLocalFile {
                path: PathBuf::from(input),
                play_immediately: play_now,
            });
        }
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_event_loop(&mut terminal, Arc::clone(&core));

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    core.shutdown();

    res?;
    Ok(())
}

fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    core: Arc<AirDeckCore>,
) -> io::Result<()> {
    let event_rx = core.subscribe();
    let mut ui = TuiState::default();

    loop {
        while let Ok(ev) = event_rx.try_recv() {
            if let CoreEvent::Toast { message, .. } = ev {
                ui.status_line = message;
            }
        }

        let snap = core.snapshot();
        clamp_selections(&mut ui, &snap);
        terminal.draw(|f| draw_ui(f, &snap, &ui))?;

        if event::poll(Duration::from_millis(80))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if handle_key(&core, &snap, &mut ui, key.code) {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn clamp_selections(ui: &mut TuiState, snap: &CoreSnapshot) {
    let q_len = snap.active_queue().len();
    if q_len == 0 {
        ui.rundown_sel = 0;
    } else if ui.rundown_sel >= q_len {
        ui.rundown_sel = q_len - 1;
    }

    let r_len = match ui.right_tab {
        RightPaneTab::Library => snap.library_items.len(),
        RightPaneTab::AdPool => snap.commercial_pool.len(),
        RightPaneTab::Cast => snap.cast_targets.len(),
    };
    if r_len == 0 {
        ui.right_sel = 0;
    } else if ui.right_sel >= r_len {
        ui.right_sel = r_len - 1;
    }
}

/// Returns `true` if the user requested to quit.
fn handle_key(
    core: &Arc<AirDeckCore>,
    snap: &CoreSnapshot,
    ui: &mut TuiState,
    code: KeyCode,
) -> bool {
    match ui.input_mode {
        InputMode::EnterStreamUrl => {
            match code {
                KeyCode::Esc => {
                    ui.input_mode = InputMode::Normal;
                    ui.input_buffer.clear();
                }
                KeyCode::Enter => {
                    let url = ui.input_buffer.trim().to_string();
                    ui.input_mode = InputMode::Normal;
                    ui.input_buffer.clear();
                    if !url.is_empty() {
                        let _ = core.dispatch(CoreCommand::OpenStreamUrl {
                            url,
                            title: None,
                            play_immediately: true,
                        });
                    }
                }
                KeyCode::Backspace => {
                    ui.input_buffer.pop();
                }
                KeyCode::Char(c) => ui.input_buffer.push(c),
                _ => {}
            }
            return false;
        }
        InputMode::EditChannelLabel => {
            match code {
                KeyCode::Esc => {
                    ui.input_mode = InputMode::Normal;
                    ui.input_buffer.clear();
                }
                KeyCode::Enter => {
                    let lbl = ui.input_buffer.trim().to_string();
                    ui.input_mode = InputMode::Normal;
                    ui.input_buffer.clear();
                    if !lbl.is_empty() {
                        let _ = core.dispatch(CoreCommand::SetChannelLabel(lbl));
                    }
                }
                KeyCode::Backspace => {
                    ui.input_buffer.pop();
                }
                KeyCode::Char(c) => ui.input_buffer.push(c),
                _ => {}
            }
            return false;
        }
        InputMode::Normal => {}
    }

    match code {
        KeyCode::Char('q') => return true,
        KeyCode::Char(' ') => {
            let _ = core.dispatch(CoreCommand::PlayPause);
        }
        KeyCode::Left => {
            let _ = core.dispatch(CoreCommand::SeekRelative(-5.0));
        }
        KeyCode::Right => {
            let _ = core.dispatch(CoreCommand::SeekRelative(5.0));
        }
        KeyCode::Char('n') => {
            let _ = core.dispatch(CoreCommand::NextSegment);
        }
        KeyCode::Char('p') => {
            let _ = core.dispatch(CoreCommand::PrevSegment);
        }
        KeyCode::Char('b') => {
            let _ = core.dispatch(CoreCommand::ToggleBreak);
        }
        KeyCode::Char('o') => {
            let _ = core.dispatch(CoreCommand::CycleBugOpacity);
        }
        KeyCode::Char('c') => {
            let _ = core.dispatch(CoreCommand::CycleCrtMode);
        }
        KeyCode::Char('l') => {
            let _ = core.dispatch(CoreCommand::ShowChyronNow);
        }
        KeyCode::Char('m') => {
            let _ = core.dispatch(CoreCommand::ToggleMute);
        }
        KeyCode::Char('g') => {
            let _ = core.dispatch(CoreCommand::ToggleMode);
        }
        KeyCode::Char('u') => {
            ui.input_mode = InputMode::EnterStreamUrl;
            ui.input_buffer.clear();
        }
        KeyCode::Char('e') => {
            ui.input_mode = InputMode::EditChannelLabel;
            ui.input_buffer = snap.channel_label.clone();
        }
        KeyCode::Char('h') => {
            ui.focus = FocusPane::Rundown;
        }
        KeyCode::Tab => {
            if ui.focus == FocusPane::Rundown {
                ui.focus = FocusPane::RightPane;
            } else {
                ui.right_tab = ui.right_tab.next();
                ui.right_sel = 0;
            }
        }
        KeyCode::BackTab => {
            ui.focus = match ui.focus {
                FocusPane::Rundown => FocusPane::RightPane,
                FocusPane::RightPane => FocusPane::Rundown,
            };
        }
        KeyCode::Down | KeyCode::Char('j') => match ui.focus {
            FocusPane::Rundown => {
                if ui.rundown_sel + 1 < snap.active_queue().len() {
                    ui.rundown_sel += 1;
                }
            }
            FocusPane::RightPane => {
                ui.right_sel = ui.right_sel.saturating_add(1);
            }
        },
        KeyCode::Up | KeyCode::Char('k') => match ui.focus {
            FocusPane::Rundown => {
                ui.rundown_sel = ui.rundown_sel.saturating_sub(1);
            }
            FocusPane::RightPane => {
                ui.right_sel = ui.right_sel.saturating_sub(1);
            }
        },
        KeyCode::Char('K') => {
            if ui.focus == FocusPane::Rundown {
                if let Some(seg) = snap.active_queue().get(ui.rundown_sel) {
                    let _ = core.dispatch(CoreCommand::MoveSegmentUp(seg.id));
                    ui.rundown_sel = ui.rundown_sel.saturating_sub(1);
                }
            }
        }
        KeyCode::Char('J') => {
            if ui.focus == FocusPane::Rundown {
                if let Some(seg) = snap.active_queue().get(ui.rundown_sel) {
                    let _ = core.dispatch(CoreCommand::MoveSegmentDown(seg.id));
                    if ui.rundown_sel + 1 < snap.active_queue().len() {
                        ui.rundown_sel += 1;
                    }
                }
            }
        }
        KeyCode::Char('x') | KeyCode::Delete => match ui.focus {
            FocusPane::Rundown => {
                if let Some(seg) = snap.active_queue().get(ui.rundown_sel) {
                    let _ = core.dispatch(CoreCommand::RemoveSegment(seg.id));
                }
            }
            FocusPane::RightPane if ui.right_tab == RightPaneTab::AdPool => {
                if let Some(clip) = snap.commercial_pool.get(ui.right_sel) {
                    let _ = core.dispatch(CoreCommand::RemoveCommercialClip(clip.id));
                }
            }
            _ => {}
        },
        KeyCode::Char('s') => {
            let core_bg = Arc::clone(core);
            ui.status_line = "Scanning external displays & LAN cast targets…".to_string();
            std::thread::spawn(move || {
                let _ = core_bg.dispatch(CoreCommand::DiscoverCastTargets);
            });
        }
        KeyCode::Char('D') => {
            let _ = core.dispatch(CoreCommand::DisconnectCast);
        }
        KeyCode::Char('+') => {
            if ui.focus == FocusPane::RightPane && ui.right_tab == RightPaneTab::Library {
                if let Some(item) = snap.library_items.get(ui.right_sel) {
                    let _ = core.dispatch(CoreCommand::AddToRundown(
                        item.to_segment(Some(SegmentKind::Program)),
                    ));
                }
            }
        }
        KeyCode::Char('a') => {
            if ui.focus == FocusPane::RightPane && ui.right_tab == RightPaneTab::Library {
                if let Some(item) = snap.library_items.get(ui.right_sel) {
                    let _ = core.dispatch(CoreCommand::AddToCommercialPool(
                        item.to_segment(Some(SegmentKind::Commercial)),
                    ));
                }
            }
        }
        KeyCode::Enter => match ui.focus {
            FocusPane::Rundown => {
                if let Some(seg) = snap.active_queue().get(ui.rundown_sel) {
                    let _ = core.dispatch(CoreCommand::TakeSegment(seg.id));
                }
            }
            FocusPane::RightPane => match ui.right_tab {
                RightPaneTab::Library => {
                    if let Some(item) = snap.library_items.get(ui.right_sel) {
                        let _ = core.dispatch(CoreCommand::OpenLocalFile {
                            path: item.path.clone(),
                            play_immediately: true,
                        });
                    }
                }
                RightPaneTab::Cast => {
                    if let Some(target) = snap.cast_targets.get(ui.right_sel) {
                        let _ = core.dispatch(CoreCommand::ConnectCastTarget(target.id.clone()));
                    }
                }
                RightPaneTab::AdPool => {
                    let _ = core.dispatch(CoreCommand::TriggerBreakNow {
                        max_duration_secs: None,
                    });
                }
            },
        },
        _ => {}
    }
    false
}

fn draw_ui(f: &mut Frame, snap: &CoreSnapshot, ui: &TuiState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(5),
            Constraint::Min(8),
            Constraint::Length(3),
        ])
        .split(f.area());

    // 1. Header Bar
    let (status_color, status_text) = match snap.air_status {
        AirStatus::OnAir => (Color::Red, " ● ON AIR "),
        AirStatus::AdBreak => (Color::Yellow, " ◆ AD BREAK "),
        AirStatus::Casting => (Color::Green, " ◉ CASTING "),
        AirStatus::Paused => (Color::Gray, " ❚❚ PAUSED "),
        AirStatus::Standby => (Color::DarkGray, " ○ STANDBY "),
    };

    let header_line = Line::from(vec![
        Span::styled(
            format!(" {} ", snap.channel_label),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            status_text,
            Style::default()
                .fg(Color::Black)
                .bg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "  Mode: {}  |  Bug: {}  |  CRT: {}  |  Vol: {:>3}%{}  |  {}",
            snap.mode.label(),
            snap.overlays.bug_opacity.label(),
            snap.overlays.crt_mode.label(),
            snap.volume.round() as i32,
            if snap.muted { " (MUTED)" } else { "" },
            snap.cast_state.summary_text()
        )),
    ]);
    let header = Paragraph::new(header_line).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" AIRDECK BROADCAST DECK (TUI) "),
    );
    f.render_widget(header, chunks[0]);

    // 2. Now Playing & Progress / Break Countdown
    let np_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Length(3)])
        .split(chunks[1]);

    let np_title = snap
        .now_playing
        .as_ref()
        .map(|s| format!("{} [{}]", s.title, s.kind.badge()))
        .unwrap_or_else(|| "Standby — select a segment and press Enter to TAKE".to_string());

    let extra_banner = if snap.break_status.in_break {
        format!(
            "   ◆ AD BREAK: {} left (Clip {}/{})",
            snap.break_status.formatted_countdown,
            snap.break_status.clip_index,
            snap.break_status.clip_count
        )
    } else if snap.chyron.visible {
        format!("   [CHYRON LIVE: {}]", snap.chyron.title)
    } else {
        String::new()
    };

    let np_para = Paragraph::new(Line::from(vec![
        Span::styled(" NOW: ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::styled(np_title, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(extra_banner, Style::default().fg(Color::Yellow)),
    ]))
    .block(Block::default().borders(Borders::LEFT | Borders::RIGHT | Borders::TOP));
    f.render_widget(np_para, np_chunks[0]);

    let ratio = if snap.duration > 0.1 {
        (snap.time_pos / snap.duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let gauge = Gauge::default()
        .block(Block::default().borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM))
        .gauge_style(Style::default().fg(if snap.break_status.in_break {
            Color::Yellow
        } else {
            Color::Cyan
        }))
        .ratio(ratio)
        .label(format!(
            "{} / {}",
            format_timecode(snap.time_pos),
            format_timecode(snap.duration)
        ));
    f.render_widget(gauge, np_chunks[1]);

    // 3. Main Split: Rundown Queue (Left) + Library/AdPool/Cast (Right)
    let body_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(chunks[2]);

    // Left Pane: Rundown Queue
    let queue = snap.active_queue();
    let items: Vec<ListItem> = queue
        .iter()
        .enumerate()
        .map(|(i, seg)| {
            let is_airing = snap.now_playing.as_ref().map(|n| n.id) == Some(seg.id);
            let marker = if is_airing { "▶" } else { " " };
            let status_tag = if !seg.is_playable() {
                "⚠ MISSING"
            } else {
                seg.kind.badge()
            };
            let dur = seg
                .duration_secs
                .map(format_timecode)
                .unwrap_or_else(|| "--:--".to_string());
            let style = if !seg.is_playable() {
                Style::default().fg(Color::Red)
            } else if is_airing {
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
            } else if seg.kind.is_break_content() {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default()
            };
            ListItem::new(format!(
                "{marker} {:02}. [{}] {} ({})",
                i + 1,
                status_tag,
                seg.title,
                dur
            ))
            .style(style)
        })
        .collect();

    let left_border = if ui.focus == FocusPane::Rundown {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let mut rundown_state = ListState::default();
    if !queue.is_empty() {
        rundown_state.select(Some(ui.rundown_sel));
    }
    let rundown_title = format!(
        " {} ({}) [Enter=TAKE, J/K=Move, x=Del] ",
        if snap.mode == OperatingMode::Channel {
            "RUNDOWN"
        } else {
            "QUEUE"
        },
        queue.len()
    );
    let rundown_list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(left_border)
                .title(rundown_title),
        )
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(rundown_list, body_cols[0], &mut rundown_state);

    // Right Pane: Tabs + List
    let right_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(4)])
        .split(body_cols[1]);

    let right_border = if ui.focus == FocusPane::RightPane {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let tabs = Tabs::new(vec![
        format!("Library ({})", snap.library_items.len()),
        format!("Ad Pool ({})", snap.commercial_pool.len()),
        format!("Cast ({})", snap.cast_targets.len()),
    ])
    .select(ui.right_tab.index())
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(right_border)
            .title(" [Tab] Switch Pane "),
    )
    .highlight_style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );
    f.render_widget(tabs, right_chunks[0]);

    let right_items: Vec<ListItem> = match ui.right_tab {
        RightPaneTab::Library => snap
            .library_items
            .iter()
            .map(|it| {
                ListItem::new(format!(
                    "[{}] {}",
                    it.suggested_kind.badge(),
                    it.relative_path.display()
                ))
            })
            .collect(),
        RightPaneTab::AdPool => snap
            .commercial_pool
            .iter()
            .map(|c| {
                let dur = c
                    .duration_secs
                    .map(format_timecode)
                    .unwrap_or_else(|| "00:30".into());
                ListItem::new(format!("[AD] {} ({dur})", c.title))
                    .style(Style::default().fg(Color::Yellow))
            })
            .collect(),
        RightPaneTab::Cast => snap
            .cast_targets
            .iter()
            .map(|t| {
                let active = snap
                    .cast_state
                    .active_target()
                    .map(|a| a.id == t.id)
                    .unwrap_or(false);
                let prefix = if active { "◉ " } else { "○ " };
                ListItem::new(format!("{prefix}{} — {}", t.name, t.subtitle))
            })
            .collect(),
    };

    let right_hint = match ui.right_tab {
        RightPaneTab::Library => " [Enter=Play, +=Rundown, a=AdPool] ",
        RightPaneTab::AdPool => " [Enter=Air Pod, x=Remove] ",
        RightPaneTab::Cast => " [s=Scan TVs, Enter=Connect, D=Disconnect] ",
    };
    let mut right_state = ListState::default();
    if !right_items.is_empty() {
        right_state.select(Some(ui.right_sel));
    }
    let right_list = List::new(right_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(right_border)
                .title(right_hint),
        )
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(right_list, right_chunks[1], &mut right_state);

    // 4. Footer Status & Hotkeys
    let footer = Paragraph::new(vec![
        Line::from(Span::styled(
            format!(" {}", ui.status_line),
            Style::default().fg(Color::Cyan),
        )),
        Line::from(
            " [Space] Play/Pause  [b] Break  [o] Bug  [c] CRT  [l] Chyron  [g] Mode  [n/p] Next/Prev  [u] URL  [e] Label  [q] Quit",
        ),
    ])
    .block(Block::default().borders(Borders::ALL));
    f.render_widget(footer, chunks[3]);

    // Optional Input Modal (Stream URL or Channel Label)
    if ui.input_mode != InputMode::Normal {
        let popup_area = centered_rect(65, 20, f.area());
        f.render_widget(Clear, popup_area);
        let title = match ui.input_mode {
            InputMode::EnterStreamUrl => " Open Stream URL (Enter to play, Esc to cancel) ",
            InputMode::EditChannelLabel => " Edit Channel Label (Enter to save, Esc to cancel) ",
            InputMode::Normal => "",
        };
        let input = Paragraph::new(format!(" {}", ui.input_buffer)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow))
                .title(title),
        );
        f.render_widget(input, popup_area);
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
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
        .split(popup_layout[1])[1]
}
