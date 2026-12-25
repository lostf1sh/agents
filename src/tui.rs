use crate::check::{check_harnesses, is_outdated};
use crate::detect::detect_harnesses;
use crate::model::{CheckResult, DetectedHarness, HarnessSpec, UpdateOutcome, UpdateStatus};
use crate::planner::plan_or_resolve;
use crate::runner::{EventSink, RunEvent, RunOptions, execute_updates};
use anyhow::{Result, bail};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use futures::future::LocalBoxFuture;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Paragraph, Row as TableRow, Table, TableState};
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const TICK: Duration = Duration::from_millis(100);
const MAX_LOG_LINES: usize = 5_000;

pub struct TuiOptions {
    pub specs: Vec<HarnessSpec>,
    pub path_entries: Vec<PathBuf>,
    pub concurrency: usize,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Idle,
    Queued,
    Running,
    Finished(UpdateStatus, String),
}

struct Row {
    harness: DetectedHarness,
    latest: Option<String>,
    check_error: Option<String>,
    checked: bool,
    selected: bool,
    status: Status,
    log: Vec<String>,
}

impl Row {
    fn new(harness: DetectedHarness) -> Self {
        Self {
            harness,
            latest: None,
            check_error: None,
            checked: false,
            selected: false,
            status: Status::Idle,
            log: Vec::new(),
        }
    }

    fn is_outdated(&self) -> bool {
        match (&self.harness.version, &self.harness.spec.pin, &self.latest) {
            (Some(installed), Some(pin), _) => installed != pin,
            (Some(installed), None, Some(latest)) => is_outdated(installed, latest) == Some(true),
            _ => false,
        }
    }

    fn push_log(&mut self, line: &str) {
        if self.log.len() >= MAX_LOG_LINES {
            self.log.drain(..MAX_LOG_LINES / 10);
        }
        self.log
            .push(line.chars().filter(|c| !c.is_control()).collect());
    }
}

/// What the event loop has to do after a key press.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    None,
    Refresh,
    Update,
    Quit,
}

/// Owned copy of `RunEvent`, so it can cross a channel.
enum Progress {
    Started { id: String, command: String },
    Line { id: String, line: String },
    Finished(Box<UpdateOutcome>),
}

impl From<RunEvent<'_>> for Progress {
    fn from(event: RunEvent<'_>) -> Self {
        match event {
            RunEvent::Started { id, command } => Self::Started {
                id: id.to_string(),
                command: command.to_string(),
            },
            RunEvent::Line { id, line } => Self::Line {
                id: id.to_string(),
                line: line.to_string(),
            },
            RunEvent::Finished(outcome) => Self::Finished(Box::new(outcome.clone())),
        }
    }
}

#[derive(Default)]
struct App {
    rows: Vec<Row>,
    table: TableState,
    /// Lines scrolled up from the end of the log.
    log_scroll: usize,
    detecting: bool,
    checking: bool,
    updating: bool,
    quit_armed: bool,
    message: Option<String>,
    tick: usize,
}

impl App {
    fn busy(&self) -> bool {
        self.detecting || self.checking || self.updating
    }

    fn current(&self) -> Option<&Row> {
        self.rows.get(self.table.selected()?)
    }

    fn row_mut(&mut self, id: &str) -> Option<&mut Row> {
        self.rows.iter_mut().find(|r| r.harness.spec.id == id)
    }

    fn move_cursor(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let at = self.table.selected().unwrap_or(0);
        let to = at.saturating_add_signed(delta).min(self.rows.len() - 1);
        if to != at {
            self.log_scroll = 0;
        }
        self.table.select(Some(to));
    }

    fn scroll_log(&mut self, delta: isize) {
        let max = self.current().map_or(0, |r| r.log.len().saturating_sub(1));
        self.log_scroll = self.log_scroll.saturating_add_signed(delta).min(max);
    }

