//! Read-only terminal dashboard for one pinned Esclusa host.

use std::{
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
    backend::CrosstermBackend,
    layout::{Constraint, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap},
};

use crate::{
    policy::{Decision, Reason},
    protocol::{Job, Phase, Reply, Request, Response},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const MIB: u64 = 1024 * 1024;
const DETAIL_STEP: i32 = 3;

/// Run the interactive read-only dashboard against the caller's query function.
pub fn run(mut query: impl FnMut(Request) -> io::Result<Response>) -> io::Result<()> {
    if !terminal_attached(io::stdin().is_terminal(), io::stdout().is_terminal()) {
        return Err(io::Error::other(
            "dashboard requires an interactive terminal",
        ));
    }
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    let mut app = App::default();
    let mut next_refresh = Instant::now();
    loop {
        if Instant::now() >= next_refresh {
            refresh(&mut app, &mut query)?;
            next_refresh = Instant::now() + REFRESH_INTERVAL;
        }
        terminal.draw(|frame| render(frame, &mut app))?;
        if app.quit {
            break;
        }
        let timeout = next_refresh.saturating_duration_since(Instant::now());
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if is_action_key(&key) => match handle_key(&mut app, key) {
                    KeyOutcome::Quit => break,
                    KeyOutcome::SelectionChanged => refresh_why(&mut app, &mut query)?,
                    KeyOutcome::Unchanged => {}
                },
                _ => {}
            }
        }
    }
    Ok(())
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

#[derive(Clone, Debug)]
struct WhyView {
    id: String,
    job: Job,
    decision: Option<Decision>,
}

