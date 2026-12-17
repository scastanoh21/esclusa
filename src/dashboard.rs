//! Read-only terminal dashboard for one pinned Puffkip host.

use std::{
    collections::VecDeque,
    ffi::OsStr,
    io::{self, IsTerminal},
    time::{Duration, Instant},
};

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Terminal,
    backend::{CrosstermBackend, TestBackend},
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};

use crate::{
    mascot::{self, Mood},
    policy::{Decision, Outcome, Reason},
    protocol::{Job, Phase, Reply, Request, Response},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const MIB: u64 = 1024 * 1024;
const DETAIL_STEP: i32 = 3;
const HISTORY_LIMIT: usize = 32;

/// Soft RGB palette: mint health, cyan signal, amber attention, slate borders
/// and a petrol-blue selection wash. NO_COLOR collapses all of these to plain
/// styles while keeping bold/reverse emphasis readable.
const MINT: Color = Color::Rgb(105, 223, 179);
const CYAN: Color = Color::Rgb(100, 206, 231);
const AMBER: Color = Color::Rgb(244, 188, 107);
const SLATE: Color = Color::Rgb(92, 118, 148);
const SLATE_DIM: Color = Color::Rgb(58, 78, 104);
const PETROL: Color = Color::Rgb(16, 54, 72);
const INK: Color = Color::Rgb(228, 238, 246);
const MUTED_INK: Color = Color::Rgb(128, 150, 172);

const SPARK_BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const SIGNATURE: [char; 4] = ['▂', '▄', '▆', '█'];
const GIB: u64 = 1024 * MIB;

const DEMO_HOST: &str = "a17c9e42d1b84f06a17c9e42d1b84f06";
const DEMO_INTEGRATIONS: &[&str] = &[
    "Shell adapters · installed (synthetic)",
    "MCP server · configured (synthetic)",
    "Agent skill · installed (synthetic)",
    "User service · not installed (synthetic)",
];
const DEMO_SCENES: usize = 6;
const DEMO_SNAPSHOT_SCENE: usize = 2;
const DEMO_BASE_SAMPLES: usize = 12;
const DEMO_SAMPLES: [(u64, bool); 17] = [
    (6840, true),
    (6612, true),
    (6730, true),
    (7020, true),
    (7480, false),
    (7880, false),
    (8110, false),
    (8240, false),
    (8300, false),
    (8342, false),
    (8370, false),
    (8394, false),
    (8260, true),
    (7980, true),
    (8394, false),
    (8500, false),
    (8620, false),
];

/// Run the interactive read-only dashboard against the caller's query function.
pub fn run(mut query: impl FnMut(Request) -> io::Result<Response>) -> io::Result<()> {
    if !terminal_attached(io::stdin().is_terminal(), io::stdout().is_terminal()) {
        return Err(io::Error::other(
            "dashboard requires an interactive terminal",
        ));
    }
    let mut app = App::new(Theme::from_env());
    let mut source = QuerySource { query: &mut query };
    interactive_loop(&mut app, &mut source)
}

/// Run an interactive demo driven by a deterministic synthetic sequence.
pub fn demo() -> io::Result<()> {
    if !terminal_attached(io::stdin().is_terminal(), io::stdout().is_terminal()) {
        return Err(io::Error::other(
            "dashboard requires an interactive terminal",
        ));
    }
    let mut app = App::new(Theme::from_env());
    app.demo = true;
    let mut source = DemoSource::new();
    interactive_loop(&mut app, &mut source)
}

/// Render the deterministic demo to plain text with an in-memory terminal.
pub fn snapshot(width: u16, height: u16) -> io::Result<String> {
    if width == 0 || height == 0 {
        return Ok(String::new());
    }
    let mut app = App::new(Theme::plain());
    app.demo = true;
    let mut source = DemoSource::new();
    source.load(DEMO_SNAPSHOT_SCENE, &mut app)?;
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| render(frame, &mut app))?;
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut line = String::new();
        for x in 0..width {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    Ok(out)
}

fn terminal_attached(stdin: bool, stdout: bool) -> bool {
    stdin && stdout
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, cursor::Show);
    }
}

trait Source {
    fn refresh(&mut self, app: &mut App) -> io::Result<()>;
    fn refresh_why(&mut self, app: &mut App) -> io::Result<()>;
    fn interval(&self) -> Duration {
        REFRESH_INTERVAL
    }
}

struct QuerySource<'a, F> {
    query: &'a mut F,
}

impl<F: FnMut(Request) -> io::Result<Response>> Source for QuerySource<'_, F> {
    fn refresh(&mut self, app: &mut App) -> io::Result<()> {
        refresh(app, &mut *self.query)
    }

    fn refresh_why(&mut self, app: &mut App) -> io::Result<()> {
        refresh_why(app, &mut *self.query)
    }
}