    fn on_key(&mut self, key: KeyEvent) -> Action {
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl_c || matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
            if self.updating && !self.quit_armed {
                self.quit_armed = true;
                self.message =
                    Some("Updates are running. Press q again to stop them and quit.".into());
                return Action::None;
            }
            return Action::Quit;
        }
        self.quit_armed = false;
        self.message = None;

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::Home | KeyCode::Char('g') => self.move_cursor(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => self.move_cursor(isize::MAX),
            KeyCode::PageUp => self.scroll_log(10),
            KeyCode::PageDown => self.scroll_log(-10),
            KeyCode::Char(' ') => {
                if let Some(row) = self.table.selected().and_then(|i| self.rows.get_mut(i)) {
                    row.selected = !row.selected;
                }
            }
            KeyCode::Char('a') => {
                let eligible = |r: &Row| r.is_outdated() && !r.harness.spec.disabled;
                let select = self.rows.iter().any(|r| eligible(r) && !r.selected);
                for row in &mut self.rows {
                    row.selected = select && eligible(row);
                }
            }
            KeyCode::Char('u') | KeyCode::Enter => {
                if self.updating || self.detecting {
                    self.message = Some("Wait for the current work to finish.".into());
                } else if !self.rows.is_empty() {
                    return Action::Update;
                }
            }
            KeyCode::Char('r') => {
                if self.busy() {
                    self.message = Some("Wait for the current work to finish.".into());
                } else {
                    return Action::Refresh;
                }
            }
            _ => {}
        }
        Action::None
    }

    fn set_detected(&mut self, detected: Vec<DetectedHarness>) {
        let cursor = self.current().map(|r| r.harness.spec.id.clone());
        self.rows = detected.into_iter().map(Row::new).collect();
        let at = cursor.and_then(|id| self.rows.iter().position(|r| r.harness.spec.id == id));
        self.table
            .select((!self.rows.is_empty()).then(|| at.unwrap_or(0)));
        self.log_scroll = 0;
        self.detecting = false;
    }

    fn set_checked(&mut self, results: Vec<CheckResult>) {
        for result in results {
            if let Some(row) = self.row_mut(&result.harness_id) {
                row.latest = result.latest_version;
                row.check_error = result.error;
                row.checked = true;
            }
        }
        self.checking = false;
    }

    /// Settle what needs no command and return the harnesses to run. Updates every selected row,
    /// or the one under the cursor if nothing is selected.
    fn take_updates(&mut self) -> Vec<(DetectedHarness, crate::model::UpdatePlan)> {
        let any_selected = self.rows.iter().any(|r| r.selected);
        let cursor = self.table.selected();
        let mut planned = Vec::new();
        for (idx, row) in self.rows.iter_mut().enumerate() {
            let chosen = if any_selected {
                row.selected
            } else {
                Some(idx) == cursor
            };
            if !chosen {
                continue;
            }
            row.selected = false;
            row.log.clear();
            match plan_or_resolve(row.harness.clone(), false) {
                Ok(plan) => {
                    row.status = Status::Queued;
                    planned.push(plan);
                }
                Err(outcome) => {
                    let message = outcome.message.unwrap_or_default();
                    row.push_log(&message);
                    row.status = Status::Finished(outcome.status, message);
                }
            }
        }
        self.log_scroll = 0;
        planned
    }

    fn on_progress(&mut self, progress: Progress) {
        match progress {
            Progress::Started { id, command } => {
                if let Some(row) = self.row_mut(&id) {
                    row.status = Status::Running;
                    row.push_log(&format!("$ {command}"));
                }
            }
            Progress::Line { id, line } => {
                let viewed = self.current().is_some_and(|r| r.harness.spec.id == id);
                if let Some(row) = self.row_mut(&id) {
                    row.push_log(&line);
                }
                // Keep the same lines in view while the user reads older output.
                if viewed && self.log_scroll > 0 {
                    self.scroll_log(1);
                }
            }
            Progress::Finished(outcome) => {
                if let Some(row) = self.row_mut(&outcome.harness_id) {
                    let message = outcome.message.unwrap_or_default();
                    row.push_log(&message);
                    if outcome.new_version.is_some() {
                        row.harness.version = outcome.new_version;
                        row.harness.version_error = None;
                    }
                    row.status = Status::Finished(outcome.status, message);
                }
            }
        }
    }

    fn status_cell(&self, row: &Row) -> Span<'static> {
        let spinner = SPINNER[self.tick % SPINNER.len()];
        match &row.status {
            Status::Queued => "queued".dim(),
            Status::Running => format!("{spinner} updating").cyan(),
            Status::Finished(UpdateStatus::Failed, message) => format!("✗ {message}").red(),
            Status::Finished(UpdateStatus::Updated, message) => format!("✓ {message}").green(),
            Status::Finished(_, message) => format!("· {message}").dim(),
            Status::Idle => {
                if let Some(err) = &row.harness.version_error {
                    return format!("✗ {err}").red();
                }
                match &row.harness.spec.pin {
                    Some(pin) if row.is_outdated() => format!("not at pin {pin}").yellow(),
                    Some(_) => "pinned".cyan(),
                    None if row.is_outdated() => "update available".yellow(),
                    None if !row.checked => format!("{spinner} checking").dim(),
                    None if row.latest.is_some() => "up to date".green(),
                    None => match &row.check_error {
                        Some(err) => err.clone().red(),
                        None => "checked on update".dim(),
                    },
                }
            }
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let table_height = (self.rows.len() as u16 + 3)
            .min(frame.area().height * 3 / 5)
            .max(5);
        let [list, log, footer] = Layout::vertical([
            Constraint::Length(table_height),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        let rows: Vec<TableRow> = self
            .rows
            .iter()
            .map(|row| {
                let mut name = vec![Span::raw(row.harness.spec.name.clone())];
                if row.harness.spec.disabled {
                    name.push(" excluded".dim());
                }
                TableRow::new([
                    Cell::from(if row.selected { "[x]" } else { "[ ]" }),
                    Cell::from(Line::from(name)),
                    Cell::from(row.harness.version.clone().unwrap_or_else(|| "-".into())),
                    Cell::from(row.latest.clone().unwrap_or_else(|| "-".into())),
                    Cell::from(row.harness.primary.method.as_str().magenta()),
                    Cell::from(self.status_cell(row)),
                ])
            })
            .collect();
        let outdated = self.rows.iter().filter(|r| r.is_outdated()).count();
        let title = if self.detecting {
            format!(
                " agents · {} detecting ",
                SPINNER[self.tick % SPINNER.len()]
            )
        } else {
            format!(
                " agents · {} installed · {outdated} outdated ",
                self.rows.len()
            )
        };
        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Length(24),
                Constraint::Length(16),
                Constraint::Length(16),
                Constraint::Length(10),
                Constraint::Min(16),
            ],
        )
        .header(
            TableRow::new(["", "NAME", "INSTALLED", "LATEST", "METHOD", "STATUS"])
                .style(Style::new().add_modifier(Modifier::DIM | Modifier::BOLD)),
        )
        .row_highlight_style(
            Style::new()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .block(Block::bordered().title(title));
        frame.render_stateful_widget(table, list, &mut self.table);

        let (title, lines) = match self.current() {
            Some(row) => {
                let height = log.height.saturating_sub(2) as usize;
                let end = row.log.len().saturating_sub(self.log_scroll);
                let start = end.saturating_sub(height);
                let lines = if row.log.is_empty() {
                    vec![Line::from(
                        crate::ui::shorten_home(&row.harness.primary.path).dim(),
                    )]
                } else {
                    row.log[start..end]
                        .iter()
                        .map(|l| Line::raw(l.as_str()))
                        .collect()
                };
                (format!(" {} ", row.harness.spec.name), lines)
            }
            None if self.detecting => (" log ".to_string(), Vec::new()),
            None => (
                " log ".to_string(),
                vec![Line::raw(
                    "No harnesses found on PATH. Install one with `agents install <name>`.",
                )],
            ),
        };
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(title)),
            log,
        );

        let help = match &self.message {
            Some(message) => Line::from(message.clone().yellow()),
            None => Line::from(
                " ↑↓ move  space select  a all outdated  u update  r refresh  pgup/pgdn log  q quit"
                    .dim(),
            ),
        };
        frame.render_widget(help, footer);
    }
}