#[derive(Default)]
struct App {
    pinned_host: Option<String>,
    status: Option<StatusView>,
    doctor: Option<DoctorView>,
    selected: Option<usize>,
    why: Option<WhyView>,
    why_error: Option<String>,
    list_scroll: usize,
    detail_scroll: u16,
    detail_max_scroll: u16,
    quit: bool,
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
        KeyCode::Up => move_selection(app, -1),
        KeyCode::Down => move_selection(app, 1),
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

fn move_selection(app: &mut App, delta: i32) -> KeyOutcome {
    let Some(count) = app.status.as_ref().map(|status| status.jobs.len()) else {
        return KeyOutcome::Unchanged;
    };
    if count == 0 {
        return KeyOutcome::Unchanged;
    }
    let current = app.selected.unwrap_or(0).min(count - 1) as i32;
    let next = (current + delta).clamp(0, count as i32 - 1) as usize;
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
    let requested = (i32::from(app.detail_scroll) + delta).max(0);
    app.detail_scroll = requested.min(i32::from(app.detail_max_scroll)) as u16;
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

    let previous_id = app.selected.and_then(|index| {
        app.status
            .as_ref()
            .and_then(|status| status.jobs.get(index))
            .map(|job| job.id.clone())
    });
    let selected = previous_id
        .and_then(|id| jobs.iter().position(|job| job.id == id))
        .or_else(|| (!jobs.is_empty()).then_some(0));
    let (why, why_error) = match selected.and_then(|index| jobs.get(index)) {
        Some(job) => fetch_why(&job.id, &expected_host, query)?,
        None => (None, None),
    };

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
    app.selected = selected;
    app.why = why;
    app.why_error = why_error;
    Ok(())
}

fn refresh_why(
    app: &mut App,
    query: &mut impl FnMut(Request) -> io::Result<Response>,
) -> io::Result<()> {
    let Some(expected_host) = app.pinned_host.clone() else {
        return Ok(());
    };
    let selected_id = app
        .selected
        .and_then(|index| app.status.as_ref()?.jobs.get(index))
        .map(|job| job.id.clone());
    let Some(id) = selected_id else {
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

fn render(frame: &mut ratatui::Frame<'_>, app: &mut App) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    if area.width < 36 || area.height < 8 {
        render_tiny(frame, app, area);
        return;
    }
    let header_content = header_lines(app, area.width);
    let footer_h = 1u16;
    let max_header = area.height.saturating_sub(footer_h + 2).max(1);
    let header_h = (header_content.len() as u16).min(max_header);
    let body_h = area.height.saturating_sub(header_h + footer_h);
    let header_area = Rect::new(area.x, area.y, area.width, header_h);
    let body_area = Rect::new(area.x, area.y + header_h, area.width, body_h);
    let footer_area = Rect::new(area.x, area.y + header_h + body_h, area.width, footer_h);
    if header_h > 0 {
        frame.render_widget(Paragraph::new(header_content), header_area);
    }
    if body_h > 0 {
        if area.width >= 76 && body_h >= 8 {
            let left_w = ((u32::from(area.width) * 42) / 100) as u16;
            let left_w = left_w.clamp(30, area.width - 34);
            let jobs_area = Rect::new(body_area.x, body_area.y, left_w, body_h);
            let details_area = Rect::new(
                body_area.x + left_w,
                body_area.y,
                area.width - left_w,
                body_h,
            );
            render_jobs(frame, app, jobs_area);
            render_details(frame, app, details_area);
        } else {
            let jobs_h = if body_h >= 16 {
                ((u32::from(body_h) * 38) / 100) as u16
            } else if body_h >= 9 {
                body_h / 3
            } else {
                body_h / 2
            };
            let jobs_h = if body_h <= 1 {
                body_h
            } else {
                jobs_h.clamp(1, body_h - 1)
            };
            let jobs_area = Rect::new(body_area.x, body_area.y, area.width, jobs_h);
            let details_area = Rect::new(
                body_area.x,
                body_area.y + jobs_h,
                area.width,
                body_h - jobs_h,
            );
            render_jobs(frame, app, jobs_area);
            if details_area.height > 0 {
                render_details(frame, app, details_area);
            }
        }
    }
    let footer = Paragraph::new(footer_text(area.width).to_owned())
        .style(Style::default().fg(Color::DarkGray));
    frame.render_widget(footer, footer_area);
}

fn header_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let host = app.pinned_host.as_deref().unwrap_or("connecting");
    let (draining, active, queued, uncertain, total) = summary(app);
    let drain = if draining { "draining" } else { "accepting" };
    let host_with_label = format!("Host {host}");
    let drain_text = format!("Drain: {drain}");
    let stats_single =
        format!("active {active}  queued {queued}  uncertain {uncertain}  total {total}");
    let mut lines = Vec::new();
    let available = usize::from(width);
    if available >= host_with_label.chars().count() + 3 + drain_text.chars().count() {
        lines.push(Line::from(vec![
            Span::styled("Host ", label_style()),
            Span::styled(host.to_owned(), host_style()),
            Span::raw("   "),
            Span::styled(drain_text, drain_style(draining)),
        ]));
        lines.push(Line::from(stats_single));
        return lines;
    }
    if available >= host_with_label.chars().count() {
        lines.push(Line::from(vec![
            Span::styled("Host ", label_style()),
            Span::styled(host.to_owned(), host_style()),
        ]));
    } else if available >= host.chars().count() {
        lines.push(Line::from(Span::styled(host.to_owned(), host_style())));
    } else {
        let mut chunk = String::new();
        for ch in host.chars() {
            chunk.push(ch);
            if chunk.chars().count() == available.max(1) {
                lines.push(Line::from(Span::styled(
                    std::mem::take(&mut chunk),
                    host_style(),
                )));
            }
        }
        if !chunk.is_empty() {
            lines.push(Line::from(Span::styled(chunk, host_style())));
        }
    }
    lines.push(Line::from(Span::styled(drain_text, drain_style(draining))));
    if available >= stats_single.chars().count() {
        lines.push(Line::from(stats_single));
    } else {
        lines.push(Line::from(format!("active {active}  queued {queued}")));
        lines.push(Line::from(format!("uncertain {uncertain}  total {total}")));
    }
    lines
}

fn footer_text(width: u16) -> &'static str {
    if width >= 64 {
        "Up/Down select | PgUp/PgDn scroll | q/Esc/Ctrl-C quit | read-only | refresh 1s"
    } else {
        "Up/Down  PgUp/Dn  q  read-only"
    }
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

fn render_tiny(frame: &mut ratatui::Frame<'_>, app: &App, area: Rect) {
    let host = app.pinned_host.as_deref().unwrap_or("connecting");
    let mut lines = Vec::new();
    if usize::from(area.width) >= host.chars().count() + 8 {
        lines.push(Line::from(Span::styled(
            format!("Esclusa {host}"),
            host_style(),
        )));
    } else {
        lines.push(Line::from(Span::styled(host.to_owned(), host_style())));
    }
    let (draining, active, queued, uncertain, total) = summary(app);
    let drain = if draining { "draining" } else { "accepting" };
    lines.push(Line::from(Span::styled(
        format!("Drain: {drain}  active {active}"),
        drain_style(draining),
    )));
    lines.push(Line::from(format!(
        "queued {queued}  uncertain {uncertain}  total {total}"
    )));
    if let Some(why) = &app.why {
        lines.push(Line::from(format!(
            "Job {} t{} {}MiB {}",
            why.job.id,
            why.job.ticket,
            format_mib(why.job.bytes),
            phase_label(&why.job.phase)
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
            "Job {} t{} {}MiB {}",
            job.id,
            job.ticket,
            format_mib(job.bytes),
            phase_label(&job.phase)
        )));
    }
    if let Some(doctor) = &app.doctor {
        let degraded = if doctor.degraded { "yes" } else { "no" };
        let memory = match doctor.available {
            Some(bytes) => format!("{} MiB", format_mib(bytes)),
            None => "unknown".to_owned(),
        };
        lines.push(Line::from(format!(
            "Doctor degraded {degraded} memory {memory}"
        )));
        for diagnostic in doctor.diagnostics.iter().take(2) {
            lines.push(Line::from(format!("- {diagnostic}")));
        }
    }
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

fn render_jobs(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let (count, total) = app
        .status
        .as_ref()
        .map_or((0, 0), |status| (status.jobs.len(), status.total));
    let title = if app.status.is_some() {
        format!(" Jobs ({count}/{total}) ")
    } else {
        " Jobs ".to_owned()
    };
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if app.status.is_none() {
        frame.render_widget(Paragraph::new("Waiting for status..."), inner);
        return;
    }
    let show_header = inner.height >= 2;
    let rows_capacity = if show_header {
        usize::from(inner.height - 1)
    } else {
        usize::from(inner.height)
    };
    adjust_list_scroll(app, count, rows_capacity);
    let start = app.list_scroll.min(count);
    let selected = app.selected;
    let Some(status) = &app.status else {
        return;
    };
    if status.jobs.is_empty() {
        frame.render_widget(Paragraph::new("No jobs."), inner);
        return;
    }
    let end = (start + rows_capacity).min(status.jobs.len());
    let visible = &status.jobs[start..end];
    if inner.width >= 38 {
        let rows = visible.iter().enumerate().map(|(offset, job)| {
            let index = start + offset;
            let style = if selected == Some(index) {
                selected_style()
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(job.ticket.to_string()),
                Cell::from(job.id.clone()),
                Cell::from(format_mib(job.bytes)),
                Cell::from(phase_label(&job.phase)),
            ])
            .style(style)
        });
        let widths = [
            Constraint::Length(6),
            Constraint::Min(8),
            Constraint::Length(8),
            Constraint::Length(12),
        ];
        let mut table = Table::new(rows, widths).column_spacing(1);
        if show_header {
            let header = Row::new(vec![
                Cell::from("Ticket"),
                Cell::from("Job"),
                Cell::from("MiB"),
                Cell::from("Phase"),
            ])
            .style(header_style());
            table = table.header(header);
        }
        frame.render_widget(table, inner);
    } else {
        let mut lines = Vec::new();
        if show_header {
            lines.push(Line::from(Span::styled(
                "Tkt Job MiB Phase",
                header_style(),
            )));
        }
        for (offset, job) in visible.iter().enumerate() {
            let index = start + offset;
            let style = if selected == Some(index) {
                selected_style()
            } else {
                Style::default()
            };
            let text = format!(
                "#{} {} {}MiB {}",
                job.ticket,
                job.id,
                format_mib(job.bytes),
                phase_label(&job.phase)
            );
            lines.push(Line::from(Span::styled(text, style)));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

fn adjust_list_scroll(app: &mut App, count: usize, rows_capacity: usize) {
    if count == 0 {
        app.list_scroll = 0;
        return;
    }
    if rows_capacity == 0 {
        app.list_scroll = app.list_scroll.min(count - 1);
        return;
    }
    let selected = app.selected.unwrap_or(0).min(count - 1);
    let max_scroll = count.saturating_sub(rows_capacity);
    if selected < app.list_scroll {
        app.list_scroll = selected;
    } else if selected >= app.list_scroll + rows_capacity {
        app.list_scroll = selected + 1 - rows_capacity;
    }
    app.list_scroll = app.list_scroll.min(max_scroll);
}

fn render_details(frame: &mut ratatui::Frame<'_>, app: &mut App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bordered = area.width >= 12 && area.height >= 3;
    let inner = if bordered {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(" Details ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let lines = detail_lines(app);
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total_rows = u16::try_from(paragraph.line_count(inner.width)).unwrap_or(u16::MAX);
    let visible = inner.height.max(1);
    let max_scroll = total_rows.saturating_sub(visible);
    app.detail_max_scroll = max_scroll;
    if app.detail_scroll > max_scroll {
        app.detail_scroll = max_scroll;
    }
    let scroll = app.detail_scroll;
    let paragraph = paragraph.scroll((scroll, 0));
    frame.render_widget(paragraph, inner);
}

fn detail_lines(app: &App) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled("SELECTED JOB", heading_style())));
    render_selected_lines(app, &mut lines);
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("DOCTOR", heading_style())));
    match &app.doctor {
        Some(doctor) => {
            let degraded = if doctor.degraded { "yes" } else { "no" };
            let style = if doctor.degraded {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Green)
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
            if doctor.diagnostics.is_empty() {
                lines.push(Line::from("Diagnostics: none"));
            } else {
                lines.push(Line::from("Diagnostics:"));
                for diagnostic in &doctor.diagnostics {
                    lines.push(Line::from(format!("- {diagnostic}")));
                }
            }
        }
        None => lines.push(Line::from("Waiting for doctor...")),
    }
    lines
}

fn render_selected_lines(app: &App, lines: &mut Vec<Line<'static>>) {
    let Some(status) = &app.status else {
        lines.push(Line::from("Waiting for status..."));
        return;
    };
    let Some(index) = app.selected else {
        lines.push(Line::from("No job selected."));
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
        lines.push(Line::from(format!("Job: {}", job.id)));
        lines.push(Line::from(format!(
            "Ticket: {}   Phase: {}",
            job.ticket,
            phase_label(&job.phase)
        )));
        lines.push(Line::from(format!(
            "Memory: {} MiB ({} bytes)",
            format_mib(job.bytes),
            job.bytes
        )));
        match &why.decision {
            Some(decision) => {
                let outcome = format!("{:?}", decision.outcome);
                lines.push(Line::from(format!("Outcome: {outcome}")));
                lines.push(Line::from(format!(
                    "Blockers: {}",
                    decision_blockers(decision)
                )));
                lines.push(Line::from(format!(
                    "Budget: {} MiB",
                    format_mib(decision.budget)
                )));
                lines.push(Line::from(format!(
                    "Pending growth: {} MiB",
                    format_mib(decision.pending_growth)
                )));
            }
            None => lines.push(Line::from(
                "Decision: no admission decision (job is not queued)",
            )),
        }
    } else if let Some(error) = &app.why_error {
        lines.push(Line::from(format!("Job: {}", listed.id)));
        lines.push(Line::from(format!("Why unavailable: {error}")));
    } else {
        lines.push(Line::from("Loading why..."));
        lines.push(Line::from(format!("Job: {}", listed.id)));
        lines.push(Line::from(format!(
            "Ticket: {}   Phase: {}",
            listed.ticket,
            phase_label(&listed.phase)
        )));
        lines.push(Line::from(format!(
            "Memory: {} MiB ({} bytes)",
            format_mib(listed.bytes),
            listed.bytes
        )));
    }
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

fn phase_label(phase: &Phase) -> String {
    match phase {
        Phase::Queued => "queued".to_owned(),
        Phase::Running => "running".to_owned(),
        Phase::Uncertain => "uncertain".to_owned(),
        Phase::Cancelled => "cancelled".to_owned(),
        Phase::Rejected => "rejected".to_owned(),
        Phase::Finished(code) => format!("finished({code})"),
    }
}

fn label_style() -> Style {
    Style::default().fg(Color::DarkGray)
}

fn host_style() -> Style {
    Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD)
}

fn heading_style() -> Style {
    Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD)
}