fn interactive_loop(app: &mut App, source: &mut impl Source) -> io::Result<()> {
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    let start = Instant::now();
    let mut next_refresh = start;
    loop {
        if Instant::now() >= next_refresh {
            source.refresh(app)?;
            next_refresh = Instant::now() + source.interval();
        }
        app.tick = (start.elapsed().as_millis() / 500) as u64;
        terminal.draw(|frame| render(frame, app))?;
        if app.quit {
            break;
        }
        let timeout = next_refresh.saturating_duration_since(Instant::now());
        if event::poll(timeout.min(Duration::from_millis(500)))? {
            match event::read()? {
                Event::Key(key) if is_action_key(&key) => match handle_key(app, key) {
                    KeyOutcome::Quit => break,
                    KeyOutcome::SelectionChanged => source.refresh_why(app)?,
                    KeyOutcome::Unchanged => {}
                },
                _ => {}
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct Theme {
    color: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self { color: true }
    }
}

impl Theme {
    fn from_env() -> Self {
        Self {
            color: color_enabled(std::env::var_os("NO_COLOR").as_deref()),
        }
    }

    fn plain() -> Self {
        Self { color: false }
    }

    fn fg(&self, color: Color) -> Style {
        if self.color {
            Style::default().fg(color)
        } else {
            Style::default()
        }
    }

    fn muted(&self) -> Style {
        self.fg(MUTED_INK)
    }

    fn muted_bold(&self) -> Style {
        self.muted().add_modifier(Modifier::BOLD)
    }

    fn text(&self) -> Style {
        self.fg(INK)
    }

    fn text_bold(&self) -> Style {
        self.text().add_modifier(Modifier::BOLD)
    }

    fn cyan(&self) -> Style {
        self.fg(CYAN)
    }

    fn cyan_bold(&self) -> Style {
        self.cyan().add_modifier(Modifier::BOLD)
    }

    fn mint(&self) -> Style {
        self.fg(MINT)
    }

    fn mint_bold(&self) -> Style {
        self.mint().add_modifier(Modifier::BOLD)
    }

    fn amber(&self) -> Style {
        self.fg(AMBER)
    }

    fn amber_bold(&self) -> Style {
        self.amber().add_modifier(Modifier::BOLD)
    }

    fn slate(&self) -> Style {
        self.fg(SLATE)
    }

    fn slate_dim(&self) -> Style {
        self.fg(SLATE_DIM)
    }

    fn border(&self) -> Style {
        self.fg(SLATE)
    }

    fn selected(&self) -> Style {
        if self.color {
            Style::default()
                .fg(INK)
                .bg(PETROL)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        }
    }
}

fn color_enabled(no_color: Option<&OsStr>) -> bool {
    no_color.is_none_or(|value| value.is_empty())
}

#[derive(Clone, Debug)]
struct StatusView {
    draining: bool,
    total: usize,
    jobs: Vec<Job>,
}

#[derive(Clone, Debug)]
struct DoctorView {
    degraded: bool,
    diagnostics: Vec<String>,
    available: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Metrics {
    available: Option<u64>,
    total_bytes: Option<u64>,
    protected_mib: Option<u64>,
    pressure_closed: Option<bool>,
    sample_age: Option<u64>,
    head_memory_blocked: bool,
}

impl Metrics {
    fn from_diagnostics(available: Option<u64>, diagnostics: &[String]) -> Self {
        let mut metrics = Self {
            available,
            ..Self::default()
        };
        for diagnostic in diagnostics {
            if diagnostic == "head_memory_blocked=true" {
                metrics.head_memory_blocked = true;
            } else if let Some(value) = diagnostic
                .strip_prefix("total_bytes=")
                .and_then(|value| value.parse::<u64>().ok())
            {
                metrics.total_bytes = Some(value);
            } else if let Some(value) = diagnostic
                .strip_prefix("protected=")
                .and_then(|value| value.strip_suffix(" MiB"))
                .and_then(|value| value.trim().parse::<u64>().ok())
            {
                metrics.protected_mib = Some(value);
            } else if let Some(value) = diagnostic.strip_prefix("pressure=") {
                if value == "closed" {
                    metrics.pressure_closed = Some(true);
                } else if value == "open" {
                    metrics.pressure_closed = Some(false);
                }
            } else if let Some(value) = diagnostic
                .strip_prefix("sample_age=")
                .and_then(|value| value.strip_suffix(" ms"))
                .and_then(|value| value.parse::<u64>().ok())
            {
                metrics.sample_age = Some(value);
            }
        }
        metrics
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SamplePoint {
    available: Option<u64>,
    pressure_closed: Option<bool>,
}

#[derive(Clone, Debug)]
struct WhyView {
    id: String,
    job: Job,
    decision: Option<Decision>,
}

struct App {
    tick: u64,
    theme: Theme,
    demo: bool,
    pinned_host: Option<String>,
    status: Option<StatusView>,
    doctor: Option<DoctorView>,
    metrics: Metrics,
    history: VecDeque<SamplePoint>,
    selected: Option<usize>,
    why: Option<WhyView>,
    why_error: Option<String>,
    list_scroll: usize,
    active_scroll: usize,
    queue_scroll: usize,
    history_scroll: usize,
    detail_scroll: u16,
    detail_max_scroll: u16,
    help: bool,
    help_scroll: u16,
    help_max_scroll: u16,
    diagnostics: bool,
    diagnostics_scroll: u16,
    diagnostics_max_scroll: u16,
    integrations: bool,
    integrations_lines: Vec<String>,
    integrations_error: bool,
    integrations_scroll: u16,
    integrations_max_scroll: u16,
    quit: bool,
}

impl App {
    fn new(theme: Theme) -> Self {
        Self {
            theme,
            tick: 0,
            demo: false,
            pinned_host: None,
            status: None,
            doctor: None,
            metrics: Metrics::default(),
            history: VecDeque::new(),
            selected: None,
            why: None,
            why_error: None,
            list_scroll: 0,
            active_scroll: 0,
            queue_scroll: 0,
            history_scroll: 0,
            detail_scroll: 0,
            detail_max_scroll: 0,
            help: false,
            help_scroll: 0,
            help_max_scroll: 0,
            diagnostics: false,
            diagnostics_scroll: 0,
            diagnostics_max_scroll: 0,
            integrations: false,
            integrations_lines: Vec::new(),
            integrations_error: false,
            integrations_scroll: 0,
            integrations_max_scroll: 0,
            quit: false,
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new(Theme::default())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyOutcome {
    Unchanged,
    SelectionChanged,
    Quit,
}

fn is_action_key(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

fn handle_key(app: &mut App, key: KeyEvent) -> KeyOutcome {
    handle_key_with_coverage(app, key, crate::integrations::coverage)
}

fn handle_key_with_coverage(
    app: &mut App,
    key: KeyEvent,
    coverage: impl FnOnce() -> io::Result<Vec<String>>,
) -> KeyOutcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => {
            app.quit = true;
            KeyOutcome::Quit
        }
        KeyCode::Char('c') if ctrl => {
            app.quit = true;
            KeyOutcome::Quit
        }
        KeyCode::Char('?') | KeyCode::Char('h') if !ctrl => {
            app.help = !app.help;
            if app.help {
                app.help_scroll = 0;
            }
            KeyOutcome::Unchanged
        }
        KeyCode::Char('d') | KeyCode::Char('D') if !ctrl => {
            app.diagnostics = !app.diagnostics;
            if app.diagnostics {
                app.diagnostics_scroll = 0;
            }
            KeyOutcome::Unchanged
        }
        KeyCode::Char('i') | KeyCode::Char('I') if !ctrl => {
            toggle_integrations(app, coverage);
            KeyOutcome::Unchanged
        }
        KeyCode::Up | KeyCode::Char('k') if !ctrl => move_selection(app, -1),
        KeyCode::Down | KeyCode::Char('j') if !ctrl => move_selection(app, 1),
        KeyCode::Home | KeyCode::Char('g') if !ctrl => move_selection_to(app, 0),
        KeyCode::End | KeyCode::Char('G') if !ctrl => move_selection_to_last(app),
        KeyCode::PageUp => {
            scroll_details(app, -DETAIL_STEP);
            KeyOutcome::Unchanged
        }
        KeyCode::PageDown => {
            scroll_details(app, DETAIL_STEP);
            KeyOutcome::Unchanged
        }
        _ => KeyOutcome::Unchanged,
    }
}

fn toggle_integrations(app: &mut App, coverage: impl FnOnce() -> io::Result<Vec<String>>) {
    if app.integrations {
        app.integrations = false;
        return;
    }
    app.help = false;
    app.diagnostics = false;
    app.integrations_scroll = 0;
    app.integrations_max_scroll = 0;
    app.integrations_error = false;
    if app.demo {
        app.integrations_lines = DEMO_INTEGRATIONS
            .iter()
            .map(|&line| line.to_owned())
            .collect();
    } else {
        match coverage() {
            Ok(lines) => app.integrations_lines = lines,
            Err(_) => {
                app.integrations_lines.clear();
                app.integrations_error = true;
            }
        }
    }
    app.integrations = true;
}

fn move_selection(app: &mut App, delta: i32) -> KeyOutcome {
    let Some(count) = app.status.as_ref().map(|status| status.jobs.len()) else {
        return KeyOutcome::Unchanged;
    };
    if count == 0 {
        return KeyOutcome::Unchanged;
    }
    let current = app.selected.unwrap_or(0).min(count - 1) as i32;
    let next = (current + delta).clamp(0, count as i32 - 1) as usize;
    select_index(app, next)
}

fn move_selection_to(app: &mut App, index: usize) -> KeyOutcome {
    let Some(count) = app.status.as_ref().map(|status| status.jobs.len()) else {
        return KeyOutcome::Unchanged;
    };
    if count == 0 {
        return KeyOutcome::Unchanged;
    }
    select_index(app, index.min(count - 1))
}

fn move_selection_to_last(app: &mut App) -> KeyOutcome {
    let Some(count) = app.status.as_ref().map(|status| status.jobs.len()) else {
        return KeyOutcome::Unchanged;
    };
    if count == 0 {
        return KeyOutcome::Unchanged;
    }
    select_index(app, count - 1)
}

fn select_index(app: &mut App, next: usize) -> KeyOutcome {
    if app.selected == Some(next) {
        return KeyOutcome::Unchanged;
    }
    app.selected = Some(next);
    app.detail_scroll = 0;
    app.why = None;
    app.why_error = None;
    KeyOutcome::SelectionChanged
}

fn scroll_details(app: &mut App, delta: i32) {
    if app.help {
        let requested = (i32::from(app.help_scroll) + delta).max(0);
        app.help_scroll = requested.min(i32::from(app.help_max_scroll)) as u16;
        return;
    }
    if app.diagnostics {
        let requested = (i32::from(app.diagnostics_scroll) + delta).max(0);
        app.diagnostics_scroll = requested.min(i32::from(app.diagnostics_max_scroll)) as u16;
        return;
    }
    if app.integrations {
        let requested = (i32::from(app.integrations_scroll) + delta).max(0);
        app.integrations_scroll = requested.min(i32::from(app.integrations_max_scroll)) as u16;
        return;
    }
    let requested = (i32::from(app.detail_scroll) + delta).max(0);
    app.detail_scroll = requested.min(i32::from(app.detail_max_scroll)) as u16;
}

fn selected_job_id(app: &App) -> Option<String> {
    app.selected
        .and_then(|index| app.status.as_ref()?.jobs.get(index))
        .map(|job| job.id.clone())
}

fn refresh(
    app: &mut App,
    query: &mut impl FnMut(Request) -> io::Result<Response>,
) -> io::Result<()> {
    let Response {
        host,
        result: status_result,
    } = query(Request::Status)?;
    if let Some(expected) = &app.pinned_host {
        check_same_host(expected, &host)?;
    }
    let expected_host = app.pinned_host.clone().unwrap_or_else(|| host.clone());
    let (draining, jobs, total) = match status_result {
        Reply::Status {
            draining,
            jobs,
            total,
        } => (draining, jobs, total),
        Reply::Error(message) => return Err(io::Error::other(format!("status: {message}"))),
        _ => return Err(invalid_reply("unexpected status reply")),
    };

    let Response {
        host: doctor_host,
        result: doctor_result,
    } = query(Request::Doctor)?;
    check_same_host(&expected_host, &doctor_host)?;
    let (degraded, diagnostics, available) = match doctor_result {
        Reply::Doctor {
            degraded,
            diagnostics,
            available,
        } => (degraded, diagnostics, available),
        Reply::Error(message) => return Err(io::Error::other(format!("doctor: {message}"))),
        _ => return Err(invalid_reply("unexpected doctor reply")),
    };

    let previous_id = selected_job_id(app);
    let selected = previous_id
        .and_then(|id| jobs.iter().position(|job| job.id == id))
        .or_else(|| (!jobs.is_empty()).then_some(0));
    let (why, why_error) = match selected.and_then(|index| jobs.get(index)) {
        Some(job) => fetch_why(&job.id, &expected_host, query)?,
        None => (None, None),
    };
    let metrics = Metrics::from_diagnostics(available, &diagnostics);

    if app.pinned_host.is_none() {
        app.pinned_host = Some(expected_host);
    }
    if app.selected != selected {
        app.detail_scroll = 0;
    }
    app.status = Some(StatusView {
        draining,
        total,
        jobs,
    });
    app.doctor = Some(DoctorView {
        degraded,
        diagnostics,
        available,
    });
    app.metrics = metrics;
    record_sample(app, metrics);
    app.selected = selected;
    app.why = why;
    app.why_error = why_error;
    Ok(())
}

fn record_sample(app: &mut App, metrics: Metrics) {
    if metrics.available.is_none() && metrics.pressure_closed.is_none() {
        return;
    }
    if app.history.len() >= HISTORY_LIMIT {
        app.history.pop_front();
    }
    app.history.push_back(SamplePoint {
        available: metrics.available,
        pressure_closed: metrics.pressure_closed,
    });
}

fn refresh_why(
    app: &mut App,
    query: &mut impl FnMut(Request) -> io::Result<Response>,
) -> io::Result<()> {
    let Some(expected_host) = app.pinned_host.clone() else {
        return Ok(());
    };
    let Some(id) = selected_job_id(app) else {
        app.why = None;
        app.why_error = None;
        return Ok(());
    };
    let (why, why_error) = fetch_why(&id, &expected_host, query)?;
    app.why = why;
    app.why_error = why_error;
    Ok(())
}

fn fetch_why(
    id: &str,
    expected_host: &str,
    query: &mut impl FnMut(Request) -> io::Result<Response>,
) -> io::Result<(Option<WhyView>, Option<String>)> {
    let response = query(Request::Why { id: id.to_owned() })?;
    check_same_host(expected_host, &response.host)?;
    match response.result {
        Reply::Job { job, decision } => {
            if job.id != id {
                return Err(invalid_reply("why reply did not match selected job"));
            }
            Ok((
                Some(WhyView {
                    id: id.to_owned(),
                    job,
                    decision,
                }),
                None,
            ))
        }
        Reply::Error(message) => Ok((None, Some(message))),
        _ => Err(invalid_reply("unexpected why reply")),
    }
}

fn check_same_host(expected: &str, observed: &str) -> io::Result<()> {
    if expected == observed {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("host mismatch: expected {expected}, received {observed}"),
    ))
}

fn invalid_reply(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn make_job(id: &str, ticket: u64, mib: u64, phase: Phase) -> Job {
    Job {
        id: id.to_owned(),
        ticket,
        bytes: mib * MIB,
        phase,
    }
}

#[derive(Clone)]
struct DemoFrame {
    host: String,
    draining: bool,
    degraded: bool,
    available_bytes: u64,
    total_mib: u64,
    protected_mib: u64,
    pressure_closed: bool,
    sample_age: u64,
    jobs: Vec<Job>,
    total: usize,
    decisions: Vec<(String, Option<Decision>)>,
    prefer_id: &'static str,
    diagnostics: Vec<String>,
    history: Vec<SamplePoint>,
}

fn demo_frame(scene: usize) -> DemoFrame {
    let scene = scene % DEMO_SCENES;
    let prefix = (DEMO_BASE_SAMPLES + scene).min(DEMO_SAMPLES.len());
    let (available_mib, pressure_closed) = DEMO_SAMPLES[prefix - 1];
    let total_mib = 11671;
    let protected_mib = 2048;
    let sample_ms = 120 + scene as u64 * 20;
    let history = DEMO_SAMPLES[..prefix]
        .iter()
        .map(|&(mib, closed)| SamplePoint {
            available: Some(mib * MIB),
            pressure_closed: Some(closed),
        })
        .collect();
    let jobs = match scene {
        5 => vec![],
        4 => vec![make_job("typecheck", 2, 5120, Phase::Running)],
        0 | 1 => vec![
            make_job("build-web", 1, 6144, Phase::Running),
            make_job("typecheck", 2, 5120, Phase::Queued),
            make_job("vitest", 3, 768, Phase::Queued),
            make_job("package", 0, 256, Phase::Finished(0)),
        ],
        2 => vec![
            make_job("build-web", 1, 6144, Phase::Running),
            make_job("typecheck", 2, 5120, Phase::Queued),
            make_job("vitest", 3, 768, Phase::Queued),
            make_job("docker-compose", 4, 2048, Phase::Uncertain),
            make_job("package", 0, 256, Phase::Finished(0)),
        ],
        _ => vec![
            make_job("typecheck", 2, 5120, Phase::Running),
            make_job("vitest", 3, 768, Phase::Queued),
            make_job("docker-compose", 4, 2048, Phase::Queued),
            make_job("build-web", 1, 6144, Phase::Finished(0)),
            make_job("package", 0, 256, Phase::Finished(0)),
        ],
    };
    let decisions = match scene {
        4 | 5 => Vec::new(),
        0 | 1 => ["typecheck", "vitest"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| {
                let mut reasons = Vec::new();
                if pressure_closed {
                    reasons.push(Reason::Pressure);
                }
                if index != 0 {
                    reasons.push(Reason::BehindHead);
                }
                reasons.push(Reason::AtCapacity);
                (
                    id.to_owned(),
                    Some(Decision {
                        outcome: Outcome::Wait,
                        reasons,
                        pending_growth: 512 * MIB,
                        budget: (available_mib - protected_mib - 512) * MIB,
                    }),
                )
            })
            .collect(),
        2 => vec![
            (
                "typecheck".to_owned(),
                Some(Decision {
                    outcome: Outcome::Wait,
                    reasons: vec![Reason::Pressure, Reason::InsufficientMemory],
                    pending_growth: 512 * MIB,
                    budget: 2048 * MIB,
                }),
            ),
            (
                "vitest".to_owned(),
                Some(Decision {
                    outcome: Outcome::Wait,
                    reasons: vec![Reason::Pressure, Reason::BehindHead],
                    pending_growth: 0,
                    budget: 2048 * MIB,
                }),
            ),
        ],
        _ => vec![
            (
                "vitest".to_owned(),
                Some(Decision {
                    outcome: Outcome::Wait,
                    reasons: vec![Reason::InsufficientMemory],
                    pending_growth: 512 * MIB,
                    budget: 512 * MIB,
                }),
            ),
            (
                "docker-compose".to_owned(),
                Some(Decision {
                    outcome: Outcome::Wait,
                    reasons: vec![Reason::BehindHead, Reason::InsufficientMemory],
                    pending_growth: 512 * MIB,
                    budget: 512 * MIB,
                }),
            ),
        ],
    };
    let prefer_id = match scene {
        3 => "vitest",
        _ => "typecheck",
    };
    let mut diagnostics = Vec::new();
    if scene == 2 {
        diagnostics.push("sample_stale".to_owned());
    }
    diagnostics.push(format!("total_bytes={}", total_mib * MIB));
    diagnostics.push(format!("protected={protected_mib} MiB"));
    diagnostics.push(format!(
        "pressure={}",
        if pressure_closed { "closed" } else { "open" }
    ));
    diagnostics.push(format!("sample_ms={sample_ms}"));
    diagnostics.push("sample_age=12 ms".into());
    DemoFrame {
        host: DEMO_HOST.to_owned(),
        draining: scene == 4,
        degraded: scene == 2,
        available_bytes: available_mib * MIB,
        total_mib,
        protected_mib,
        pressure_closed,
        sample_age: 12,
        total: jobs.len(),
        jobs,
        decisions,
        prefer_id,
        diagnostics,
        history,
    }
}

fn why_from_jobs(
    jobs: &[Job],
    decisions: &[(String, Option<Decision>)],
    selected: Option<usize>,
) -> (Option<WhyView>, Option<String>) {
    let Some(index) = selected else {
        return (None, None);
    };
    let Some(listed) = jobs.get(index) else {
        return (None, None);
    };
    let decision = decisions
        .iter()
        .find(|pair| pair.0 == listed.id)
        .and_then(|pair| pair.1.clone());
    (
        Some(WhyView {
            id: listed.id.clone(),
            job: listed.clone(),
            decision,
        }),
        None,
    )
}

struct DemoSource {
    current_scene: usize,
    next_scene: usize,
    frame: Option<DemoFrame>,
}

impl DemoSource {
    fn new() -> Self {
        Self {
            current_scene: 0,
            next_scene: 0,
            frame: None,
        }
    }

    fn load(&mut self, scene: usize, app: &mut App) -> io::Result<()> {
        let frame = demo_frame(scene);
        let previous_id = selected_job_id(app);
        let selected = previous_id
            .and_then(|id| frame.jobs.iter().position(|job| job.id == id))
            .or_else(|| frame.jobs.iter().position(|job| job.id == frame.prefer_id))
            .or_else(|| (!frame.jobs.is_empty()).then_some(0));
        let (why, why_error) = why_from_jobs(&frame.jobs, &frame.decisions, selected);
        if let Some(pinned) = app.pinned_host.as_deref() {
            check_same_host(pinned, &frame.host)?;
        } else {
            app.pinned_host = Some(frame.host.clone());
        }
        if app.selected != selected {
            app.detail_scroll = 0;
        }
        let metrics = Metrics {
            available: Some(frame.available_bytes),
            total_bytes: Some(frame.total_mib * MIB),
            protected_mib: Some(frame.protected_mib),
            pressure_closed: Some(frame.pressure_closed),
            sample_age: Some(frame.sample_age),
            head_memory_blocked: matches!(scene, 2 | 3),
        };
        app.status = Some(StatusView {
            draining: frame.draining,
            total: frame.total,
            jobs: frame.jobs.clone(),
        });
        app.doctor = Some(DoctorView {
            degraded: frame.degraded,
            diagnostics: frame.diagnostics.clone(),
            available: Some(frame.available_bytes),
        });
        app.metrics = metrics;
        app.history.clear();
        for point in &frame.history {
            app.history.push_back(*point);
        }
        app.selected = selected;
        app.why = why;
        app.why_error = why_error;
        self.current_scene = scene % DEMO_SCENES;
        self.next_scene = (self.current_scene + 1) % DEMO_SCENES;
        self.frame = Some(frame);
        Ok(())
    }
}

impl Source for DemoSource {
    fn interval(&self) -> Duration {
        Duration::from_secs(3)
    }
    fn refresh(&mut self, app: &mut App) -> io::Result<()> {
        let scene = self.next_scene.min(DEMO_SCENES - 1);
        self.load(scene, app)
    }

    fn refresh_why(&mut self, app: &mut App) -> io::Result<()> {
        let Some(frame) = self.frame.as_ref() else {
            return Ok(());
        };
        let Some(id) = selected_job_id(app) else {
            app.why = None;
            app.why_error = None;
            return Ok(());
        };
        let Some(job) = frame.jobs.iter().find(|job| job.id == id).cloned() else {
            app.why = None;
            app.why_error = None;
            return Ok(());
        };
        let decision = frame
            .decisions
            .iter()
            .find(|pair| pair.0 == id)
            .and_then(|pair| pair.1.clone());
        app.why = Some(WhyView {
            id: job.id.clone(),
            job,
            decision,
        });
        app.why_error = None;
        Ok(())
    }
}

// This is an explanation of the last observed host state. Animation ticks
// neither poll the daemon nor advance the measurement history.
fn mood(app: &App) -> (Mood, &'static str) {
    let (draining, running, queued, uncertain, _) = summary(app);
    if draining {
        return (Mood::Drain, "Draining");
    }
    if uncertain > 0 {
        return (Mood::Alert, "Check jobs");
    }
    let pressure = app.metrics.pressure_closed;
    if pressure == Some(true) {
        return if queued > 0 && running == 0 {
            (Mood::Alert, "On hold")
        } else {
            (Mood::Puffy, "Pressure")
        };
    }
    if pressure.is_none() || app.metrics.available.is_none() {
        return (Mood::Alert, "No reading");
    }
    if app
        .history
        .iter()
        .rev()
        .nth(1)
        .is_some_and(|p| p.pressure_closed == Some(true))
    {
        return (Mood::Recovering, "Recovering");
    }
    if queued > 0 && (running == 0 || app.metrics.head_memory_blocked) {
        return (Mood::Alert, "Waiting");
    }
    if running > 0 {
        (Mood::Swimming, "Swimming")
    } else {
        (Mood::Idle, "Sleeping")
    }
}

fn render(frame: &mut ratatui::Frame<'_>, app: &mut App) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    if area.width < 36 || area.height < 8 {
        render_tiny(frame, app, area);
        return;
    }
    let fish = area.width >= 80 && area.height >= 20;
    let panel_width = if fish { area.width - 18 } else { area.width };
    let mut header_content = header_lines(app, panel_width);
    header_content[0] = header_brand_line(app, area.width);
    let footer_h = 1u16;
    let max_header = area.height.saturating_sub(footer_h + 2).max(1);
    let header_h = (header_content.len() as u16).min(max_header);
    let remaining_after_header = area.height.saturating_sub(header_h + footer_h);
    let show_vitals = area.width >= 56 && area.height >= 18 && remaining_after_header >= 12;
    let vitals_h = if show_vitals {
        5.min(remaining_after_header.saturating_sub(4))
    } else {
        0
    };
    let body_h = remaining_after_header.saturating_sub(vitals_h);
    let header_area = Rect::new(area.x, area.y, area.width, header_h);
    let vitals_area = Rect::new(area.x, area.y + header_h, panel_width, vitals_h);
    let body_area = Rect::new(area.x, area.y + header_h + vitals_h, area.width, body_h);
    let footer_area = Rect::new(
        area.x,
        area.y + header_h + vitals_h + body_h,
        area.width,
        footer_h,
    );
    if header_h > 0 {
        frame.render_widget(Paragraph::new(header_content), header_area);
    }
    if vitals_h > 0 {
        render_vitals(frame, app, vitals_area);
        if fish {
            let state = mood(app).0;
            let warning = state == Mood::Alert && app.metrics.pressure_closed == Some(true);
            let shape = if warning { Mood::Puffy } else { state };
            let sprite = mascot::sprite(shape, app.tick, app.theme.color);
            let fish_area = Rect::new(area.right() - 17, vitals_area.y - 1, 16, 6);
            frame.render_widget(Paragraph::new(sprite), fish_area);
            if warning {
                // Keep the pressure silhouette while signalling a blocked queue.
                let style = app.theme.fg(Color::Rgb(255, 129, 105));
                frame.render_widget(
                    Paragraph::new("█\n▀\n▀").style(style),
                    Rect::new(fish_area.right() - 1, fish_area.y, 1, 3),
                );
            }
        }
    }
    if body_h > 0 {
        render_body(frame, app, body_area);
    }
    let footer = Paragraph::new(footer_text(area.width, app.demo)).style(app.theme.muted());
    frame.render_widget(footer, footer_area);
}

fn render_body(frame: &mut ratatui::Frame<'_>, app: &mut App, body_area: Rect) {
    if app.help {
        render_help(frame, app, body_area);
        return;
    }
    if app.diagnostics {
        render_diagnostics(frame, app, body_area);
        return;
    }
    if app.integrations {
        render_integrations(frame, app, body_area);
        return;
    }
    if body_area.width >= 76 && body_area.height >= 8 {
        let left_w = ((u32::from(body_area.width) * 42) / 100) as u16;
        let left_w = left_w.clamp(40, body_area.width.saturating_sub(36));
        let gap = 1u16;
        let jobs_area = Rect::new(body_area.x, body_area.y, left_w, body_area.height);
        let details_area = Rect::new(
            body_area.x + left_w + gap,
            body_area.y,
            body_area.width.saturating_sub(left_w + gap),
            body_area.height,
        );
        render_job_cards(frame, app, jobs_area);
        if details_area.width > 0 {
            render_details(frame, app, details_area);
        }
    } else {
        let body_h = body_area.height;
        let jobs_h = if body_h >= 16 {
            ((u32::from(body_h) * 42) / 100) as u16
        } else if body_h >= 6 {
            ((body_h * 2) / 5).max(3)
        } else {
            body_h.div_ceil(2)
        };
        let jobs_h = if body_h <= 1 {
            body_h
        } else {
            jobs_h.clamp(1, body_h - 1)
        };
        let jobs_area = Rect::new(body_area.x, body_area.y, body_area.width, jobs_h);
        let details_area = Rect::new(
            body_area.x,
            body_area.y + jobs_h,
            body_area.width,
            body_h - jobs_h,
        );
        render_jobs_list(frame, app, jobs_area);
        if details_area.height > 0 {
            render_details(frame, app, details_area);
        }
    }
}

#[derive(Clone, Copy)]
enum RightKind {
    Full,
    Both,
    Minimal,
}

fn right_badges(theme: Theme, demo: bool, kind: RightKind) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    match kind {
        RightKind::Full => {
            spans.push(Span::styled("READ-ONLY".to_owned(), theme.cyan_bold()));
            if demo {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    "DEMO · synthetic".to_owned(),
                    theme.amber_bold(),
                ));
            }
        }
        RightKind::Both => {
            spans.push(Span::styled("READ-ONLY".to_owned(), theme.cyan_bold()));
            if demo {
                spans.push(Span::raw("  "));
                spans.push(Span::styled("DEMO".to_owned(), theme.amber_bold()));
            }
        }
        RightKind::Minimal => {
            if demo {
                spans.push(Span::styled("DEMO".to_owned(), theme.amber_bold()));
            } else {
                spans.push(Span::styled("READ-ONLY".to_owned(), theme.cyan_bold()));
            }
        }
    }
    spans
}

fn brand_spans(theme: Theme, tagline: bool) -> (Vec<Span<'static>>, usize) {
    let mut spans = vec![Span::raw(" ")];
    for (index, symbol) in SIGNATURE.iter().enumerate() {
        let style = match index {
            0 | 2 => theme.mint_bold(),
            _ => theme.cyan_bold(),
        };
        let text = symbol.to_string();
        spans.push(Span::styled(text, style));
    }
    spans.push(Span::raw("  "));
    let name = crate::brand::NAME.to_owned();
    spans.push(Span::styled(name, theme.text_bold()));
    if tagline {
        spans.push(Span::styled(" · ".to_owned(), theme.slate()));
        let text = "control room".to_owned();
        spans.push(Span::styled(text, theme.muted()));
    }
    let len = spans.iter().map(Span::width).sum();
    (spans, len)
}

fn try_brand_line(
    app: &App,
    width: usize,
    tagline: bool,
    kind: RightKind,
) -> Option<Line<'static>> {
    let theme = app.theme;
    let (mut spans, left_len) = brand_spans(theme, tagline);
    let badges = right_badges(theme, app.demo, kind);
    let right_len: usize = badges.iter().map(Span::width).sum();
    let separator = if right_len > 0 { 2 } else { 0 };
    if left_len + separator + right_len > width {
        return None;
    }
    if right_len > 0 {
        let pad = width.saturating_sub(left_len + right_len);
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        spans.extend(badges);
    }
    Some(Line::from(spans))
}

fn header_brand_line(app: &App, width: u16) -> Line<'static> {
    let width = usize::from(width);
    if let Some(line) = try_brand_line(app, width, true, RightKind::Full) {
        return line;
    }
    if let Some(line) = try_brand_line(app, width, true, RightKind::Both) {
        return line;
    }
    if let Some(line) = try_brand_line(app, width, true, RightKind::Minimal) {
        return line;
    }
    if let Some(line) = try_brand_line(app, width, false, RightKind::Minimal) {
        return line;
    }
    if let Some(line) = try_brand_line(app, width, false, RightKind::Full) {
        return line;
    }
    let (spans, _) = brand_spans(app.theme, false);
    Line::from(spans)
}

fn status_chip(
    theme: Theme,
    symbol: &'static str,
    style: Style,
    count: usize,
    word: &'static str,
) -> (Vec<Span<'static>>, usize) {
    let count_text = count.to_string();
    let width = 1 + 1 + count_text.chars().count() + 1 + word.chars().count();
    let spans = vec![
        Span::styled(format!("{symbol} "), style),
        Span::styled(count_text, theme.text_bold()),
        Span::raw(" "),
        Span::styled(word.to_owned(), theme.text()),
    ];
    (spans, width)
}

fn status_chips(
    theme: Theme,
    active: usize,
    queued: usize,
    uncertain: usize,
) -> Vec<(Vec<Span<'static>>, usize)> {
    vec![
        status_chip(theme, "●", theme.mint_bold(), active, "running"),
        status_chip(theme, "○", theme.cyan(), queued, "queued"),
        status_chip(theme, "◐", theme.amber_bold(), uncertain, "uncertain"),
    ]
}

fn host_mode_spans(theme: Theme, short: &str, draining: bool) -> (Vec<Span<'static>>, usize) {
    let (symbol, word, style) = if draining {
        ("▼", "draining", theme.amber_bold())
    } else {
        ("▲", "accepting", theme.mint_bold())
    };
    let spans = vec![
        Span::raw(" "),
        Span::styled("host ".to_owned(), theme.muted()),
        Span::styled(short.to_owned(), theme.mint_bold()),
        Span::raw("   "),
        Span::styled(format!("{symbol} {word}"), style),
    ];
    let len = 1 + 5 + short.chars().count() + 3 + 1 + 1 + word.chars().count();
    (spans, len)
}

fn header_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let theme = app.theme;
    let width_usize = usize::from(width);
    let mut lines = vec![header_brand_line(app, width)];
    let host = app.pinned_host.as_deref().unwrap_or("connecting");
    let short = short_host(host);
    let (draining, active, queued, uncertain, _total) = summary(app);
    if (62..76).contains(&width) {
        let mode = if draining {
            "▼ draining"
        } else {
            "▲ accepting"
        };
        let row = Line::from(vec![
            Span::styled(format!(" {short} "), theme.mint_bold()),
            Span::styled(
                mode,
                if draining {
                    theme.amber_bold()
                } else {
                    theme.mint()
                },
            ),
            Span::styled(format!("  ● {active} running"), theme.mint()),
            Span::styled(format!("  ○ {queued} queued"), theme.cyan()),
            Span::styled(format!("  ◐ {uncertain} uncertain"), theme.amber()),
        ]);
        if row.width() <= width_usize {
            lines.push(row);
            return lines;
        }
    }
    let (host_spans, host_len) = host_mode_spans(theme, &short, draining);
    let chips = status_chips(theme, active, queued, uncertain);
    let chips_len: usize =
        chips.iter().map(|(_, len)| *len).sum::<usize>() + 3 * chips.len().saturating_sub(1);
    if host_len + 3 + chips_len <= width_usize {
        let mut spans = host_spans;
        spans.push(Span::raw("   "));
        for (index, (chip_spans, _)) in chips.into_iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("   "));
            }
            spans.extend(chip_spans);
        }
        lines.push(Line::from(spans));
        return lines;
    }
    lines.push(Line::from(host_spans));
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_len = 0usize;
    let gap = "   ";
    for (chip_spans, chip_len) in chips {
        let needs_gap = usize::from(!current.is_empty()) * gap.chars().count();
        let leading = usize::from(current.is_empty());
        let needed = current_len + needs_gap + chip_len + leading;
        if !current.is_empty() && needed > width_usize {
            lines.push(Line::from(std::mem::take(&mut current)));
            current_len = 0;
        }
        if current.is_empty() {
            current.push(Span::raw(" "));
            current_len = 1;
        } else {
            current.push(Span::raw(gap));
            current_len += gap.chars().count();
        }
        current.extend(chip_spans);
        current_len += chip_len;
    }
    if !current.is_empty() {
        lines.push(Line::from(current));
    }
    lines
}

