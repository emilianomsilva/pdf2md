use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Style},
    widgets::{Block, Borders, Gauge, List, ListItem, ListState, Paragraph},
    Terminal,
};
use std::{
    collections::VecDeque,
    io::{self, IsTerminal},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct UiState {
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
    pub active: Vec<String>,
    pub errors: VecDeque<String>,
    pub memory: String,
    pub system_memory: String,
    pub job_limit: usize,
    pub limit_reason: String,
    pub input_bytes: u64,
    pub output_bytes: u64,
}

impl UiState {
    pub fn new(total: usize) -> Self {
        Self {
            total,
            ..Self::default()
        }
    }

    pub fn begin(&mut self, name: String) {
        self.active.push(name);
    }

    pub fn finish(&mut self, name: &str, error: Option<String>) {
        if let Some(index) = self.active.iter().position(|item| item == name) {
            self.active.remove(index);
        }
        self.completed += 1;
        if let Some(message) = error {
            self.failed += 1;
            self.errors.push_back(message);
        }
    }

    pub fn output_failure(&mut self, message: String) {
        self.failed += 1;
        self.errors.push_back(message);
    }

    pub fn record_sizes(&mut self, input_bytes: u64, output_bytes: u64) {
        self.input_bytes += input_bytes;
        self.output_bytes += output_bytes;
    }

    pub fn scheduler(&mut self, limit: usize, reason: String) {
        self.job_limit = limit;
        self.limit_reason = reason;
    }
}

pub fn terminal_available() -> bool {
    io::stdout().is_terminal() && io::stderr().is_terminal() && io::stdin().is_terminal()
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen);
    }
}

fn layout_areas(area: Rect) -> (Rect, Rect, Rect, Rect) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(4)])
        .split(columns[0]);
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(14), Constraint::Min(3)])
        .split(columns[1]);
    (left[0], left[1], right[0], right[1])
}

fn move_selection(selected: &mut usize, count: usize, older: bool, amount: usize) {
    if count == 0 {
        *selected = 0;
    } else if older {
        *selected = selected.saturating_sub(amount);
    } else {
        *selected = selected.saturating_add(amount).min(count - 1);
    }
}

fn format_bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut number = value as f64;
    let mut unit = 0;
    while number >= 1024.0 && unit < UNITS.len() - 1 {
        number /= 1024.0;
        unit += 1;
    }
    format!("{number:.1} {}", UNITS[unit])
}

fn size_change(input: u64, output: u64) -> String {
    if input == 0 {
        return "n/a".into();
    }
    if output <= input {
        let saved = input - output;
        format!(
            "{} ({:.1}%)",
            format_bytes(saved),
            saved as f64 * 100.0 / input as f64
        )
    } else {
        let increase = output - input;
        format!(
            "+{} ({:.1}%)",
            format_bytes(increase),
            increase as f64 * 100.0 / input as f64
        )
    }
}