fn header_style() -> Style {
    Style::default()
        .fg(Color::DarkGray)
        .add_modifier(Modifier::BOLD)
}

fn selected_style() -> Style {
    Style::default()
        .fg(Color::White)
        .bg(Color::DarkGray)
        .add_modifier(Modifier::BOLD)
}

fn drain_style(draining: bool) -> Style {
    if draining {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD)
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
        fixture.diagnostics = vec!["swap_unavailable".to_owned(), "sample_stale".to_owned()];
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

        let text = render_text(&mut app, 110, 30);
        assert!(text.contains(HOST));
        assert!(text.contains("Drain: draining"));
        assert!(text.contains("active 1"));
        assert!(text.contains("queued 1"));
        assert!(text.contains("uncertain 1"));
        assert!(text.contains("total 4"));
        assert!(text.contains("Ticket"));
        assert!(text.contains("E41"));
        assert!(text.contains("6144"));
        assert!(text.contains("running"));
        assert!(text.contains("Degraded: yes"));
        assert!(text.contains("Memory available: 8394 MiB"));
        assert!(text.contains("swap_unavailable"));
        assert!(text.contains("sample_stale"));

        let outcome = handle_key(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(outcome, KeyOutcome::SelectionChanged);
        assert_eq!(app.selected, Some(1));
        assert!(app.why.is_none());
        run_refresh_why(&mut app, &mut fixture).expect("synthetic why refresh");
        assert_eq!(fixture.requests.last(), Some(&"why"));

        let text = render_text(&mut app, 110, 30);
        assert!(text.contains("Job: E42"));
        assert!(text.contains("Blockers: insufficient memory, behind queue head"));
        assert!(text.contains("Budget: 2048 MiB"));
        assert!(text.contains("Pending growth: 512 MiB"));
        assert!(
            fixture
                .requests
                .iter()
                .all(|request| matches!(*request, "status" | "doctor" | "why"))
        );
        assert_eq!(fixture.mutations, 0);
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
                assert!(text.contains(HOST), "host visible at {width}x{height}");
                assert!(text.contains("Drain:"), "drain visible at {width}x{height}");
            }
            if width >= 32 {
                assert!(text.contains("E41"), "job visible at {width}x{height}");
            }
        }
        let mut fixture = rich_fixture();
        let mut app = App::default();
        run_refresh(&mut app, &mut fixture).expect("synthetic refresh");
        let wide = render_text(&mut app, 80, 24);
        assert!(wide.contains(HOST));
        assert!(wide.contains("Drain: draining"));
        assert!(wide.contains("Details"));
        assert!(wide.contains("Degraded: yes"));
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

        let before = render_text(&mut app, 48, 16);
        assert_eq!(app.detail_scroll, 0);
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
        assert!(app.detail_scroll > 0);
        let bottom = render_text(&mut app, 48, 16);
        assert_ne!(before, bottom);
        assert!(bottom.contains("synthetic_diag_15"));
        let scrolled_to = app.detail_scroll;
        handle_key(&mut app, KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert!(app.detail_scroll < scrolled_to);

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
        assert!(text.contains("Degraded: no"));
        assert!(text.contains("Memory available: unknown"));
        assert!(text.contains("Diagnostics: none"));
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
    }
}