fn summary(app: &App) -> (bool, usize, usize, usize, usize) {
    match &app.status {
        Some(status) => {
            let active = status
                .jobs
                .iter()
                .filter(|job| matches!(job.phase, Phase::Running))
                .count();
            let queued = status
                .jobs
                .iter()
                .filter(|job| matches!(job.phase, Phase::Queued))
                .count();
            let uncertain = status
                .jobs
                .iter()
                .filter(|job| matches!(job.phase, Phase::Uncertain))
                .count();
            (status.draining, active, queued, uncertain, status.total)
        }
        None => (false, 0, 0, 0, 0),
    }
}

fn short_host(host: &str) -> String {
    const KEEP: usize = 8;
    if host.chars().count() > 12 {
        let mut short: String = host.chars().take(KEEP).collect();
        short.push('…');
        short
    } else {
        host.to_owned()
    }
}

fn format_gib(bytes: u64) -> String {
    let cents = (u128::from(bytes) * 100 + u128::from(GIB) / 2) / u128::from(GIB);
    let whole = cents / 100;
    let frac = cents % 100;
    format!("{whole}.{frac:02}")
}

fn inset_h(rect: Rect, pad: u16) -> Rect {
    if rect.width > pad.saturating_mul(2) {
        Rect::new(
            rect.x + pad,
            rect.y,
            rect.width - pad.saturating_mul(2),
            rect.height,
        )
    } else {
        rect
    }
}

fn render_vitals(frame: &mut ratatui::Frame<'_>, app: &App, area: Rect) {
    let theme = app.theme;
    let compact_title = area.width < 70;
    let mut title_spans = vec![Span::styled(" Vitals ".to_owned(), theme.cyan_bold())];
    if !compact_title {
        title_spans.push(Span::styled(
            "· memory & pressure history  ".to_owned(),
            theme.muted(),
        ));
    } else {
        title_spans.push(Span::raw(" "));
    }
    if let Some(doctor) = &app.doctor {
        if doctor.degraded {
            title_spans.push(Span::styled("Degraded ".to_owned(), theme.amber_bold()));
        } else {
            title_spans.push(Span::styled("Healthy ".to_owned(), theme.mint_bold()));
        }
    } else {
        title_spans.push(Span::styled("doctor connecting ".to_owned(), theme.muted()));
    }
    let (state, label) = mood(app);
    let accent = match state {
        Mood::Alert | Mood::Puffy | Mood::Drain => theme.amber_bold(),
        Mood::Idle | Mood::Recovering => theme.cyan_bold(),
        Mood::Swimming => theme.mint_bold(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border())
        .title(Line::from(title_spans))
        .title(Line::styled(format!(" {label} "), accent).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let content = inset_h(inner, 1);
    if content.width == 0 {
        return;
    }
    let width = usize::from(content.width);
    let memory_values: Vec<u64> = app
        .history
        .iter()
        .filter_map(|point| point.available)
        .collect();
    let pressure_values: Vec<bool> = app
        .history
        .iter()
        .filter_map(|point| point.pressure_closed)
        .collect();
    let mut lines = vec![memory_bar_line(theme, app.metrics, width)];
    if content.height >= 2 {
        lines.push(memory_history_line(theme, &memory_values, width));
    }
    if content.height >= 3 {
        lines.push(pressure_history_line(
            theme,
            &pressure_values,
            app.metrics.sample_age,
            width,
        ));
    }
    frame.render_widget(Paragraph::new(lines), content);
}

fn vital_label(theme: Theme, label: &str) -> Span<'static> {
    let padded = format!("{label:<9}");
    Span::styled(padded, theme.muted_bold())
}

fn memory_bar_fill(metrics: Metrics, bar_width: usize) -> usize {
    match (metrics.available, metrics.total_bytes) {
        (Some(available), Some(total)) if total > 0 => {
            ((u128::from(available) * bar_width as u128) / u128::from(total)) as usize
        }
        _ => 0,
    }
    .min(bar_width)
}

fn memory_bar_line(theme: Theme, metrics: Metrics, width: usize) -> Line<'static> {
    let bar_width = if width >= 96 {
        34
    } else if width >= 68 {
        22
    } else if width >= 62 {
        14
    } else {
        8
    };

    let text = match (metrics.available, metrics.total_bytes) {
        (Some(available), Some(total)) => {
            format!("{} / {} GiB", format_gib(available), format_gib(total))
        }
        (Some(available), None) => format!("{} GiB available", format_gib(available)),
        (None, Some(total)) => format!("unknown / {} GiB", format_gib(total)),
        (None, None) => "available unknown".to_owned(),
    };
    let margin = metrics
        .protected_mib
        .map(|mib| format!("  {} GiB margin", format_gib(mib.saturating_mul(MIB))))
        .unwrap_or_default();
    let bar_width = bar_width.min(width.saturating_sub(13 + text.len() + margin.len()));
    let filled = memory_bar_fill(metrics, bar_width);
    let mut spans = vec![vital_label(theme, "Memory"), Span::raw("  ")];
    if filled > 0 {
        spans.push(Span::styled("█".repeat(filled), theme.mint_bold()));
    }
    if bar_width > filled {
        spans.push(Span::styled(
            "░".repeat(bar_width - filled),
            theme.slate_dim(),
        ));
    }
    spans.push(Span::raw("  "));
    spans.push(Span::styled(text, theme.text_bold()));
    spans.push(Span::styled(margin, theme.muted()));
    Line::from(spans)
}

fn sample_count(count: usize) -> String {
    format!("{count} sample{}", if count == 1 { "" } else { "s" })
}