fn draw(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    snapshot: &UiState,
    started: Instant,
    finished: bool,
    selected_error: &mut ListState,
) {
    let elapsed = started.elapsed().as_secs();
    let _ = terminal.draw(|frame| {
        let (progress_area, active_area, status_area, errors_area) = layout_areas(frame.area());
        let progress = if snapshot.total == 0 {
            0.0
        } else {
            snapshot.completed as f64 / snapshot.total as f64
        };
        let progress_title = if finished {
            "Conversion complete"
        } else {
            "Recursive conversion"
        };
        frame.render_widget(
            Gauge::default()
                .block(Block::default().borders(Borders::ALL).title(progress_title))
                .gauge_style(Style::default().fg(if finished {
                    Color::Green
                } else {
                    Color::Cyan
                }))
                .ratio(progress.clamp(0.0, 1.0))
                .label(format!(
                    "{}/{} completed",
                    snapshot.completed, snapshot.total
                )),
            progress_area,
        );

        let active: Vec<_> = if snapshot.active.is_empty() {
            vec![ListItem::new("No active jobs")]
        } else {
            snapshot
                .active
                .iter()
                .map(|name| ListItem::new(name.as_str()))
                .collect()
        };
        frame.render_widget(
            List::new(active).block(Block::default().borders(Borders::ALL).title("Active jobs")),
            active_area,
        );

        let pending = snapshot.total.saturating_sub(snapshot.completed);
        let metrics = format!(
            "Jobs: {}/{}\nLimit: {}\nFailures: {}\nCompleted: {}\nRemaining: {}\nElapsed: {:02}:{:02}\nApp RAM: {}\nSys RAM: {}\nPDF input: {}\nMarkdown: {}\n{}: {}{}",
            snapshot.active.len(),
            snapshot.job_limit,
            snapshot.limit_reason,
            snapshot.failed,
            snapshot.completed,
            pending,
            elapsed / 60,
            elapsed % 60,
            snapshot.memory,
            snapshot.system_memory,
            format_bytes(snapshot.input_bytes),
            format_bytes(snapshot.output_bytes),
            if snapshot.output_bytes <= snapshot.input_bytes {
                "Saved"
            } else {
                "Increase"
            },
            size_change(snapshot.input_bytes, snapshot.output_bytes),
            if finished { "\nPress Enter, Esc, or q to exit" } else { "" },
        );
        let status_title = if finished { "Final summary" } else { "Status" };
        frame.render_widget(
            Paragraph::new(metrics)
                .block(Block::default().borders(Borders::ALL).title(status_title)),
            status_area,
        );

        let errors: Vec<_> = if snapshot.errors.is_empty() {
            vec![ListItem::new("No failures")]
        } else {
            snapshot
                .errors
                .iter()
                .map(|message| ListItem::new(message.as_str()))
                .collect()
        };
        let title = format!("Failures ({}) [arrows/wheel]", snapshot.errors.len());
        frame.render_stateful_widget(
            List::new(errors)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(Style::default().bg(Color::DarkGray)),
            errors_area,
            selected_error,
        );
    });
}

pub fn run(state: Arc<Mutex<UiState>>, done: Arc<std::sync::atomic::AtomicBool>) {
    if enable_raw_mode().is_err() {
        return;
    }
    let _guard = TerminalGuard;
    let mut stdout = io::stdout();
    if execute!(stdout, EnterAlternateScreen, EnableMouseCapture).is_err() {
        return;
    }
    let backend = CrosstermBackend::new(stdout);
    let Ok(mut terminal) = Terminal::new(backend) else {
        return;
    };

    let started = Instant::now();
    let mut selected_index = 0usize;
    let mut previous_error_count = 0usize;
    let mut selected_error = ListState::default();
    loop {
        let snapshot = state.lock().map(|state| state.clone()).unwrap_or_default();
        let finished = done.load(std::sync::atomic::Ordering::Acquire);
        if snapshot.errors.len() > previous_error_count
            && selected_index == previous_error_count.saturating_sub(1)
        {
            selected_index = snapshot.errors.len() - 1;
        }
        previous_error_count = snapshot.errors.len();
        if !snapshot.errors.is_empty() {
            selected_index = selected_index.min(snapshot.errors.len() - 1);
            selected_error.select(Some(selected_index));
        } else {
            selected_error.select(None);
        }
        draw(
            &mut terminal,
            &snapshot,
            started,
            finished,
            &mut selected_error,
        );

        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        let _ = disable_raw_mode();
                        let _ = execute!(
                            terminal.backend_mut(),
                            DisableMouseCapture,
                            LeaveAlternateScreen
                        );
                        drop(terminal);
                        drop(_guard);
                        std::process::exit(130);
                    }
                    if finished
                        && matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q'))
                    {
                        break;
                    }
                    let count = snapshot.errors.len();
                    match key.code {
                        KeyCode::Up => move_selection(&mut selected_index, count, true, 1),
                        KeyCode::Down => move_selection(&mut selected_index, count, false, 1),
                        KeyCode::PageUp => move_selection(&mut selected_index, count, true, 8),
                        KeyCode::PageDown => move_selection(&mut selected_index, count, false, 8),
                        KeyCode::Home => selected_index = 0,
                        KeyCode::End => selected_index = count.saturating_sub(1),
                        _ => {}
                    }
                }
                Ok(Event::Mouse(mouse)) => {
                    let size = terminal.size().unwrap_or_default();
                    let errors_area = layout_areas(Rect::new(0, 0, size.width, size.height)).3;
                    let over_errors = errors_area.contains(Position::new(mouse.column, mouse.row));
                    if over_errors {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                move_selection(&mut selected_index, snapshot.errors.len(), true, 3)
                            }
                            MouseEventKind::ScrollDown => {
                                move_selection(&mut selected_index, snapshot.errors.len(), false, 3)
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