/// Await an optional background job; pends forever while there is none.
async fn poll<T>(job: &mut Option<LocalBoxFuture<'_, T>>) -> T {
    match job {
        Some(future) => {
            let output = future.await;
            *job = None;
            output
        }
        None => std::future::pending().await,
    }
}

/// Run the full-screen UI until the user quits. `on_event` sees the same events as the UI.
pub async fn run(options: TuiOptions, on_event: EventSink<'_>) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("`agents tui` needs an interactive terminal; use `agents update` in scripts");
    }
    let mut terminal = ratatui::try_init()?;
    let result = event_loop(&mut terminal, &options, on_event).await;
    ratatui::restore();
    result
}

async fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    options: &TuiOptions,
    on_event: EventSink<'_>,
) -> Result<()> {
    let run_options = RunOptions {
        concurrency: options.concurrency,
        timeout_secs: options.timeout_secs,
        dry_run: false,
        show_progress: false,
        stream_lines: false,
        update_plugins: false,
        verbose: false,
    };
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<Progress>();
    let detect = || -> LocalBoxFuture<'_, Vec<DetectedHarness>> {
        Box::pin(detect_harnesses(
            &options.specs,
            &options.path_entries,
            true,
        ))
    };

    let mut app = App {
        detecting: true,
        ..App::default()
    };
    // These live in this future, so quitting drops them and kills whatever they were running.
    let mut detecting = Some(detect());
    let mut checking: Option<LocalBoxFuture<'_, Vec<CheckResult>>> = None;
    let mut updating: Option<LocalBoxFuture<'_, Vec<UpdateOutcome>>> = None;

    let mut keys = EventStream::new();
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        terminal.draw(|frame| app.draw(frame))?;

        tokio::select! {
            event = keys.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                    match app.on_key(key) {
                        Action::None => {}
                        Action::Quit => return Ok(()),
                        Action::Refresh => {
                            app.detecting = true;
                            detecting = Some(detect());
                        }
                        Action::Update => {
                            let planned = app.take_updates();
                            if !planned.is_empty() {
                                app.updating = true;
                                let tx = progress_tx.clone();
                                updating = Some(Box::pin(async move {
                                    let forward = move |event: RunEvent<'_>| {
                                        on_event(event);
                                        let _ = tx.send(event.into());
                                    };
                                    execute_updates(planned, run_options, &forward).await
                                }));
                            }
                        }
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.into()),
                None => return Ok(()),
            },
            detected = poll(&mut detecting) => {
                app.set_detected(detected.clone());
                app.checking = true;
                checking = Some(Box::pin(async move { check_harnesses(&detected).await }));
            }
            results = poll(&mut checking) => app.set_checked(results),
            _ = poll(&mut updating) => {
                app.updating = false;
                app.quit_armed = false;
                app.message = None;
            }
            Some(progress) = progress_rx.recv() => app.on_progress(progress),
            _ = ticker.tick(), if app.busy() => app.tick = app.tick.wrapping_add(1),
        }
        // Chatty installers would otherwise force one redraw per output line.
        while let Ok(progress) = progress_rx.try_recv() {
            app.on_progress(progress);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DetectedBinary, InstallMethod};
    use crate::registry::load_builtin_registry;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn harness(id: &str, version: &str) -> DetectedHarness {
        let spec = load_builtin_registry()
            .unwrap()
            .into_iter()
            .find(|h| h.id == id)
            .unwrap();
        DetectedHarness {
            primary: DetectedBinary {
                binary_name: id.into(),
                path: PathBuf::from(format!("/bin/{id}")),
                resolved_path: PathBuf::from(format!("/bin/{id}")),
                method: InstallMethod::Npm,
                detected_package: None,
                broken_symlink: false,
            },
            spec,
            shadowed: vec![],
            version: Some(version.into()),
            version_error: None,
        }
    }

    fn app_with(versions: &[(&str, &str, &str)]) -> App {
        let mut app = App::default();
        app.set_detected(versions.iter().map(|(id, v, _)| harness(id, v)).collect());
        for (id, _, latest) in versions {
            let row = app.row_mut(id).unwrap();
            row.latest = Some(latest.to_string());
            row.checked = true;
        }
        app
    }

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn planned_ids(app: &mut App) -> Vec<String> {
        app.take_updates()
            .into_iter()
            .map(|(_, plan)| plan.harness_id)
            .collect()
    }

    #[test]
    fn select_all_picks_only_what_a_plain_update_would_change() {
        let mut app = app_with(&[
            ("codex", "1.0.0", "1.1.0"),
            ("gemini", "2.0.0", "2.0.0"),
            ("qwen", "1.0.0", "1.1.0"),
            ("cline", "1.0.0", "1.1.0"),
        ]);
        app.row_mut("qwen").unwrap().harness.spec.disabled = true;
        app.row_mut("cline").unwrap().harness.spec.pin = Some("1.0.0".into());

        assert_eq!(press(&mut app, KeyCode::Char('a')), Action::None);
        assert_eq!(press(&mut app, KeyCode::Char('u')), Action::Update);
        assert_eq!(planned_ids(&mut app), ["codex"]);
    }

    #[test]
    fn update_without_selection_uses_the_cursor_row() {
        let mut app = app_with(&[("codex", "1.0.0", "1.1.0"), ("gemini", "2.0.0", "2.0.0")]);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(planned_ids(&mut app), ["gemini"]);
    }

    #[test]
    fn quitting_mid_update_needs_a_second_press() {
        let mut app = app_with(&[("codex", "1.0.0", "1.1.0")]);
        app.updating = true;
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
        // Any other key disarms it again.
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::None);
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Quit);
    }

    #[test]
    fn draws_at_tiny_sizes_and_with_no_harnesses() {
        for (width, height) in [(1, 1), (20, 4), (120, 40)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| App::default().draw(f)).unwrap();
            let mut app = app_with(&[("codex", "1.0.0", "1.1.0")]);
            app.log_scroll = 50;
            terminal.draw(|f| app.draw(f)).unwrap();
        }
    }
}