fn memory_history_line(theme: Theme, values: &[u64], width: usize) -> Line<'static> {
    let mut spans = vec![vital_label(theme, "History"), Span::raw("  ")];
    if values.is_empty() {
        spans.push(Span::styled("no samples yet".to_owned(), theme.muted()));
        return Line::from(spans);
    }
    let last = values[values.len() - 1];
    let min = values.iter().copied().min().unwrap_or(last);
    let max = values.iter().copied().max().unwrap_or(last);
    let full_summary = format!(
        "{}–{} GiB · {}",
        format_gib(min),
        format_gib(max),
        sample_count(values.len())
    );
    let compact_summary = format!("{} GiB · {}", format_gib(last), sample_count(values.len()));
    let label_with_gap = 9 + 2 + 2;
    let mut summary = full_summary;
    let mut capacity = width.saturating_sub(label_with_gap + summary.chars().count());
    if capacity < 4 {
        summary = compact_summary;
        capacity = width.saturating_sub(label_with_gap + summary.chars().count());
    }
    if capacity >= 4 {
        let shown = &values[values.len().saturating_sub(capacity)..];
        spans.push(Span::styled(sparkline_string(shown), theme.cyan_bold()));
        spans.push(Span::raw("  "));
        spans.push(Span::styled(summary, theme.text()));
    } else {
        spans.push(Span::styled(summary, theme.muted()));
    }
    Line::from(spans)
}

fn sparkline_string(values: &[u64]) -> String {
    let min = values.iter().copied().min().unwrap_or(0);
    let max = values.iter().copied().max().unwrap_or(0);
    let mut out = String::new();
    for &value in values {
        let level = if max == min {
            3
        } else {
            ((value.saturating_sub(min) as u128 * 7) / (max - min) as u128) as usize
        };
        out.push(SPARK_BLOCKS[level.min(SPARK_BLOCKS.len() - 1)]);
    }
    out
}

fn pressure_history_line(
    theme: Theme,
    values: &[bool],
    sample_age: Option<u64>,
    width: usize,
) -> Line<'static> {
    let mut spans = vec![vital_label(theme, "Pressure"), Span::raw("  ")];
    let closed_count = values.iter().filter(|&&closed| closed).count();
    let latest = values.last().copied();
    let base_summary = match latest {
        Some(closed) => format!(
            "{} · {closed_count} closed / {}",
            if closed { "closed" } else { "open" },
            sample_count(values.len())
        ),
        None => "no samples yet".to_owned(),
    };
    let base_summary = if width < 68 && latest.is_some() {
        format!(
            "{} · {closed_count}/{} held",
            if latest == Some(true) {
                "closed"
            } else {
                "open"
            },
            values.len()
        )
    } else {
        base_summary
    };
    let suffix = sample_age.map(|ms| format!(" · age {ms} ms"));
    let full_summary = match &suffix {
        Some(suffix) => format!("{base_summary}{suffix}"),
        None => base_summary.clone(),
    };
    let label_with_gap = 9 + 2 + 2;
    let full_capacity = width.saturating_sub(label_with_gap + full_summary.chars().count());
    let (summary, capacity) = if full_capacity >= 4 {
        (full_summary, full_capacity)
    } else {
        let compact = base_summary;
        let capacity = width.saturating_sub(label_with_gap + compact.chars().count());
        (compact, capacity)
    };
    if latest.is_some() && capacity >= 4 {
        let shown = &values[values.len().saturating_sub(capacity)..];
        for &closed in shown {
            if closed {
                spans.push(Span::styled("█".to_owned(), theme.amber_bold()));
            } else {
                spans.push(Span::styled("▂".to_owned(), theme.mint()));
            }
        }
        spans.push(Span::raw("  "));
        let style = if latest == Some(true) {
            theme.amber_bold()
        } else {
            theme.mint_bold()
        };
        spans.push(Span::styled(summary, style));
    } else {
        spans.push(Span::styled(summary, theme.muted()));
    }
    Line::from(spans)
}

fn footer_text(width: u16, demo: bool) -> String {
    let candidates: &[&str] = if demo {
        &[
            "DEMO · synthetic data · ↑↓ select · j/k move · PgUp/PgDn scroll · i integrations · d diagnostics · ? help · q quit · read-only",
            "DEMO · synthetic · ↑↓/PgUp/PgDn · i integrations · d diagnostics · ? help · q quit · read-only",
            "DEMO · synthetic · i integrations · d diagnostics · ? help · q quit · read-only",
            "DEMO · i integrations · d diagnostics · ? help · q quit",
        ]
    } else {
        &[
            "↑↓ select · j/k move · PgUp/PgDn scroll · i integrations · d diagnostics · ? help · q quit · read-only",
            "↑↓ select · PgUp/PgDn scroll · i integrations · d diagnostics · ? help · q quit · read-only",
            "↑↓ select · PgUp/PgDn · i integrations · d diagnostics · ? help · q quit · read-only",
            "i integrations · d diagnostics · ? help · q quit",
        ]
    };
    let width = usize::from(width);
    candidates
        .iter()
        .find(|candidate| candidate.chars().count() < width)
        .map(|candidate| format!(" {candidate}"))
        .unwrap_or_else(|| " d diagnostics · ? help · q quit".to_owned())
}

fn render_help(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    let theme = app.theme;
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let (mut title, _) = brand_spans(theme, false);
        title.push(Span::styled(
            "  help & shortcuts ".to_owned(),
            theme.cyan_bold(),
        ));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .title(Line::from(title));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let content = inset_h(inner, 1);
    let mut lines = Vec::new();
    if app.demo {
        lines.push(Line::from(Span::styled(
            "DEMO · deterministic synthetic sequence — not live host data".to_owned(),
            theme.amber_bold(),
        )));
        lines.push(Line::from(""));
    }
    lines.push(Line::from(Span::styled(
        "NAVIGATION".to_owned(),
        theme.mint_bold(),
    )));
    lines.push(Line::from(Span::styled(
        "↑/↓ or j/k  select   Home/End or g/G  jump   PgUp/PgDn  scroll".to_owned(),
        theme.text(),
    )));
    lines.push(Line::from(vec![
        Span::styled("d".to_owned(), theme.cyan_bold()),
        Span::styled(
            "  diagnostics (full host, raw doctor, measurements)   ".to_owned(),
            theme.text(),
        ),
        Span::styled("?".to_owned(), theme.cyan_bold()),
        Span::styled(" or ".to_owned(), theme.text()),
        Span::styled("h".to_owned(), theme.cyan_bold()),
        Span::styled("  toggle help   ".to_owned(), theme.text()),
        Span::styled("q / Esc / Ctrl-C".to_owned(), theme.cyan_bold()),
        Span::styled("  quit".to_owned(), theme.text()),
    ]));
    lines.push(Line::from(vec![
        Span::styled("i".to_owned(), theme.cyan_bold()),
        Span::styled(
            "  integrations overview (read-only; nothing is installed or changed)".to_owned(),
            theme.text(),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "STATUS LEGEND".to_owned(),
        theme.mint_bold(),
    )));
    lines.push(Line::from(vec![
        Span::styled("●".to_owned(), theme.mint_bold()),
        Span::styled(" running   ".to_owned(), theme.text()),
        Span::styled("○".to_owned(), theme.cyan()),
        Span::styled(" queued   ".to_owned(), theme.text()),
        Span::styled("◐".to_owned(), theme.amber_bold()),
        Span::styled(" uncertain   ".to_owned(), theme.text()),
        Span::styled("✓".to_owned(), theme.muted_bold()),
        Span::styled(" done   ".to_owned(), theme.text()),
        Span::styled("×".to_owned(), theme.muted()),
        Span::styled(" cancelled   ".to_owned(), theme.text()),
        Span::styled("!".to_owned(), theme.amber()),
        Span::styled(" rejected".to_owned(), theme.text()),
    ]));
    lines.push(Line::from(vec![
        Span::styled("▲".to_owned(), theme.mint_bold()),
        Span::styled(" accepting   ".to_owned(), theme.text()),
        Span::styled("▼".to_owned(), theme.amber_bold()),
        Span::styled(" draining".to_owned(), theme.text()),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "READING THE BOARD".to_owned(),
        theme.mint_bold(),
    )));
    lines.push(Line::from(
        "Puffkip sleeps at idle, swims during work, inflates under pressure and alerts on holds. Recovery follows a closed reading. Drain takes precedence.",
    ));
    lines.push(Line::from(
        "Active = running and uncertain jobs. Queue = FIFO waiting jobs; the head is never behind itself.",
    ));
    lines.push(Line::from(
        "Memory bar is available / total GiB. Sparklines record real observed samples; missing values are not invented.",
    ));
    lines.push(Line::from(
        "Blockers explain admission waits in plain language; the host margin is never overridden.",
    ));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "READ-ONLY & PRIVACY".to_owned(),
        theme.mint_bold(),
    )));
    lines.push(Line::from(
        "Main view keeps the host short and hides full host, raw bytes and doctor diagnostics; press d for them.",
    ));
    lines.push(Line::from(
        "Only Status, Doctor and Why queries are sent. Host identity stays pinned; a different host closes the view.",
    ));
    lines.push(Line::from(
        "The integrations overview reads local coverage only when i is pressed; the demo uses synthetic status.",
    ));
    lines.push(Line::from(
        "NO_COLOR disables color accents. No argv, environment, credentials or output are displayed.",
    ));
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_rows = u16::try_from(paragraph.line_count(content.width)).unwrap_or(u16::MAX);
    let visible = content.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible);
    app.help_max_scroll = max_scroll;
    if app.help_scroll > max_scroll {
        app.help_scroll = max_scroll;
    }
    let scroll = app.help_scroll;
    let paragraph = paragraph.scroll((scroll, 0));
    frame.render_widget(paragraph, content);
}

#[derive(Clone, Copy)]
enum CardAccent {
    Active,
    Queue,
    Recent,
}

impl CardAccent {
    fn style(self, theme: Theme) -> Style {
        match self {
            CardAccent::Active => theme.mint_bold(),
            CardAccent::Queue => theme.cyan_bold(),
            CardAccent::Recent => theme.muted_bold(),
        }
    }
}

struct JobCardSpec<'a> {
    title: &'static str,
    accent: CardAccent,
    indices: &'a [usize],
    selected: Option<usize>,
    loaded: bool,
    contains_selected: bool,
    empty: &'static str,
}

fn render_job_cards(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = app.theme;
    let loaded = app.status.is_some();
    let jobs = app
        .status
        .as_ref()
        .map(|status| status.jobs.clone())
        .unwrap_or_default();
    let selected = app.selected;
    let active_indices: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| matches!(job.phase, Phase::Running | Phase::Uncertain))
        .map(|(index, _)| index)
        .collect();
    let queued_indices: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| matches!(job.phase, Phase::Queued))
        .map(|(index, _)| index)
        .collect();
    let recent_indices: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| !matches!(job.phase, Phase::Running | Phase::Uncertain | Phase::Queued))
        .map(|(index, _)| index)
        .collect();
    let mut cards: Vec<(CardAccent, &'static str, Vec<usize>, &'static str)> = vec![
        (
            CardAccent::Active,
            "Active",
            active_indices,
            "No active jobs — host is clear.",
        ),
        (
            CardAccent::Queue,
            "Queue",
            queued_indices,
            "Queue is empty — nothing waiting.",
        ),
    ];
    if !recent_indices.is_empty() {
        cards.push((
            CardAccent::Recent,
            "Recent",
            recent_indices,
            "No recent jobs.",
        ));
    }
    if area.height < (cards.len() as u16) * 3 && cards.len() > 2 {
        cards.pop();
    }
    let desired: Vec<u16> = cards
        .iter()
        .map(|(_, _, indices, _)| {
            if indices.is_empty() {
                3
            } else {
                (indices.len() as u16).saturating_add(3)
            }
        })
        .collect();
    let gap = card_gap(area.height, cards.len());
    let count = cards.len() as u16;
    let available = area.height.saturating_sub(gap * count.saturating_sub(1));
    let heights = allocate_heights(&desired, available);
    let mut y = area.y;
    for (index, (accent, title, indices, empty)) in cards.into_iter().enumerate() {
        let height = heights.get(index).copied().unwrap_or(0);
        if height == 0 {
            continue;
        }
        let rect = Rect::new(area.x, y, area.width, height);
        let contains_selected = selected.is_some_and(|sel| indices.contains(&sel));
        let scroll = match accent {
            CardAccent::Active => &mut app.active_scroll,
            CardAccent::Queue => &mut app.queue_scroll,
            CardAccent::Recent => &mut app.history_scroll,
        };
        let spec = JobCardSpec {
            title,
            accent,
            indices: &indices,
            selected,
            loaded,
            contains_selected,
            empty,
        };
        render_job_card(frame, theme, rect, &jobs, &spec, scroll);
        y = y.saturating_add(height).saturating_add(gap);
    }
}

fn card_gap(height: u16, count: usize) -> u16 {
    if height >= 20 && count > 1 { 1 } else { 0 }
}

fn allocate_heights(desired: &[u16], available: u16) -> Vec<u16> {
    let count = desired.len();
    if count == 0 {
        return Vec::new();
    }
    let count_u16 = count as u16;
    let min_per = if available >= 3 * count_u16 {
        3
    } else {
        (available / count_u16).max(1)
    };
    let mut heights = vec![min_per; count];
    let mut remaining = available.saturating_sub(min_per * count_u16);
    while remaining > 0 {
        let mut best: Option<usize> = None;
        for (index, &target) in desired.iter().enumerate() {
            if heights[index] < target
                && best.is_none_or(|current| {
                    target.saturating_sub(heights[index])
                        > desired[current].saturating_sub(heights[current])
                })
            {
                best = Some(index);
            }
        }
        if let Some(index) = best {
            heights[index] += 1;
            remaining -= 1;
        } else {
            for height in &mut heights {
                if remaining == 0 {
                    break;
                }
                *height += 1;
                remaining -= 1;
            }
        }
    }
    heights
}

fn render_job_card(
    frame: &mut ratatui::Frame<'_>,
    theme: Theme,
    area: Rect,
    jobs: &[Job],
    spec: &JobCardSpec<'_>,
    scroll: &mut usize,
) {
    if area.width < 8 || area.height < 2 {
        return;
    }
    let border_style = if spec.contains_selected {
        theme.cyan()
    } else {
        theme.border()
    };
    let title_line = Line::from(vec![
        Span::styled(format!(" {} ", spec.title), spec.accent.style(theme)),
        Span::styled(format!("· {} ", spec.indices.len()), theme.muted()),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .title(title_line);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 2 || inner.height == 0 {
        return;
    }
    if spec.indices.is_empty() {
        let message = if spec.loaded {
            spec.empty
        } else {
            "Waiting for status..."
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {message}"),
                theme.muted(),
            ))),
            inner,
        );
        return;
    }
    let show_header = inner.height >= 2;
    let rows_capacity = if show_header {
        usize::from(inner.height - 1)
    } else {
        usize::from(inner.height)
    };
    let selected_position = spec
        .selected
        .and_then(|selected| spec.indices.iter().position(|&index| index == selected));
    adjust_window(scroll, selected_position, spec.indices.len(), rows_capacity);
    let start = (*scroll).min(spec.indices.len());
    let end = (start + rows_capacity).min(spec.indices.len());
    let name_width = job_name_width(inner.width);
    let mut lines = Vec::new();
    if show_header {
        lines.push(job_header_line(theme, name_width));
    }
    if start < end {
        for &job_index in &spec.indices[start..end] {
            let Some(job) = jobs.get(job_index) else {
                continue;
            };
            let selected = spec.selected == Some(job_index);
            lines.push(job_row_line(theme, job, selected, name_width, inner.width));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn adjust_window(scroll: &mut usize, selected_row: Option<usize>, count: usize, capacity: usize) {
    if count == 0 {
        *scroll = 0;
        return;
    }
    if capacity == 0 {
        *scroll = (*scroll).min(count - 1);
        return;
    }
    let max_scroll = count.saturating_sub(capacity);
    if let Some(row) = selected_row {
        if row < *scroll {
            *scroll = row;
        } else if row >= *scroll + capacity {
            *scroll = row + 1 - capacity;
        }
    }
    *scroll = (*scroll).min(max_scroll);
}

fn adjust_list_window(
    scroll: &mut usize,
    selected_row: Option<usize>,
    anchor: Option<usize>,
    count: usize,
    capacity: usize,
) {
    if count == 0 {
        *scroll = 0;
        return;
    }
    if capacity == 0 {
        *scroll = (*scroll).min(count - 1);
        return;
    }
    let max_scroll = count.saturating_sub(capacity);
    if let (Some(row), Some(anchor)) = (selected_row, anchor) {
        if row < *scroll {
            *scroll = anchor;
        } else if row >= *scroll + capacity {
            let mut target = row + 1 - capacity;
            if capacity >= 2 && anchor > target {
                target = anchor;
            }
            *scroll = target;
        }
    }
    *scroll = (*scroll).min(max_scroll);
}

const STATUS_WIDTH: usize = 11;
const MEMORY_WIDTH: usize = 5;
const TICKET_WIDTH: usize = 3;
const JOB_FIXED_WIDTH: usize = 22;

fn job_name_width(inner_width: u16) -> usize {
    usize::from(inner_width)
        .saturating_sub(2)
        .saturating_sub(JOB_FIXED_WIDTH)
        .max(1)
}

fn fit_chars(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_owned();
    }
    if width <= 1 {
        return text.chars().take(width).collect();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

fn job_header_line(theme: Theme, name_width: usize) -> Line<'static> {
    let text = format!(
        " {:<ticket$} {:<name$} {:>memory$} {:<status$}",
        "#",
        "Job",
        "MiB",
        "Status",
        ticket = TICKET_WIDTH,
        name = name_width,
        memory = MEMORY_WIDTH,
        status = STATUS_WIDTH
    );
    Line::from(Span::styled(text, theme.muted_bold()))
}

fn job_row_line(
    theme: Theme,
    job: &Job,
    selected: bool,
    name_width: usize,
    inner_width: u16,
) -> Line<'static> {
    let ticket = format!(
        "{:<width$}",
        fit_chars(&format!("#{}", job.ticket), TICKET_WIDTH),
        width = TICKET_WIDTH
    );
    let id = format!(
        "{:<width$}",
        fit_chars(&job.id, name_width),
        width = name_width
    );
    let mib = format!("{:>width$}", format_mib(job.bytes), width = MEMORY_WIDTH);
    let status = format!(
        "{:<width$}",
        fit_chars(&phase_display(&job.phase), STATUS_WIDTH),
        width = STATUS_WIDTH
    );
    let text = format!(" {ticket} {id} {mib} {status}");
    if selected {
        let padded = if text.chars().count() < usize::from(inner_width) {
            format!("{text} ")
        } else {
            text
        };
        return Line::from(Span::styled(padded, theme.selected()));
    }
    Line::from(vec![
        Span::styled(format!(" {ticket} "), theme.muted()),
        Span::styled(id, theme.text()),
        Span::raw(" "),
        Span::styled(mib, theme.text()),
        Span::raw(" "),
        Span::styled(status, phase_style(theme, &job.phase)),
    ])
}

fn phase_symbol(phase: &Phase) -> &'static str {
    match phase {
        Phase::Running => "●",
        Phase::Queued => "○",
        Phase::Uncertain => "◐",
        Phase::Finished(_) => "✓",
        Phase::Cancelled => "×",
        Phase::Rejected => "!",
    }
}

fn phase_word(phase: &Phase) -> String {
    match phase {
        Phase::Running => "running".to_owned(),
        Phase::Queued => "queued".to_owned(),
        Phase::Uncertain => "uncertain".to_owned(),
        Phase::Cancelled => "cancelled".to_owned(),
        Phase::Rejected => "rejected".to_owned(),
        Phase::Finished(code) => format!("done {code}"),
    }
}

fn phase_display(phase: &Phase) -> String {
    format!("{} {}", phase_symbol(phase), phase_word(phase))
}

fn phase_style(theme: Theme, phase: &Phase) -> Style {
    match phase {
        Phase::Running => theme.mint_bold(),
        Phase::Uncertain => theme.amber_bold(),
        Phase::Queued => theme.cyan(),
        Phase::Finished(_) => theme.muted_bold(),
        Phase::Cancelled => theme.muted(),
        Phase::Rejected => theme.amber(),
    }
}

enum RowItem {
    Section(&'static str, usize, CardAccent),
    Job(usize),
}

fn render_jobs_list(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = app.theme;
    let loaded = app.status.is_some();
    let total = app.status.as_ref().map_or(0, |status| status.total);
    let jobs = app
        .status
        .as_ref()
        .map(|status| status.jobs.clone())
        .unwrap_or_default();
    let title = if loaded {
        format!(" Jobs ({}/{}) ", jobs.len(), total)
    } else {
        " Jobs ".to_owned()
    };
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .title(Line::from(Span::styled(title, theme.cyan_bold())));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if !loaded {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " Waiting for status...".to_owned(),
                theme.muted(),
            ))),
            inner,
        );
        return;
    }
    if jobs.is_empty() {
        let mut lines = vec![Line::from(Span::styled(
            " ✓ Queue is clear.".to_owned(),
            theme.mint_bold(),
        ))];
        if inner.height >= 2 {
            lines.push(Line::from(Span::styled(
                "   Nothing is running or waiting. Press ? for help.".to_owned(),
                theme.muted(),
            )));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        return;
    }
    if inner.height <= 1 {
        let selected = app.selected.unwrap_or(0).min(jobs.len() - 1);
        app.list_scroll = selected;
        let name_width = job_name_width(inner.width);
        let line = job_row_line(theme, &jobs[selected], true, name_width, inner.width);
        frame.render_widget(Paragraph::new(line), inner);
        return;
    }
    let active: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| matches!(job.phase, Phase::Running | Phase::Uncertain))
        .map(|(index, _)| index)
        .collect();
    let queued: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| matches!(job.phase, Phase::Queued))
        .map(|(index, _)| index)
        .collect();
    let recent: Vec<usize> = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| !matches!(job.phase, Phase::Running | Phase::Uncertain | Phase::Queued))
        .map(|(index, _)| index)
        .collect();
    let mut items = Vec::new();
    for (label, accent, indices) in [
        ("ACTIVE", CardAccent::Active, &active),
        ("QUEUE", CardAccent::Queue, &queued),
        ("RECENT", CardAccent::Recent, &recent),
    ] {
        if indices.is_empty() {
            continue;
        }
        items.push(RowItem::Section(label, indices.len(), accent));
        for &index in indices {
            items.push(RowItem::Job(index));
        }
    }
    let show_header = inner.height >= 3;
    let header_h = if show_header { 1 } else { 0 };
    let list_capacity = usize::from(inner.height - header_h);
    let selected_row = app.selected.and_then(|selected| {
        items
            .iter()
            .position(|item| matches!(item, RowItem::Job(index) if *index == selected))
    });
    let anchor = selected_row.map(|row| {
        if row > 0 && matches!(&items[row - 1], RowItem::Section(..)) {
            row - 1
        } else {
            row
        }
    });
    adjust_list_window(
        &mut app.list_scroll,
        selected_row,
        anchor,
        items.len(),
        list_capacity,
    );
    let start = app.list_scroll.min(items.len());
    let end = (start + list_capacity).min(items.len());
    let name_width = job_name_width(inner.width);
    if show_header {
        let header_area = Rect::new(inner.x, inner.y, inner.width, 1);
        frame.render_widget(
            Paragraph::new(job_header_line(theme, name_width)),
            header_area,
        );
    }
    let list_area = Rect::new(
        inner.x,
        inner.y + header_h,
        inner.width,
        inner.height - header_h,
    );
    let mut lines = Vec::new();
    if start < end {
        for item in &items[start..end] {
            match item {
                RowItem::Section(label, count, accent) => {
                    let text = format!(" ▸ {label} · {count} ");
                    let used = text.chars().count();
                    let mut spans = vec![Span::styled(text, accent.style(theme))];
                    let fill = usize::from(inner.width).saturating_sub(used);
                    if fill > 0 {
                        spans.push(Span::styled("─".repeat(fill), theme.slate_dim()));
                    }
                    lines.push(Line::from(spans));
                }
                RowItem::Job(index) => {
                    if let Some(job) = jobs.get(*index) {
                        let selected = app.selected == Some(*index);
                        lines.push(job_row_line(theme, job, selected, name_width, inner.width));
                    }
                }
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), list_area);
}

fn render_tiny(frame: &mut ratatui::Frame<'_>, app: &App, area: Rect) {
    let theme = app.theme;
    let mut lines = Vec::new();
    let brand_text = if app.demo {
        "▂▄▆█ Puffkip DEMO".to_owned()
    } else {
        "▂▄▆█ Puffkip".to_owned()
    };
    lines.push(Line::from(Span::styled(brand_text, theme.cyan_bold())));
    let host = app
        .pinned_host
        .as_deref()
        .map(short_host)
        .unwrap_or_else(|| "connecting".to_owned());
    let (draining, active, queued, uncertain, total) = summary(app);
    let mode = if draining {
        "▼ draining"
    } else {
        "▲ accepting"
    };
    let mode_style = if draining {
        theme.amber_bold()
    } else {
        theme.mint_bold()
    };
    if usize::from(area.width) >= host.chars().count() + mode.chars().count() + 7 {
        lines.push(Line::from(vec![
            Span::styled(" host ".to_owned(), theme.muted()),
            Span::styled(host, theme.mint_bold()),
            Span::raw("  "),
            Span::styled(mode.to_owned(), mode_style),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            format!("host {host} {mode}"),
            mode_style,
        )));
    }
    lines.push(Line::from(format!("● {active} running  ○ {queued} queued")));
    lines.push(Line::from(format!(
        "◐ {uncertain} uncertain  total {total}"
    )));
    if let Some(why) = &app.why {
        lines.push(Line::from(format!(
            "Job {} {}MiB {}",
            why.job.id,
            format_mib(why.job.bytes),
            phase_display(&why.job.phase)
        )));
        if let Some(decision) = &why.decision {
            lines.push(Line::from(format!(
                "Blockers: {}",
                decision_blockers(decision)
            )));
            lines.push(Line::from(format!(
                "Budget: {} MiB",
                format_mib(decision.budget)
            )));
        }
    } else if let Some(status) = &app.status
        && let Some(job) = app.selected.and_then(|index| status.jobs.get(index))
    {
        lines.push(Line::from(format!(
            "Job {} {}MiB {}",
            job.id,
            format_mib(job.bytes),
            phase_display(&job.phase)
        )));
    }
    if let Some(doctor) = &app.doctor {
        let health = if doctor.degraded {
            "Degraded"
        } else {
            "Healthy"
        };
        let style = if doctor.degraded {
            theme.amber_bold()
        } else {
            theme.mint_bold()
        };
        lines.push(Line::from(Span::styled(health.to_owned(), style)));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_details(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = app.theme;
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .title(Line::from(Span::styled(
                " Selected job ",
                theme.cyan_bold(),
            )));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let content = inset_h(inner, 1);
    if content.width == 0 || content.height == 0 {
        return;
    }
    let lines = detail_lines(app);
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_rows = u16::try_from(paragraph.line_count(content.width)).unwrap_or(u16::MAX);
    let visible = content.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible);
    app.detail_max_scroll = max_scroll;
    if app.detail_scroll > max_scroll {
        app.detail_scroll = max_scroll;
    }
    let scroll = app.detail_scroll;
    let paragraph = paragraph.scroll((scroll, 0));
    frame.render_widget(paragraph, content);
}

fn detail_lines(app: &App) -> Vec<Line<'static>> {
    let theme = app.theme;
    let mut lines = Vec::new();

    render_selected_lines(app, &mut lines);
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "d diagnostics  ·  ? help".to_owned(),
        theme.slate(),
    )));
    lines
}

fn render_selected_lines(app: &App, lines: &mut Vec<Line<'static>>) {
    let theme = app.theme;
    let Some(status) = &app.status else {
        lines.push(Line::from(Span::styled(
            "Waiting for status...".to_owned(),
            theme.muted(),
        )));
        return;
    };
    let Some(index) = app.selected else {
        lines.push(Line::from("No job selected."));
        if status.jobs.is_empty() {
            lines.push(Line::from(Span::styled(
                "Nothing is queued or running — host is clear.".to_owned(),
                theme.muted(),
            )));
        }
        return;
    };
    let Some(listed) = status.jobs.get(index) else {
        lines.push(Line::from("Selected job is no longer listed."));
        return;
    };
    if let Some(why) = &app.why
        && why.id == listed.id
    {
        let job = &why.job;
        lines.push(Line::from(Span::styled(
            format!("Job: {}", job.id),
            theme.mint_bold(),
        )));
        lines.push(Line::from(format!(
            "Ticket: {}   Status: {}",
            job.ticket,
            phase_display(&job.phase)
        )));
        lines.push(Line::from(format!(
            "Reservation: {} MiB",
            format_mib(job.bytes)
        )));
        match &why.decision {
            Some(decision) => {
                lines.push(Line::from(format!(
                    "Outcome: {}",
                    outcome_label(decision.outcome)
                )));
                lines.push(Line::from(Span::styled(
                    format!("Blockers: {}", decision_blockers(decision)),
                    theme.amber(),
                )));
                for reason in &decision.reasons {
                    lines.push(Line::from(Span::styled(
                        format!("  · {}", reason_explanation(*reason)),
                        theme.muted(),
                    )));
                }
                lines.push(Line::from(format!(
                    "Budget: {} MiB",
                    format_mib(decision.budget)
                )));
                lines.push(Line::from(format!(
                    "Pending growth: {} MiB",
                    format_mib(decision.pending_growth)
                )));
            }
            None => lines.push(Line::from(Span::styled(
                "Decision: no admission decision (job is not queued)".to_owned(),
                theme.muted(),
            ))),
        }
    } else if let Some(error) = &app.why_error {
        lines.push(Line::from(Span::styled(
            format!("Job: {}", listed.id),
            theme.mint_bold(),
        )));
        lines.push(Line::from(Span::styled(
            format!("Why unavailable: {error}"),
            theme.amber(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "Loading why...".to_owned(),
            theme.muted(),
        )));
        lines.push(Line::from(Span::styled(
            format!("Job: {}", listed.id),
            theme.mint_bold(),
        )));
        lines.push(Line::from(format!(
            "Ticket: {}   Status: {}",
            listed.ticket,
            phase_display(&listed.phase)
        )));
        lines.push(Line::from(format!(
            "Reservation: {} MiB",
            format_mib(listed.bytes)
        )));
    }
}

fn render_diagnostics(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = app.theme;
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .title(Line::from(Span::styled(" Diagnostics ", theme.cyan_bold())));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let content = inset_h(inner, 1);
    if content.width == 0 || content.height == 0 {
        return;
    }
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        "HOST & MEASUREMENTS".to_owned(),
        theme.mint_bold(),
    )));
    if let Some(host) = app.pinned_host.as_deref() {
        lines.push(Line::from(vec![
            Span::styled("Host: ".to_owned(), theme.muted()),
            Span::styled(host.to_owned(), theme.text()),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "Host: connecting".to_owned(),
            theme.muted(),
        )));
    }
    match &app.doctor {
        Some(doctor) => {
            let degraded = if doctor.degraded { "yes" } else { "no" };
            let style = if doctor.degraded {
                theme.amber_bold()
            } else {
                theme.mint_bold()
            };
            lines.push(Line::from(Span::styled(
                format!("Degraded: {degraded}"),
                style,
            )));
            let memory = match doctor.available {
                Some(bytes) => format!("Memory available: {} MiB", format_mib(bytes)),
                None => "Memory available: unknown".to_owned(),
            };
            lines.push(Line::from(memory));
            if let Some(total) = app.metrics.total_bytes {
                lines.push(Line::from(format!(
                    "Total memory: {} MiB",
                    format_mib(total)
                )));
            }
            if let Some(mib) = app.metrics.protected_mib {
                lines.push(Line::from(format!("Protected margin: {mib} MiB")));
            }
            if let Some(closed) = app.metrics.pressure_closed {
                let text = if closed {
                    "Pressure: closed"
                } else {
                    "Pressure: open"
                };
                let style = if closed {
                    theme.amber_bold()
                } else {
                    theme.mint_bold()
                };
                lines.push(Line::from(Span::styled(text.to_owned(), style)));
            }
            if let Some(ms) = app.metrics.sample_age {
                lines.push(Line::from(format!("Sample age: {ms} ms")));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "RAW DIAGNOSTICS".to_owned(),
                theme.mint_bold(),
            )));
            if doctor.diagnostics.is_empty() {
                lines.push(Line::from("Diagnostics: none"));
            } else {
                lines.push(Line::from("Diagnostics:"));
                for diagnostic in &doctor.diagnostics {
                    lines.push(Line::from(format!("- {diagnostic}")));
                }
            }
        }
        None => lines.push(Line::from(Span::styled(
            "Waiting for doctor...".to_owned(),
            theme.muted(),
        ))),
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "d close diagnostics  ·  PgUp/PgDn scroll  ·  ? help".to_owned(),
        theme.slate(),
    )));
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_rows = u16::try_from(paragraph.line_count(content.width)).unwrap_or(u16::MAX);
    let visible = content.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible);
    app.diagnostics_max_scroll = max_scroll;
    if app.diagnostics_scroll > max_scroll {
        app.diagnostics_scroll = max_scroll;
    }
    let scroll = app.diagnostics_scroll;
    let paragraph = paragraph.scroll((scroll, 0));
    frame.render_widget(paragraph, content);
}

fn render_integrations(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = app.theme;
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let mut title = vec![Span::styled(" Integrations ", theme.cyan_bold())];
        if area.width >= 48 {
            title.push(Span::styled("· read-only coverage ", theme.muted()));
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme.border())
            .title(Line::from(title));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let content = inset_h(inner, 1);
    if content.width == 0 || content.height == 0 {
        return;
    }
    let mut lines = Vec::new();
    if app.demo {
        lines.push(Line::from(Span::styled(
            "DEMO · synthetic integration status — no live configuration was read".to_owned(),
            theme.amber_bold(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "Detected on demand. Read-only: nothing is installed, changed or started.".to_owned(),
            theme.muted(),
        )));
    }
    lines.push(Line::from(Span::styled(
        "i close overview  ·  PgUp/PgDn scroll  ·  ? help",
        theme.slate(),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "COVERAGE".to_owned(),
        theme.mint_bold(),
    )));
    if app.integrations_error {
        lines.push(Line::from(Span::styled(
            "Integration status is unavailable right now.".to_owned(),
            theme.amber_bold(),
        )));
        lines.push(Line::from(Span::styled(
            "Close with i and open this overview again to retry.".to_owned(),
            theme.muted(),
        )));
    } else if app.integrations_lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No integration status reported.".to_owned(),
            theme.muted(),
        )));
    } else {
        for line in &app.integrations_lines {
            if line.is_empty() {
                lines.push(Line::from(""));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("  • ".to_owned(), theme.cyan()),
                    Span::styled(line.clone(), theme.text()),
                ]));
            }
        }
    }
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_rows = u16::try_from(paragraph.line_count(content.width)).unwrap_or(u16::MAX);
    let visible = content.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible);
    app.integrations_max_scroll = max_scroll;
    if app.integrations_scroll > max_scroll {
        app.integrations_scroll = max_scroll;
    }
    let scroll = app.integrations_scroll;
    let paragraph = paragraph.scroll((scroll, 0));
    frame.render_widget(paragraph, content);
}

fn decision_blockers(decision: &Decision) -> String {
    if decision.reasons.is_empty() {
        return "none".to_owned();
    }
    decision
        .reasons
        .iter()
        .map(|reason| reason_label(*reason))
        .collect::<Vec<_>>()
        .join(", ")
}

fn reason_label(reason: Reason) -> &'static str {
    match reason {
        Reason::MissingSample => "missing sample",
        Reason::StaleSample => "stale sample",
        Reason::Impossible => "impossible request",
        Reason::Pressure => "memory pressure",
        Reason::BehindHead => "behind queue head",
        Reason::AtCapacity => "active limit reached",
        Reason::InsufficientMemory => "insufficient memory",
        Reason::Draining => "draining",
    }
}

fn reason_explanation(reason: Reason) -> &'static str {
    match reason {
        Reason::MissingSample => "no host sample yet",
        Reason::StaleSample => "host sample too old",
        Reason::Impossible => "cannot fit on an idle host",
        Reason::Pressure => "pressure closed to new work",
        Reason::BehindHead => "earlier ticket must clear first",
        Reason::AtCapacity => "active job limit reached",
        Reason::InsufficientMemory => "free memory below reservation",
        Reason::Draining => "host is draining",
    }
}

fn outcome_label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Bypass => "ordinary command (bypass)",
        Outcome::Reject => "rejected",
        Outcome::Wait => "waiting for admission",
        Outcome::Grant => "admitted",
    }
}

fn format_mib(bytes: u64) -> String {
    let whole = bytes / MIB;
    let rem = bytes % MIB;
    if rem == 0 {
        return whole.to_string();
    }
    let tenth = (rem * 10 + MIB / 2) / MIB;
    if tenth >= 10 {
        (whole + 1).to_string()
    } else {
        format!("{whole}.{tenth}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Outcome;
    use ratatui::backend::TestBackend;

    const HOST: &str = "0123456789abcdef0123456789abcdef";
    const OTHER_HOST: &str = "fedcba9876543210fedcba9876543210";

    fn job(id: &str, ticket: u64, mib: u64, phase: Phase) -> Job {
        Job {
            id: id.to_owned(),
            ticket,
            bytes: mib * MIB,
            phase,
        }
    }

    struct Fixture {
        host: String,
        jobs: Vec<Job>,
        draining: bool,
        total: usize,
        degraded: bool,
        available: Option<u64>,
        diagnostics: Vec<String>,
        decisions: Vec<(String, Option<Decision>)>,
        doctor_host: Option<String>,
        why_host: Option<String>,
        why_fails: bool,
        requests: Vec<&'static str>,
        mutations: usize,
    }

    impl Fixture {
        fn new(jobs: Vec<Job>) -> Self {
            let total = jobs.len();
            Self {
                host: HOST.to_owned(),
                jobs,
                draining: false,
                total,
                degraded: false,
                available: Some(8394 * MIB),
                diagnostics: Vec::new(),
                decisions: Vec::new(),
                doctor_host: None,
                why_host: None,
                why_fails: false,
                requests: Vec::new(),
                mutations: 0,
            }
        }

        fn with_decision(mut self, id: &str, decision: Option<Decision>) -> Self {
            self.decisions.push((id.to_owned(), decision));
            self
        }

        fn query(&mut self, request: Request) -> io::Result<Response> {
            match request {
                Request::Status => {
                    self.requests.push("status");
                    Ok(Response {
                        host: self.host.clone(),
                        result: Reply::Status {
                            draining: self.draining,
                            jobs: self.jobs.clone(),
                            total: self.total,
                        },
                    })
                }
                Request::Doctor => {
                    self.requests.push("doctor");
                    Ok(Response {
                        host: self
                            .doctor_host
                            .clone()
                            .unwrap_or_else(|| self.host.clone()),
                        result: Reply::Doctor {
                            degraded: self.degraded,
                            diagnostics: self.diagnostics.clone(),
                            available: self.available,
                        },
                    })
                }
                Request::Why { id } => {
                    self.requests.push("why");
                    let host = self.why_host.clone().unwrap_or_else(|| self.host.clone());
                    if self.why_fails {
                        return Ok(Response {
                            host,
                            result: Reply::Error("synthetic why failure".into()),
                        });
                    }
                    let job = self
                        .jobs
                        .iter()
                        .find(|job| job.id == id)
                        .cloned()
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::NotFound, "unknown synthetic job")
                        })?;
                    let decision = self
                        .decisions
                        .iter()
                        .find(|pair| pair.0.as_str() == id.as_str())
                        .and_then(|pair| pair.1.clone());
                    Ok(Response {
                        host,
                        result: Reply::Job { job, decision },
                    })
                }
                _ => {
                    self.mutations += 1;
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "dashboard attempted mutation",
                    ))
                }
            }
        }
    }

    fn run_refresh(app: &mut App, fixture: &mut Fixture) -> io::Result<()> {
        refresh(app, &mut |request| fixture.query(request))
    }

    fn run_refresh_why(app: &mut App, fixture: &mut Fixture) -> io::Result<()> {
        refresh_why(app, &mut |request| fixture.query(request))
    }

    fn rich_fixture() -> Fixture {
        let mut fixture = Fixture::new(vec![
            job("E41", 1, 6144, Phase::Running),
            job("E42", 2, 5120, Phase::Queued),
            job("E43", 3, 1024, Phase::Uncertain),
            job("E40", 0, 512, Phase::Finished(0)),
        ]);
        fixture.draining = true;
        fixture.degraded = true;
        fixture.available = Some(8394 * MIB);
        fixture.diagnostics = vec![
            "swap_unavailable".to_owned(),
            "sample_stale".to_owned(),
            format!("total_bytes={}", 11671 * MIB),
            "protected=2048 MiB".to_owned(),
            "pressure=closed".to_owned(),
            "sample_ms=184".to_owned(),
            "sample_age=9 ms".to_owned(),
        ];
        fixture.decisions = vec![
            ("E41".to_owned(), None),
            (
                "E42".to_owned(),
                Some(Decision {
                    outcome: Outcome::Wait,
                    reasons: vec![Reason::InsufficientMemory, Reason::BehindHead],
                    pending_growth: 512 * MIB,
                    budget: 2048 * MIB,
                }),
            ),
            ("E43".to_owned(), None),
            ("E40".to_owned(), None),
        ];
        fixture
    }

    fn render_text(app: &mut App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("synthetic test terminal");
        terminal
            .draw(|frame| render(frame, app))
            .expect("synthetic draw");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..height {
            for x in 0..width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    #[test]
    fn renders_pinned_host_jobs_why_and_doctor() {
        let mut fixture = rich_fixture();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("synthetic refresh");
        assert_eq!(app.pinned_host.as_deref(), Some(HOST));
        assert_eq!(fixture.requests, vec!["status", "doctor", "why"]);
        assert_eq!(fixture.mutations, 0);
        assert_eq!(app.selected, Some(0));
        assert_eq!(app.history.len(), 1);

        let text = render_text(&mut app, 110, 30);
        assert!(text.contains("▂▄▆█"));
        assert!(text.contains("Puffkip"));
        assert!(text.contains("READ-ONLY"));
        assert!(text.contains(&short_host(HOST)));
        assert!(!text.contains(HOST));
        assert!(!text.contains("swap_unavailable"));
        assert!(!text.contains("sample_stale"));
        assert!(!text.contains("Degraded: yes"));
        assert!(text.contains("▼ draining"));
        assert!(text.contains("● 1 running"));
        assert!(text.contains("○ 1 queued"));
        assert!(text.contains("◐ 1 uncertain"));
        assert!(text.contains("Job"));
        assert!(text.contains("E41"));
        assert!(text.contains("6144"));
        assert!(text.contains("● running"));
        assert!(text.contains("Active"));
        assert!(text.contains("Queue"));
        assert!(text.contains("Recent"));
        assert!(text.contains("Vitals"));
        assert!(text.contains("Degraded"));
        assert!(text.contains("8.20 / 11.40 GiB"));
        assert!(text.contains("2.00 GiB margin"));
        assert!(text.contains("Pressure"));
        assert!(text.contains("closed · 1 closed / 1 sample"));
        assert!(text.contains("age 9 ms"));
        assert!(text.contains("░"));
        assert!(text.contains('█'));

        let outcome = handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::SelectionChanged);
        assert_eq!(app.selected, Some(1));
        assert!(app.why.is_none());
        run_refresh_why(&mut app, &mut fixture).expect("synthetic why refresh");
        assert_eq!(fixture.requests.last(), Some(&"why"));

        let text = render_text(&mut app, 110, 30);
        assert!(text.contains("Job: E42"));
        assert!(text.contains("Ticket: 2   Status: ○ queued"));
        assert!(text.contains("Reservation: 5120 MiB"));
        assert!(!text.contains("bytes)"));
        assert!(text.contains("Blockers: insufficient memory, behind queue head"));
        assert!(text.contains("free memory below reservation"));
        assert!(text.contains("earlier ticket must clear first"));
        assert!(text.contains("Budget: 2048 MiB"));
        assert!(text.contains("Pending growth: 512 MiB"));
        assert!(
            fixture
                .requests
                .iter()
                .all(|request| matches!(*request, "status" | "doctor" | "why"))
        );
        assert_eq!(fixture.mutations, 0);

        let outcome = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        assert_eq!(outcome, KeyOutcome::Unchanged);
        assert!(app.diagnostics);
        let diagnostics = render_text(&mut app, 110, 30);
        assert!(diagnostics.contains("Diagnostics"));
        assert!(diagnostics.contains(&format!("Host: {HOST}")));
        assert!(diagnostics.contains("Degraded: yes"));
        assert!(diagnostics.contains("Memory available: 8394 MiB"));
        assert!(diagnostics.contains("Total memory: 11671 MiB"));
        assert!(diagnostics.contains("Protected margin: 2048 MiB"));
        assert!(diagnostics.contains("Pressure: closed"));
        assert!(diagnostics.contains("Sample age: 9 ms"));
        assert!(diagnostics.contains("- swap_unavailable"));
        assert!(diagnostics.contains("- sample_stale"));
        assert!(diagnostics.contains("- total_bytes="));
        assert!(diagnostics.contains("- pressure=closed"));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        assert!(!app.diagnostics);
    }

    #[test]
    fn small_screens_render_without_panicking() {
        for (width, height) in [
            (80, 24),
            (60, 18),
            (48, 16),
            (40, 12),
            (40, 8),
            (32, 8),
            (24, 6),
            (16, 4),
        ] {
            let mut fixture = rich_fixture();
            let mut app = App::default();
            run_refresh(&mut app, &mut fixture).expect("synthetic refresh");
            let text = render_text(&mut app, width, height);
            assert_eq!(text.lines().count(), usize::from(height));
            if width >= 40 {
                assert!(
                    text.contains(&short_host(HOST)),
                    "short host visible at {width}x{height}"
                );
                assert!(
                    text.contains("draining"),
                    "drain status visible at {width}x{height}"
                );
            }
            if width >= 32 {
                assert!(text.contains("E41"), "job visible at {width}x{height}");
            }
            if width >= 80 {
                assert!(
                    !text.contains(HOST),
                    "full host hidden on main at {width}x{height}"
                );
                assert!(
                    !text.contains("swap_unavailable"),
                    "raw diagnostics hidden on main at {width}x{height}"
                );
            }
        }
        let mut fixture = rich_fixture();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("synthetic refresh");
        let wide = render_text(&mut app, 80, 24);
        assert!(wide.contains(&short_host(HOST)));
        assert!(!wide.contains(HOST));
        assert!(wide.contains("▼ draining"));
        assert!(wide.contains("Selected job"));
        assert!(wide.contains("Degraded"));
        assert!(wide.contains("8.20 / 11.40 GiB"));
        assert!(!wide.contains("swap_unavailable"));
    }

    #[test]
    fn host_changes_are_rejected_without_updating_state() {
        let jobs = vec![
            job("E1", 1, 512, Phase::Queued),
            job("E2", 2, 256, Phase::Running),
        ];
        let mut fixture = Fixture::new(jobs);
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("initial refresh");
        assert_eq!(app.pinned_host.as_deref(), Some(HOST));

        fixture.host = OTHER_HOST.to_owned();
        let before = fixture.requests.len();
        let error = run_refresh(&mut app, &mut fixture).expect_err("status host mismatch");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("host mismatch"));
        assert_eq!(fixture.requests.len(), before + 1);
        assert_eq!(app.pinned_host.as_deref(), Some(HOST));
        assert_eq!(app.status.as_ref().map(|s| s.jobs.len()), Some(2));
        assert_eq!(app.why.as_ref().map(|w| w.id.as_str()), Some("E1"));

        fixture.host = HOST.to_owned();
        fixture.doctor_host = Some(OTHER_HOST.to_owned());
        let error = run_refresh(&mut app, &mut fixture).expect_err("doctor host mismatch");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(app.pinned_host.as_deref(), Some(HOST));
        assert!(app.doctor.is_some());
        assert_eq!(app.why.as_ref().map(|w| w.id.as_str()), Some("E1"));

        fixture.doctor_host = None;
        fixture.why_host = Some(OTHER_HOST.to_owned());
        let error = run_refresh(&mut app, &mut fixture).expect_err("why host mismatch");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(app.pinned_host.as_deref(), Some(HOST));
        assert_eq!(app.why.as_ref().map(|w| w.id.as_str()), Some("E1"));

        let error = run_refresh_why(&mut app, &mut fixture).expect_err("selection why mismatch");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(app.pinned_host.as_deref(), Some(HOST));
        assert_eq!(app.why.as_ref().map(|w| w.id.as_str()), Some("E1"));

        let mut unpinned = Fixture::new(vec![job("E1", 1, 512, Phase::Queued)]);
        unpinned.doctor_host = Some(OTHER_HOST.to_owned());
        let mut fresh = App::default();
        let error = run_refresh(&mut fresh, &mut unpinned).expect_err("initial host mismatch");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(fresh.pinned_host.is_none());
        assert!(fresh.status.is_none());
        assert!(fresh.doctor.is_none());
    }

    #[test]
    fn selection_follows_job_id_across_refreshes() {
        let mut fixture = Fixture::new(vec![
            job("E1", 1, 512, Phase::Running),
            job("E2", 2, 512, Phase::Queued),
        ]);
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("initial refresh");
        assert_eq!(app.selected, Some(0));
        handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        run_refresh_why(&mut app, &mut fixture).expect("selection why");
        assert_eq!(app.selected, Some(1));

        fixture.jobs = vec![
            job("E0", 0, 256, Phase::Finished(0)),
            job("E1", 1, 512, Phase::Running),
            job("E2", 2, 512, Phase::Queued),
        ];
        fixture.total = 3;
        run_refresh(&mut app, &mut fixture).expect("reordered refresh");
        assert_eq!(app.selected, Some(2));
        assert_eq!(app.why.as_ref().map(|w| w.id.as_str()), Some("E2"));

        fixture.jobs = vec![job("E0", 0, 256, Phase::Finished(0))];
        fixture.total = 1;
        run_refresh(&mut app, &mut fixture).expect("fallback refresh");
        assert_eq!(app.selected, Some(0));
        assert_eq!(app.why.as_ref().map(|w| w.id.as_str()), Some("E0"));

        fixture.jobs.clear();
        fixture.total = 0;
        run_refresh(&mut app, &mut fixture).expect("empty refresh");
        assert_eq!(app.selected, None);
        assert!(app.why.is_none());
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            KeyOutcome::Unchanged
        );
        let empty = render_text(&mut app, 80, 24);
        assert!(empty.contains("No job selected."));
        assert!(empty.contains("Nothing is queued or running"));
        assert!(empty.contains("Queue is empty"));
    }

    #[test]
    fn list_and_detail_scrolling_follow_the_selection() {
        let jobs: Vec<Job> = (1..=12)
            .map(|n| {
                let phase = if n == 1 {
                    Phase::Running
                } else {
                    Phase::Queued
                };
                job(&format!("J{n:02}"), n, n * 100, phase)
            })
            .collect();
        let mut fixture = Fixture::new(jobs).with_decision(
            "J01",
            Some(Decision {
                outcome: Outcome::Wait,
                reasons: vec![Reason::InsufficientMemory],
                pending_growth: 64 * MIB,
                budget: 128 * MIB,
            }),
        );
        fixture.diagnostics = (1..=15)
            .map(|n| format!("synthetic_diag_{n:02}"))
            .collect::<Vec<_>>();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("initial refresh");
        let initial = render_text(&mut app, 48, 16);
        assert!(initial.contains("J01"));
        assert!(!initial.contains("synthetic_diag_15"));
        assert_eq!(app.list_scroll, 0);

        for _ in 0..10 {
            let outcome = handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            assert_eq!(outcome, KeyOutcome::SelectionChanged);
            run_refresh_why(&mut app, &mut fixture).expect("why after move");
            let _ = render_text(&mut app, 48, 16);
        }
        assert_eq!(app.selected, Some(10));
        assert!(app.list_scroll > 0);
        let scrolled = render_text(&mut app, 48, 16);
        assert!(scrolled.contains("J11"));
        assert!(!scrolled.contains("J01"));

        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        assert!(app.diagnostics);
        let before = render_text(&mut app, 48, 16);
        assert!(!before.contains("synthetic_diag_15"));
        for _ in 0..20 {
            assert_eq!(
                handle_key(
                    &mut app,
                    KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)
                ),
                KeyOutcome::Unchanged
            );
            let _ = render_text(&mut app, 48, 16);
        }
        assert!(app.diagnostics_scroll > 0);
        let bottom = render_text(&mut app, 48, 16);
        assert_ne!(before, bottom);
        assert!(bottom.contains("synthetic_diag_15"));
        let scrolled_to = app.diagnostics_scroll;
        handle_key(&mut app, KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert!(app.diagnostics_scroll < scrolled_to);
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        assert!(!app.diagnostics);
        assert_eq!(app.detail_scroll, 0);

        for _ in 0..20 {
            handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        }
        let _ = render_text(&mut app, 48, 16);
        assert_eq!(app.selected, Some(0));
        assert_eq!(app.list_scroll, 0);
        assert_eq!(app.detail_scroll, 0);
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            KeyOutcome::Unchanged
        );
    }

    #[test]
    fn keyboard_quit_keys_and_why_error_rendering() {
        let quits = [
            (KeyCode::Char('q'), KeyModifiers::NONE),
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('c'), KeyModifiers::CONTROL),
        ];
        for (code, modifiers) in quits {
            let mut app = App::default();
            assert_eq!(
                handle_key(&mut app, KeyEvent::new(code, modifiers)),
                KeyOutcome::Quit
            );
            assert!(app.quit);
        }
        let mut app = App::default();
        assert_eq!(
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)
            ),
            KeyOutcome::Unchanged
        );
        assert!(!app.quit);

        let mut fixture = Fixture::new(vec![job("E9", 9, 512, Phase::Queued)]);
        fixture.why_fails = true;
        fixture.degraded = false;
        fixture.available = None;
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("refresh with why error");
        assert!(app.why.is_none());
        assert_eq!(app.why_error.as_deref(), Some("synthetic why failure"));
        let text = render_text(&mut app, 90, 24);
        assert!(text.contains("Why unavailable: synthetic why failure"));
        assert!(!text.contains("Degraded: no"));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        let diagnostics = render_text(&mut app, 90, 24);
        assert!(diagnostics.contains("Degraded: no"));
        assert!(diagnostics.contains("Memory available: unknown"));
        assert!(diagnostics.contains("Diagnostics: none"));
        assert!(diagnostics.contains(&format!("Host: {HOST}")));
        assert_eq!(fixture.mutations, 0);
    }

    #[test]
    fn terminal_check_and_formatting_helpers() {
        assert!(terminal_attached(true, true));
        assert!(!terminal_attached(false, true));
        assert!(!terminal_attached(true, false));
        assert!(!terminal_attached(false, false));
        assert_eq!(format_mib(0), "0");
        assert_eq!(format_mib(MIB), "1");
        assert_eq!(format_mib(MIB / 2), "0.5");
        assert_eq!(format_mib(3 * MIB / 2), "1.5");
        assert_eq!(format_mib(64 * MIB), "64");
        assert_eq!(reason_label(Reason::MissingSample), "missing sample");
        assert_eq!(reason_label(Reason::StaleSample), "stale sample");
        assert_eq!(reason_label(Reason::Impossible), "impossible request");
        assert_eq!(reason_label(Reason::Pressure), "memory pressure");
        assert_eq!(reason_label(Reason::BehindHead), "behind queue head");
        assert_eq!(reason_label(Reason::AtCapacity), "active limit reached");
        assert_eq!(
            reason_label(Reason::InsufficientMemory),
            "insufficient memory"
        );
        assert_eq!(reason_label(Reason::Draining), "draining");
        assert_eq!(short_host(HOST), "01234567…");
        assert_eq!(short_host("connecting"), "connecting");
        assert_eq!(outcome_label(Outcome::Wait), "waiting for admission");
        assert!(!reason_explanation(Reason::StaleSample).is_empty());
        assert_eq!(format_gib(0), "0.00");
        assert_eq!(format_gib(GIB), "1.00");
        assert_eq!(format_gib(512 * MIB), "0.50");
        assert_eq!(format_gib(7980 * MIB), "7.79");
        assert_eq!(format_gib(11671 * MIB), "11.40");
        assert_eq!(phase_display(&Phase::Running), "● running");
        assert_eq!(phase_display(&Phase::Queued), "○ queued");
        assert_eq!(phase_display(&Phase::Uncertain), "◐ uncertain");
        assert_eq!(phase_display(&Phase::Finished(0)), "✓ done 0");
        assert_eq!(phase_display(&Phase::Cancelled), "× cancelled");
        assert_eq!(phase_display(&Phase::Rejected), "! rejected");
        let half = Metrics {
            available: Some(8 * MIB),
            total_bytes: Some(16 * MIB),
            ..Metrics::default()
        };
        assert_eq!(memory_bar_fill(half, 20), 10);
        assert_eq!(memory_bar_fill(half, 7), 3);
        assert_eq!(memory_bar_fill(Metrics::default(), 20), 0);
        let zero_total = Metrics {
            available: Some(8 * MIB),
            total_bytes: Some(0),
            ..Metrics::default()
        };
        assert_eq!(memory_bar_fill(zero_total, 20), 0);
    }

    #[test]
    fn demo_snapshot_is_branded_deterministic_and_shows_history() {
        let wide = snapshot(120, 36).expect("synthetic snapshot");
        assert_eq!(wide.lines().count(), 36);
        assert_eq!(wide, snapshot(120, 36).expect("repeat snapshot"));
        assert!(wide.contains("▂▄▆█"));
        assert!(wide.contains("Puffkip"));
        assert!(wide.contains("control room"));
        assert!(wide.contains("DEMO · synthetic"));
        assert!(wide.contains("a17c9e42"));
        assert!(!wide.contains(DEMO_HOST));
        assert!(wide.contains("▲ accepting"));
        assert!(wide.contains("● 1 running"));
        assert!(wide.contains("○ 2 queued"));
        assert!(wide.contains("◐ 1 uncertain"));
        assert!(wide.contains("Active"));
        assert!(wide.contains("Queue"));
        assert!(wide.contains("Recent"));
        assert!(wide.contains("Vitals"));
        assert!(wide.contains("Degraded"));
        assert!(wide.contains("Memory"));
        assert!(wide.contains("7.79 / 11.40 GiB"));
        assert!(wide.contains("2.00 GiB margin"));
        assert!(wide.contains("History"));
        assert!(wide.contains("6.46–8.20 GiB · 14 samples"));
        assert!(wide.contains('█'));
        assert!(wide.contains('░'));
        assert!(wide.contains("Pressure"));
        assert!(wide.contains("Pressure   ████▂▂▂▂▂▂▂▂██"));
        assert!(wide.contains("closed · 6 closed / 14 samples"));
        assert!(wide.contains("age 12 ms"));
        assert!(wide.contains("build-web"));
        assert!(wide.contains("typecheck"));
        assert!(wide.contains("vitest"));
        assert!(wide.contains("docker-compose"));
        assert!(wide.contains("package"));
        assert!(wide.contains("● running"));
        assert!(wide.contains("○ queued"));
        assert!(wide.contains("◐ uncertain"));
        assert!(wide.contains("✓ done 0"));
        assert!(wide.contains("Job: typecheck"));
        assert!(wide.contains("Ticket: 2   Status: ○ queued"));
        assert!(wide.contains("Reservation: 5120 MiB"));
        assert!(wide.contains("Blockers: memory pressure, insufficient memory"));
        assert!(!wide.contains("behind queue head"));
        assert!(wide.contains("pressure closed to new work"));
        assert!(wide.contains("free memory below reservation"));
        assert!(wide.contains("Budget: 2048 MiB"));
        assert!(wide.contains("Pending growth: 512 MiB"));
        assert!(wide.contains("d diagnostics"));
        assert!(wide.contains("? help"));
        assert!(wide.contains("q quit"));
        assert!(wide.contains("read-only"));
        assert!(!wide.contains("bytes)"));
        assert!(!wide.contains("sample_stale"));
        assert!(!wide.contains("total_bytes="));
        assert!(!wide.contains("pressure=closed"));
        assert!(!wide.contains("Degraded: yes"));
        assert!(!wide.contains("Host: a17c9e42d1b84f06a17c9e42d1b84f06"));

        let compact = snapshot(80, 24).expect("compact snapshot");
        assert_eq!(compact.lines().count(), 24);
        assert!(compact.contains("▂▄▆█"));
        assert!(compact.contains("Puffkip"));
        assert!(compact.contains("DEMO"));
        assert!(compact.contains("a17c9e42"));
        assert!(!compact.contains(DEMO_HOST));
        assert!(compact.contains("▲ accepting"));
        assert!(compact.contains("Vitals"));
        assert!(compact.contains("7.79 / 11.40 GiB"));
        assert!(compact.contains("Pressure"));
        assert!(compact.contains("age 12 ms"));
        assert!(compact.contains("build-web"));
        assert!(compact.contains("typecheck"));
        assert!(compact.contains("vitest"));
        assert!(compact.contains("docker-compose"));
        assert!(compact.contains("package"));
        assert!(compact.contains("Job: typecheck"));
        assert!(compact.contains("Blockers:"));
        assert!(compact.contains("memory pressure"));
        assert!(compact.contains("insufficient memory"));
        assert!(compact.contains("Selected job"));
        assert!(compact.contains("d diagnostics"));
        assert!(compact.contains("? help"));
        assert!(!compact.contains("sample_stale"));
        assert!(!compact.contains("total_bytes="));
        assert_eq!(snapshot(0, 0).expect("empty snapshot"), "");
    }

    #[test]
    fn demo_sequence_is_deterministic_and_preserves_selection() {
        let frames: Vec<DemoFrame> = (0..4).map(demo_frame).collect();
        assert_eq!(frames[0].history.len(), 12);
        assert_eq!(frames[1].history.len(), 13);
        assert_eq!(frames[2].history.len(), 14);
        assert!(!frames[0].pressure_closed);
        assert!(frames[2].pressure_closed);
        assert!(frames[2].degraded);
        assert!(!frames[3].pressure_closed);
        assert_eq!(frames[2].history.len(), 14);
        for (scene, frame) in frames.iter().enumerate() {
            let mut queued: Vec<&Job> = frame
                .jobs
                .iter()
                .filter(|job| matches!(job.phase, Phase::Queued))
                .collect();
            queued.sort_by_key(|job| job.ticket);
            for (index, job) in queued.iter().enumerate() {
                let decision = frame
                    .decisions
                    .iter()
                    .find(|pair| pair.0.as_str() == job.id.as_str())
                    .and_then(|pair| pair.1.as_ref());
                if let Some(decision) = decision {
                    assert_eq!(
                        decision.reasons.contains(&Reason::InsufficientMemory),
                        decision.budget < job.bytes
                    );
                    if index == 0 {
                        assert!(
                            !decision.reasons.contains(&Reason::BehindHead),
                            "queue head {} in scene {scene} cannot be behind itself",
                            job.id
                        );
                    } else {
                        assert!(
                            decision.reasons.contains(&Reason::BehindHead),
                            "non-head {} in scene {scene} should show BehindHead",
                            job.id
                        );
                    }
                }
            }
        }

        let mut app = App::new(Theme::plain());
        app.demo = true;
        let mut source = DemoSource::new();
        source.refresh(&mut app).expect("demo frame 0");
        assert_eq!(app.selected, Some(1));
        assert_eq!(
            app.why.as_ref().map(|w| w.job.id.as_str()),
            Some("typecheck")
        );
        assert_eq!(app.history.len(), 12);
        source.refresh(&mut app).expect("demo frame 1");
        assert_eq!(app.history.len(), 13);
        assert_eq!(app.selected, Some(1));
        let _ = handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.selected, Some(2));
        source.refresh_why(&mut app).expect("demo why");
        assert_eq!(app.why.as_ref().map(|w| w.job.id.as_str()), Some("vitest"));
        source.refresh(&mut app).expect("demo frame 2");
        assert_eq!(app.selected, Some(2));
        assert_eq!(app.metrics.pressure_closed, Some(true));
        assert_eq!(app.metrics.sample_age, Some(12));
        assert_eq!(app.status.as_ref().map(|s| s.jobs.len()), Some(5));
    }

    #[test]
    fn fish_tracks_real_signals_and_demo_cycle() {
        let mut app = App::new(Theme::plain());
        let mut source = DemoSource::new();
        for expected in [
            Mood::Swimming,
            Mood::Puffy,
            Mood::Alert,
            Mood::Recovering,
            Mood::Drain,
            Mood::Idle,
        ] {
            source.refresh(&mut app).unwrap();
            assert_eq!(mood(&app).0, expected);
            let history = app.history.clone();
            for w in [48, 80, 104, 120] {
                let frame = render_text(&mut app, w, 24);
                if w >= 80 {
                    assert!(frame.contains(mood(&app).1));
                }
            }
            assert_eq!(app.history, history);
        }
        app.metrics.pressure_closed = None;
        assert_eq!(mood(&app).0, Mood::Alert);
        app.metrics.pressure_closed = Some(true);
        assert_eq!(mood(&app).0, Mood::Puffy);
        app.status
            .as_mut()
            .unwrap()
            .jobs
            .push(job("waiting", 1, 100, Phase::Queued));
        assert_eq!(mood(&app).0, Mood::Alert);
        app.status.as_mut().unwrap().draining = true;
        assert_eq!(mood(&app).0, Mood::Drain);
    }

    #[test]
    fn header_uses_terminal_cells_and_age_requires_explicit_evidence() {
        let mut app = App::new(Theme::plain());
        for width in [80, 104, 120] {
            for demo in [false, true] {
                app.demo = demo;
                let line = header_brand_line(&app, width);
                assert_eq!(line.width(), usize::from(width));
                assert!(line.to_string().ends_with(if demo {
                    "DEMO · synthetic"
                } else {
                    "READ-ONLY"
                }));
            }
        }
        assert_eq!(
            Metrics::from_diagnostics(None, &["sample_ms=0".into()]).sample_age,
            None
        );
        assert_eq!(sample_count(1), "1 sample");
        assert!(!snapshot(80, 24).unwrap().contains("SELECTED JOB"));
    }

    #[test]
    fn diagnostics_view_exposes_doctor_details_hidden_from_main() {
        let mut app = App::new(Theme::plain());
        app.demo = true;
        let mut source = DemoSource::new();
        source
            .load(DEMO_SNAPSHOT_SCENE, &mut app)
            .expect("demo state");
        let main = render_text(&mut app, 120, 36);
        assert!(!main.contains(DEMO_HOST));
        assert!(!main.contains("sample_stale"));
        assert!(!main.contains("total_bytes="));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        let diagnostics = render_text(&mut app, 120, 36);
        assert!(diagnostics.contains("Diagnostics"));
        assert!(diagnostics.contains(&format!("Host: {DEMO_HOST}")));
        assert!(diagnostics.contains("Degraded: yes"));
        assert!(diagnostics.contains("Memory available: 7980 MiB"));
        assert!(diagnostics.contains("Total memory: 11671 MiB"));
        assert!(diagnostics.contains("Protected margin: 2048 MiB"));
        assert!(diagnostics.contains("Pressure: closed"));
        assert!(diagnostics.contains("Sample age: 12 ms"));
        assert!(diagnostics.contains("RAW DIAGNOSTICS"));
        assert!(diagnostics.contains("- sample_stale"));
        assert!(diagnostics.contains("- protected=2048 MiB"));
        assert!(diagnostics.contains("- pressure=closed"));
        assert!(diagnostics.contains("- sample_ms=160"));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        assert!(!app.diagnostics);
    }

    #[test]
    fn doctor_diagnostics_parse_metrics_and_history_is_bounded() {
        let metrics = Metrics::from_diagnostics(
            Some(7980 * MIB),
            &[
                "sample_stale".to_owned(),
                format!("total_bytes={}", 11671 * MIB),
                "protected=2048 MiB".to_owned(),
                "pressure=closed".to_owned(),
                "sample_ms=184".to_owned(),
                "sample_age=9 ms".to_owned(),
            ],
        );
        assert_eq!(metrics.available, Some(7980 * MIB));
        assert_eq!(metrics.total_bytes, Some(11671 * MIB));
        assert_eq!(metrics.protected_mib, Some(2048));
        assert_eq!(metrics.pressure_closed, Some(true));
        assert_eq!(metrics.sample_age, Some(9));
        let open = Metrics::from_diagnostics(
            None,
            &["pressure=open".to_owned(), "protected=512 MiB".to_owned()],
        );
        assert_eq!(open.pressure_closed, Some(false));
        assert_eq!(open.protected_mib, Some(512));
        assert_eq!(open.total_bytes, None);

        let mut fixture = rich_fixture();
        fixture.diagnostics.push("pressure=open".to_owned());
        let mut app = App::default();
        for _ in 0..(HISTORY_LIMIT + 5) {
            run_refresh(&mut app, &mut fixture).expect("bounded refresh");
        }
        assert_eq!(app.history.len(), HISTORY_LIMIT);
        assert!(app.history.iter().all(
            |point| point.available == Some(8394 * MIB) && point.pressure_closed == Some(false)
        ));

        fixture.available = None;
        fixture.diagnostics.clear();
        run_refresh(&mut app, &mut fixture).expect("missing sample refresh");
        assert_eq!(app.history.len(), HISTORY_LIMIT);
        assert_eq!(app.metrics.available, None);
        assert_eq!(app.metrics.pressure_closed, None);
    }

    #[test]
    fn help_shortcuts_no_color_and_navigation_work() {
        assert!(color_enabled(None));
        assert!(color_enabled(Some(OsStr::new(""))));
        assert!(!color_enabled(Some(OsStr::new("1"))));
        let plain = Theme::plain();
        assert_eq!(plain.cyan(), Style::default());
        assert_eq!(plain.mint(), Style::default());
        assert_eq!(plain.amber(), Style::default());
        assert_eq!(
            plain.selected(),
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        );
        assert_eq!(plain.border(), Style::default());
        assert_eq!(plain.selected().bg, None);
        assert_eq!(CYAN, Color::Rgb(100, 206, 231));
        assert_eq!(MINT, Color::Rgb(105, 223, 179));
        assert_eq!(AMBER, Color::Rgb(244, 188, 107));
        assert_eq!(SLATE, Color::Rgb(92, 118, 148));
        assert_eq!(PETROL, Color::Rgb(16, 54, 72));
        let color = Theme::default();
        assert_eq!(color.cyan().fg, Some(CYAN));
        assert_eq!(color.mint().fg, Some(MINT));
        assert_eq!(color.amber().fg, Some(AMBER));
        assert_eq!(color.border().fg, Some(SLATE));
        assert_eq!(color.selected().bg, Some(PETROL));
        assert_eq!(color.selected().fg, Some(INK));

        let mut fixture = rich_fixture();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("refresh");
        let outcome = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
        );
        assert_eq!(outcome, KeyOutcome::Unchanged);
        assert!(app.help);
        let help = render_text(&mut app, 80, 24);
        assert!(help.contains("NAVIGATION"));
        assert!(help.contains("STATUS LEGEND"));
        assert!(help.contains("full host, raw doctor"));
        assert!(help.contains("? or h  toggle help"));
        assert!(!help.contains("READ-ONLY & PRIVACY"));
        for _ in 0..20 {
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            );
            let _ = render_text(&mut app, 80, 24);
        }
        assert!(app.help_scroll > 0);
        let bottom = render_text(&mut app, 80, 24);
        assert!(bottom.contains("READ-ONLY & PRIVACY"));
        assert!(bottom.contains("NO_COLOR"));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        );
        assert!(!app.help);

        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
            KeyOutcome::SelectionChanged
        );
        assert_eq!(app.selected, Some(3));
        run_refresh_why(&mut app, &mut fixture).expect("why end");
        assert_eq!(
            handle_key(&mut app, KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            KeyOutcome::SelectionChanged
        );
        assert_eq!(app.selected, Some(0));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        );
        assert_eq!(app.selected, Some(1));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        );
        assert_eq!(app.selected, Some(0));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        );
        assert_eq!(app.selected, Some(0));
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE),
        );
        assert_eq!(app.selected, Some(3));

        let plain_app_text = render_text(&mut app, 120, 36);
        assert!(plain_app_text.contains("Puffkip"));
        assert!(plain_app_text.contains('▁') || plain_app_text.contains('█'));
    }

    #[test]
    fn integrations_overview_loads_on_keypress_only_and_is_path_free() {
        fn no_load() -> io::Result<Vec<String>> {
            panic!("coverage must load only when opening the overview");
        }

        let temp = tempfile::tempdir().expect("synthetic temporary directory");
        let coverage_path = temp.path().join("coverage.txt");
        let mut lines = vec![
            "Shell adapters: installed".to_owned(),
            "MCP server: configured".to_owned(),
            "Agent skill: missing".to_owned(),
            "User service: not installed".to_owned(),
        ];
        for index in 0..18 {
            lines.push(format!("Adapter {index:02}: status line {index:02}"));
        }
        std::fs::write(&coverage_path, lines.join("\n")).expect("synthetic coverage fixture");
        let hidden_path = temp.path().to_string_lossy().into_owned();

        let mut fixture = rich_fixture();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("synthetic refresh");
        let requests_before = fixture.requests.clone();
        let mut loads = 0usize;
        let outcome = handle_key_with_coverage(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            || {
                loads += 1;
                let text = std::fs::read_to_string(&coverage_path)?;
                Ok(text.lines().map(str::to_owned).collect())
            },
        );
        assert_eq!(outcome, KeyOutcome::Unchanged);
        assert_eq!(loads, 1);
        assert!(app.integrations);
        assert_eq!(fixture.requests, requests_before);
        assert_eq!(fixture.mutations, 0);

        let text = render_text(&mut app, 100, 28);
        assert!(text.contains("Integrations"));
        assert!(text.contains("read-only coverage"));
        assert!(text.contains("COVERAGE"));
        assert!(text.contains("Shell adapters: installed"));
        assert!(text.contains("MCP server: configured"));
        assert!(text.contains("Agent skill: missing"));
        assert!(text.contains("i close overview"));
        assert!(!text.contains("coverage.txt"));
        assert!(!text.contains(&hidden_path));

        for _ in 0..12 {
            assert_eq!(
                handle_key_with_coverage(
                    &mut app,
                    KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                    no_load,
                ),
                KeyOutcome::Unchanged
            );
            let _ = render_text(&mut app, 100, 28);
        }
        assert!(app.integrations_scroll > 0);
        let scrolled = render_text(&mut app, 100, 28);
        assert!(scrolled.contains("Adapter 17: status line 17"));
        let scrolled_to = app.integrations_scroll;
        handle_key_with_coverage(
            &mut app,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            no_load,
        );
        assert!(app.integrations_scroll < scrolled_to);
        assert_eq!(
            handle_key_with_coverage(
                &mut app,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                no_load,
            ),
            KeyOutcome::SelectionChanged
        );
        assert_eq!(app.selected, Some(1));
        assert_eq!(fixture.mutations, 0);

        let outcome = handle_key_with_coverage(
            &mut app,
            KeyEvent::new(KeyCode::Char('I'), KeyModifiers::NONE),
            no_load,
        );
        assert_eq!(outcome, KeyOutcome::Unchanged);
        assert!(!app.integrations);
        let main = render_text(&mut app, 100, 28);
        assert!(!main.contains("COVERAGE"));
        assert!(main.contains("Selected job"));
    }

    #[test]
    fn integrations_overview_demo_error_and_empty_status_are_safe() {
        fn live_forbidden() -> io::Result<Vec<String>> {
            panic!("demo must not read live integrations");
        }

        let mut demo_app = App::new(Theme::plain());
        demo_app.demo = true;
        let mut source = DemoSource::new();
        source
            .load(DEMO_SNAPSHOT_SCENE, &mut demo_app)
            .expect("demo state");
        handle_key_with_coverage(
            &mut demo_app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            live_forbidden,
        );
        assert!(demo_app.integrations);
        let demo_text = render_text(&mut demo_app, 100, 28);
        assert!(demo_text.contains("DEMO · synthetic integration status"));
        assert!(demo_text.contains("no live configuration was read"));
        assert!(demo_text.contains("Shell adapters · installed (synthetic)"));
        assert!(!demo_text.contains(DEMO_HOST));

        let temp = tempfile::tempdir().expect("synthetic temporary directory");
        let temp_path = temp.path().to_string_lossy().into_owned();
        let hidden = temp
            .path()
            .join("missing-coverage")
            .to_string_lossy()
            .into_owned();
        let mut app = App::default();
        handle_key_with_coverage(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            || {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("unable to read {hidden}"),
                ))
            },
        );
        assert!(app.integrations);
        assert!(app.integrations_error);
        let error_text = render_text(&mut app, 100, 28);
        assert!(error_text.contains("Integration status is unavailable right now."));
        assert!(!error_text.contains("missing-coverage"));
        assert!(!error_text.contains("unable to read"));
        assert!(!error_text.contains(&temp_path));

        handle_key_with_coverage(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            || -> io::Result<Vec<String>> { panic!("closing must not reload") },
        );
        assert!(!app.integrations);
        handle_key_with_coverage(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            || -> io::Result<Vec<String>> { Ok(Vec::new()) },
        );
        let empty_text = render_text(&mut app, 100, 28);
        assert!(empty_text.contains("No integration status reported."));
        assert!(!app.integrations_error);
    }

    #[test]
    fn integrations_shortcut_appears_in_help_footer_and_navigation() {
        let mut fixture = rich_fixture();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("synthetic refresh");
        let main = render_text(&mut app, 120, 30);
        assert!(main.contains("i integrations"));
        assert!(main.contains("d diagnostics"));
        assert!(main.contains("? help"));
        assert!(main.contains("read-only"));

        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
        );
        let help = render_text(&mut app, 120, 36);
        assert!(help.contains("NAVIGATION"));
        assert!(help.contains("integrations overview"));
        assert!(help.contains("nothing is installed or changed"));
        assert!(help.contains("? or h  toggle help"));
        for _ in 0..10 {
            handle_key(
                &mut app,
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            );
            let _ = render_text(&mut app, 120, 36);
        }
        let bottom = render_text(&mut app, 120, 36);
        assert!(bottom.contains("READ-ONLY & PRIVACY"));
        assert!(bottom.contains("only when i is pressed"));
    }
}
