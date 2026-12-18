//! User-scoped launchd (macOS) and systemd user (Linux) service management.
//!
//! The service always runs this user's daemon with an explicit, absolute
//! `PUFFKIP_HOME`. Definitions are written atomically and only when the target
//! is absent or is a previously managed definition for this service. Foreign
//! files, symlinks and unexpected directories are refused.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::brand::{NAME, SERVICE, SLUG, STATE_ENV};

const MAX_DEFINITION_BYTES: u64 = 1024 * 1024;
const MAX_COMMAND_OUTPUT: usize = 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_POLL: Duration = Duration::from_millis(20);
const TEMP_ATTEMPTS: u64 = 100;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// User service actions.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Status,
    Restart,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Launchd,
    Systemd,
}

impl Kind {
    fn current() -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self::Launchd)
        }
        #[cfg(target_os = "linux")]
        {
            Ok(Self::Systemd)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "service management is supported only on macOS and Linux",
            ))
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Launchd => "launchd",
            Self::Systemd => "systemd",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefinitionState {
    Missing,
    Current,
    Outdated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ServiceStatus {
    running: bool,
    detail: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CommandOutcome {
    pub(crate) success: bool,
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

trait Runner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome>;
}

struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
        run_bounded(program, args, COMMAND_TIMEOUT, MAX_COMMAND_OUTPUT)
    }
}

pub(crate) fn run_bounded(
    program: &str,
    args: &[String],
    timeout: Duration,
    max_output: usize,
) -> io::Result<CommandOutcome> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = collect_bounded_output(&mut child, program, timeout, max_output);
    match result {
        Ok((status, stdout, stderr)) => Ok(CommandOutcome {
            success: status.success(),
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
        }),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

fn collect_bounded_output(
    child: &mut Child,
    program: &str,
    timeout: Duration,
    max_output: usize,
) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other(format!("{program}: missing stdout pipe")))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other(format!("{program}: missing stderr pipe")))?;
    set_nonblocking(&stdout)?;
    set_nonblocking(&stderr)?;
    let deadline = Instant::now() + timeout;
    let mut stdout_buffer = Vec::new();
    let mut stderr_buffer = Vec::new();
    let mut stdout_open = true;
    let mut stderr_open = true;
    let mut status: Option<ExitStatus> = None;
    loop {
        if stdout_open {
            read_available(
                &mut stdout,
                &mut stdout_open,
                &mut stdout_buffer,
                max_output,
            )?;
        }
        if stderr_open {
            read_available(
                &mut stderr,
                &mut stderr_open,
                &mut stderr_buffer,
                max_output,
            )?;
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if status.is_some() && !stdout_open && !stderr_open {
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{program} timed out"),
            ));
        }
        let mut poll_fds = Vec::with_capacity(2);
        if stdout_open {
            poll_fds.push(libc::pollfd {
                fd: stdout.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if stderr_open {
            poll_fds.push(libc::pollfd {
                fd: stderr.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if poll_fds.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        } else {
            let remaining = deadline.saturating_duration_since(now);
            let wait_ms = remaining.min(COMMAND_POLL).as_millis().max(1) as libc::c_int;
            // SAFETY: poll reads the live pollfd array for the duration of this call.
            let ready = unsafe {
                libc::poll(
                    poll_fds.as_mut_ptr(),
                    poll_fds.len() as libc::nfds_t,
                    wait_ms,
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    let status = status.ok_or_else(|| io::Error::other(format!("{program}: missing status")))?;
    Ok((status, stdout_buffer, stderr_buffer))
}

fn set_nonblocking<F: AsRawFd>(pipe: &F) -> io::Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: fcntl only reads flags from this owned descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl only updates flags on this owned descriptor.
    let result = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_available<R: Read>(
    pipe: &mut R,
    open: &mut bool,
    buffer: &mut Vec<u8>,
    limit: usize,
) -> io::Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => {
                *open = false;
                return Ok(());
            }
            Ok(count) => {
                if buffer.len().saturating_add(count) > limit {
                    return Err(io::Error::other("command output exceeded limit"));
                }
                buffer.extend_from_slice(&chunk[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

trait Manager {
    fn inspect(&mut self, spec: &Spec) -> io::Result<DefinitionState>;
    fn install(&mut self, spec: &Spec) -> io::Result<()>;
    fn remove(&mut self, spec: &Spec) -> io::Result<()>;
    fn start(&mut self, spec: &Spec) -> io::Result<()>;
    fn stop(&mut self, spec: &Spec) -> io::Result<()>;
    fn restart(&mut self, spec: &Spec) -> io::Result<()>;
    fn status(&mut self, spec: &Spec) -> io::Result<ServiceStatus>;
}

#[derive(Clone, Debug)]
struct Spec {
    kind: Kind,
    home: PathBuf,
    definition_path: PathBuf,
    content: String,
    binary: PathBuf,
    state_home: PathBuf,
    uid: u32,
}

impl Spec {
    fn build(
        kind: Kind,
        home: PathBuf,
        state_home: PathBuf,
        current_exe: PathBuf,
        uid: u32,
    ) -> io::Result<Self> {
        validate_identifier(SLUG, "slug")?;
        validate_identifier(SERVICE, "service")?;
        require_absolute(&home, "HOME")?;
        require_absolute(&state_home, "PUFFKIP_HOME")?;
        require_absolute(&current_exe, "current executable")?;
        path_text(&home)?;
        path_text(&state_home)?;
        path_text(&current_exe)?;

        let binary = resolve_binary(&home, &current_exe)?;
        Self::with_binary(kind, home, state_home, binary, uid)
    }

    fn build_stable(kind: Kind, home: PathBuf, state_home: PathBuf, uid: u32) -> io::Result<Self> {
        validate_identifier(SLUG, "slug")?;
        validate_identifier(SERVICE, "service")?;
        require_absolute(&home, "HOME")?;
        require_absolute(&state_home, "PUFFKIP_HOME")?;
        path_text(&home)?;
        path_text(&state_home)?;
        let binary = stable_binary_path(&home);
        Self::with_binary(kind, home, state_home, binary, uid)
    }

    fn with_binary(
        kind: Kind,
        home: PathBuf,
        state_home: PathBuf,
        binary: PathBuf,
        uid: u32,
    ) -> io::Result<Self> {
        require_absolute(&binary, "service executable")?;
        let binary_text = path_text(&binary)?.to_string();
        let state_text = path_text(&state_home)?.to_string();

        let (definition_path, content) = match kind {
            Kind::Launchd => {
                let path = home
                    .join("Library")
                    .join("LaunchAgents")
                    .join(format!("{SERVICE}.plist"));
                path_text(&path)?;
                let content = launchd_definition(&binary_text, &state_text)?;
                (path, content)
            }
            Kind::Systemd => {
                let path = home
                    .join(".config")
                    .join("systemd")
                    .join("user")
                    .join(format!("{SERVICE}.service"));
                path_text(&path)?;
                let content = systemd_definition(&binary_text, &state_text)?;
                (path, content)
            }
        };

        Ok(Self {
            kind,
            home,
            definition_path,
            content,
            binary,
            state_home,
            uid,
        })
    }

    fn launchd_domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    fn launchd_target(&self) -> String {
        format!("gui/{}/{SERVICE}", self.uid)
    }

    fn systemd_unit(&self) -> String {
        format!("{SERVICE}.service")
    }
}

struct SystemManager<'a> {
    kind: Kind,
    runner: &'a mut dyn Runner,
}

impl<'a> SystemManager<'a> {
    fn new(kind: Kind, runner: &'a mut dyn Runner) -> Self {
        Self { kind, runner }
    }

    fn checked(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
        let outcome = self.runner.run(program, args)?;
        if outcome.success {
            return Ok(outcome);
        }
        Err(command_failure(program, &outcome))
    }

    fn stop_for_maintenance(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                let args = vec!["bootout".to_string(), spec.launchd_target()];
                self.checked("launchctl", &args)?;
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                self.systemctl_checked(&["stop", &unit])?;
            }
        }
        Ok(())
    }

    fn start_for_maintenance(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                let args = vec![
                    "bootstrap".to_string(),
                    spec.launchd_domain(),
                    path_text(&spec.definition_path)?.to_string(),
                ];
                self.checked("launchctl", &args)?;
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                self.systemctl_checked(&["start", &unit])?;
            }
        }
        Ok(())
    }

    fn launchd_loaded(&mut self, spec: &Spec) -> io::Result<bool> {
        let args = vec!["print".to_string(), spec.launchd_target()];
        let outcome = self.runner.run("launchctl", &args)?;
        Ok(outcome.success)
    }

    fn systemctl_user(&mut self, args: &[&str]) -> io::Result<CommandOutcome> {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("--user".to_string());
        full.extend(args.iter().map(|value| (*value).to_string()));
        self.runner.run("systemctl", &full)
    }

    fn systemctl_checked(&mut self, args: &[&str]) -> io::Result<CommandOutcome> {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("--user".to_string());
        full.extend(args.iter().map(|value| (*value).to_string()));
        self.checked("systemctl", &full)
    }
}

impl Manager for SystemManager<'_> {
    fn inspect(&mut self, spec: &Spec) -> io::Result<DefinitionState> {
        inspect_definition(spec)
    }

    fn install(&mut self, spec: &Spec) -> io::Result<()> {
        let state = inspect_definition(spec)?;
        if state == DefinitionState::Current {
            return Ok(());
        }
        write_definition(spec)?;
        if self.kind == Kind::Systemd {
            self.systemctl_checked(&["daemon-reload"])?;
        }
        Ok(())
    }

    fn remove(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                if self.launchd_loaded(spec)? {
                    let args = vec!["bootout".to_string(), spec.launchd_target()];
                    self.checked("launchctl", &args)?;
                }
                let _ = remove_definition(spec)?;
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                self.systemctl_checked(&["disable", "--now", &unit])?;
                let _ = remove_definition(spec)?;
                self.systemctl_checked(&["daemon-reload"])?;
            }
        }
        Ok(())
    }

    fn start(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                let target = spec.launchd_target();
                let loaded = self.launchd_loaded(spec)?;
                let enable = vec!["enable".to_string(), target.clone()];
                self.checked("launchctl", &enable)?;
                if loaded {
                    let kickstart = vec!["kickstart".to_string(), target];
                    self.checked("launchctl", &kickstart)?;
                } else {
                    let bootstrap = vec![
                        "bootstrap".to_string(),
                        spec.launchd_domain(),
                        path_text(&spec.definition_path)?.to_string(),
                    ];
                    self.checked("launchctl", &bootstrap)?;
                }
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                self.systemctl_checked(&["enable", &unit])?;
                self.systemctl_checked(&["start", &unit])?;
            }
        }
        Ok(())
    }

    fn stop(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                if self.launchd_loaded(spec)? {
                    let args = vec!["bootout".to_string(), spec.launchd_target()];
                    self.checked("launchctl", &args)?;
                }
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                self.systemctl_checked(&["stop", &unit])?;
            }
        }
        Ok(())
    }

    fn restart(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                let target = spec.launchd_target();
                if self.launchd_loaded(spec)? {
                    let bootout = vec!["bootout".to_string(), target.clone()];
                    self.checked("launchctl", &bootout)?;
                }
                let enable = vec!["enable".to_string(), target];
                self.checked("launchctl", &enable)?;
                let bootstrap = vec![
                    "bootstrap".to_string(),
                    spec.launchd_domain(),
                    path_text(&spec.definition_path)?.to_string(),
                ];
                self.checked("launchctl", &bootstrap)?;
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                self.systemctl_checked(&["enable", &unit])?;
                self.systemctl_checked(&["restart", &unit])?;
            }
        }
        Ok(())
    }

    fn status(&mut self, spec: &Spec) -> io::Result<ServiceStatus> {
        match self.kind {
            Kind::Launchd => {
                let args = vec!["print".to_string(), spec.launchd_target()];
                let outcome = self.runner.run("launchctl", &args)?;
                let running = outcome.success
                    && outcome
                        .stdout
                        .lines()
                        .any(|line| line.trim() == "state = running");
                let detail = if running {
                    "running"
                } else if outcome.success {
                    "loaded"
                } else {
                    "not loaded"
                };
                Ok(ServiceStatus {
                    running,
                    detail: Some(detail.to_string()),
                })
            }
            Kind::Systemd => {
                let unit = spec.systemd_unit();
                let outcome = self.systemctl_user(&["is-active", &unit])?;
                let state = outcome.stdout.trim();
                let running = outcome.success && state == "active";
                let detail = if state.is_empty() {
                    if outcome.success {
                        "active".to_string()
                    } else {
                        "inactive".to_string()
                    }
                } else {
                    state.to_string()
                };
                Ok(ServiceStatus {
                    running,
                    detail: Some(detail),
                })
            }
        }
    }
}

struct Report {
    action: Action,
    dry_run: bool,
    result: String,
    installed: bool,
    running: Option<bool>,
    detail: Option<String>,
    steps: Vec<String>,
}

/// Inspect the definition on disk without contacting a user manager.
pub(crate) fn target_for(binary: PathBuf) -> io::Result<&'static str> {
    let (home, state_home, uid) = Environment::base()?;
    let spec = Spec::build(Kind::current()?, home, state_home, binary, uid)?;
    // No parent creation during onboarding.
    match spec.definition_path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("absent"),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    Ok(match inspect_definition(&spec)? {
        DefinitionState::Current => "current",
        DefinitionState::Missing => "absent",
        DefinitionState::Outdated => "different",
    })
}

/// Execute one user-service action and return the process exit code.
pub fn execute(action: Action, dry_run: bool, json: bool) -> io::Result<i32> {
    if matches!(action, Action::Start | Action::Restart) {
        crate::onboard::require_single()?;
    }
    let kind = Kind::current()?;
    let environment = Environment::from_process()?;
    let spec = Spec::build(
        kind,
        environment.home,
        environment.state_home,
        environment.current_exe,
        environment.uid,
    )?;
    let mut runner = SystemRunner;
    let mut manager = SystemManager::new(kind, &mut runner);
    let mut output = io::stdout().lock();
    execute_with(action, dry_run, json, &spec, &mut manager, &mut output)
}

struct Environment {
    home: PathBuf,
    state_home: PathBuf,
    current_exe: PathBuf,
    uid: u32,
}

impl Environment {
    fn base() -> io::Result<(PathBuf, PathBuf, u32)> {
        let home = std::env::var_os("HOME")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing HOME"))?;
        let home = PathBuf::from(home);
        let state_home = match std::env::var_os(STATE_ENV) {
            Some(value) => PathBuf::from(value),
            None => home.join(format!(".{SLUG}")),
        };
        Ok((home, state_home, current_uid()))
    }

    fn from_process() -> io::Result<Self> {
        let (home, state_home, uid) = Self::base()?;
        let current_exe = std::env::current_exe()?;
        Ok(Self {
            home,
            state_home,
            current_exe,
            uid,
        })
    }
}

/// Return the verified main PID of the currently installed managed user
/// service, or `None` when the service is absent or clearly stopped.
pub(crate) fn managed_pid() -> io::Result<Option<u32>> {
    let spec = stable_spec_for_process()?;
    let mut runner = SystemRunner;
    managed_pid_with(&spec, &mut runner)
}

/// Stop the managed user service only after confirming its main PID still
/// matches `expected`. Keep the definition and startup policy intact.
pub(crate) fn maintenance_stop(expected: u32) -> io::Result<()> {
    let spec = stable_spec_for_process()?;
    let mut runner = SystemRunner;
    maintenance_stop_with(&spec, expected, &mut runner)
}

/// Validate the exact current service definition and stable executable link,
/// then start the managed user service without changing its configuration.
pub(crate) fn maintenance_start() -> io::Result<()> {
    let spec = stable_spec_for_process()?;
    let mut runner = SystemRunner;
    maintenance_start_with(&spec, &mut runner)
}

fn stable_spec_for_process() -> io::Result<Spec> {
    let kind = Kind::current()?;
    let (home, state_home, uid) = Environment::base()?;
    Spec::build_stable(kind, home, state_home, uid)
}

fn managed_pid_with(spec: &Spec, runner: &mut dyn Runner) -> io::Result<Option<u32>> {
    let state = match inspect_definition(spec) {
        Ok(state) => state,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match state {
        DefinitionState::Missing => return Ok(None),
        DefinitionState::Current => {}
        DefinitionState::Outdated => {
            return Err(refuse(format!(
                "service definition is not current for the stable installation: {}",
                spec.definition_path.display()
            )));
        }
    }
    match spec.kind {
        Kind::Launchd => launchd_managed_pid(spec, runner),
        Kind::Systemd => systemd_managed_pid(spec, runner),
    }
}

fn systemd_managed_pid(spec: &Spec, runner: &mut dyn Runner) -> io::Result<Option<u32>> {
    let unit = spec.systemd_unit();
    let args = vec![
        "--user".to_string(),
        "show".to_string(),
        unit,
        "--property=MainPID".to_string(),
        "--value".to_string(),
    ];
    let outcome = runner.run("systemctl", &args)?;
    if !outcome.success {
        return Err(command_failure("systemctl show", &outcome));
    }
    parse_systemd_main_pid(&outcome.stdout)
}

fn launchd_managed_pid(spec: &Spec, runner: &mut dyn Runner) -> io::Result<Option<u32>> {
    let args = vec!["print".to_string(), spec.launchd_target()];
    let outcome = runner.run("launchctl", &args)?;
    if !outcome.success {
        return if launchd_not_loaded(&outcome) {
            Ok(None)
        } else {
            Err(command_failure("launchctl", &outcome))
        };
    }
    parse_launchd_pid(&outcome.stdout)
}

fn parse_systemd_main_pid(stdout: &str) -> io::Result<Option<u32>> {
    let text = stdout.trim();
    if text.is_empty() || text.lines().count() != 1 {
        return Err(ambiguous("systemd reported no single MainPID value"));
    }
    if text == "0" {
        return Ok(None);
    }
    parse_positive_pid(text)
        .map(Some)
        .ok_or_else(|| ambiguous(format!("systemd reported invalid MainPID: {text}")))
}

fn brace_delta(line: &str) -> i32 {
    let mut delta = 0i32;
    let mut in_quotes = false;
    let mut escaped = false;
    for character in line.chars() {
        match (in_quotes, escaped, character) {
            (true, true, _) => escaped = false,
            (true, false, '\\') => escaped = true,
            (true, false, '"') => in_quotes = false,
            (false, _, '"') => in_quotes = true,
            (false, _, '{') => delta += 1,
            (false, _, '}') => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn parse_launchd_pid(stdout: &str) -> io::Result<Option<u32>> {
    let has_blocks = stdout.lines().any(|line| brace_delta(line) > 0);
    let top_level_depth = if has_blocks { 1 } else { 0 };
    let mut depth = 0i32;
    let mut found: Option<u32> = None;
    let mut state: Option<String> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        let delta = brace_delta(trimmed);
        let top_level = depth == top_level_depth && delta == 0;
        if top_level && let Some(value) = trimmed.strip_prefix("state = ") {
            let value = value.trim();
            if value.is_empty() {
                return Err(ambiguous("launchd reported an empty state"));
            }
            if let Some(previous) = state.as_deref()
                && previous != value
            {
                return Err(ambiguous("launchd reported conflicting states"));
            }
            if state.is_none() {
                state = Some(value.to_string());
            }
        } else if top_level && let Some(value) = trimmed.strip_prefix("pid = ") {
            let pid = parse_positive_pid(value.trim())
                .ok_or_else(|| ambiguous(format!("launchd reported invalid pid: {value}")))?;
            if found.replace(pid).is_some() {
                return Err(ambiguous("launchd reported multiple pid values"));
            }
        }
        depth += delta;
    }
    if let Some(pid) = found {
        return match state.as_deref() {
            None | Some("running") => Ok(Some(pid)),
            Some(other) => Err(ambiguous(format!(
                "launchd reported pid with unexpected state: {other}"
            ))),
        };
    }
    match state.as_deref() {
        Some("running") => Err(ambiguous("launchd reported running without pid")),
        Some("not running" | "waiting" | "exited" | "spawn scheduled" | "stopped") => Ok(None),
        Some(other) => Err(ambiguous(format!(
            "launchd reported an ambiguous state: {other}"
        ))),
        None => Err(ambiguous("launchd reported no state or pid")),
    }
}

fn parse_positive_pid(value: &str) -> Option<u32> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pid = value.parse::<u32>().ok()?;
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    Some(pid)
}

fn launchd_not_loaded(outcome: &CommandOutcome) -> bool {
    if outcome.success {
        return false;
    }
    if outcome.code == Some(113) {
        return true;
    }
    let combined = format!("{}\n{}", outcome.stdout, outcome.stderr).to_ascii_lowercase();
    combined.contains("could not find service")
        || combined.contains("service not found")
        || combined.contains("not loaded")
}

fn maintenance_stop_with(spec: &Spec, expected: u32, runner: &mut dyn Runner) -> io::Result<()> {
    match managed_pid_with(spec, runner)? {
        Some(pid) if pid == expected => {}
        Some(pid) => {
            return Err(refuse(format!(
                "managed service pid changed from {expected} to {pid}"
            )));
        }
        None => return Err(refuse("managed service is not running")),
    }
    let mut manager = SystemManager::new(spec.kind, runner);
    manager.stop_for_maintenance(spec)
}

fn maintenance_start_with(spec: &Spec, runner: &mut dyn Runner) -> io::Result<()> {
    let stable = stable_binary_path(&spec.home);
    if spec.binary != stable {
        return Err(refuse(format!(
            "service definition does not use the stable executable: {}",
            stable.display()
        )));
    }
    match inspect_definition(spec)? {
        DefinitionState::Current => {}
        DefinitionState::Missing => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "service definition is not installed: {}",
                    spec.definition_path.display()
                ),
            ));
        }
        DefinitionState::Outdated => {
            return Err(refuse(format!(
                "service definition is not current for the stable installation: {}",
                spec.definition_path.display()
            )));
        }
    }
    validate_stable_link(&spec.home, &spec.binary)?;
    let mut manager = SystemManager::new(spec.kind, runner);
    manager.start_for_maintenance(spec)
}

fn validate_stable_link(home: &Path, link: &Path) -> io::Result<()> {
    if link != stable_binary_path(home) {
        return Err(refuse(format!(
            "refusing non-stable executable link: {}",
            link.display()
        )));
    }
    let meta = fs::symlink_metadata(link).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            refuse(format!(
                "stable executable link is missing: {}",
                link.display()
            ))
        } else {
            error
        }
    })?;
    if !meta.file_type().is_symlink() {
        return Err(refuse(format!(
            "stable executable link is not a symlink: {}",
            link.display()
        )));
    }
    if meta.uid() != current_uid() {
        return Err(refuse(format!(
            "refusing stable executable link not owned by this user: {}",
            link.display()
        )));
    }
    let target = fs::metadata(link).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            refuse(format!(
                "stable executable link target is missing: {}",
                link.display()
            ))
        } else {
            error
        }
    })?;
    if !target.is_file() || target.mode() & 0o111 == 0 {
        return Err(refuse(format!(
            "stable executable link target is not executable: {}",
            link.display()
        )));
    }
    if target.uid() != current_uid() {
        return Err(refuse(format!(
            "refusing stable executable target not owned by this user: {}",
            link.display()
        )));
    }
    Ok(())
}

fn execute_with<M: Manager>(
    action: Action,
    dry_run: bool,
    json: bool,
    spec: &Spec,
    manager: &mut M,
    out: &mut dyn Write,
) -> io::Result<i32> {
    let state = manager.inspect(spec)?;
    let installed_before = state != DefinitionState::Missing;
    let plan = plan_steps(action, spec, state);

    if dry_run {
        let report = Report {
            action,
            dry_run: true,
            result: "plan".to_string(),
            installed: installed_before,
            running: None,
            detail: None,
            steps: plan,
        };
        write_report(spec, &report, json, out)?;
        return Ok(0);
    }

    let report = match action {
        Action::Start => {
            if state != DefinitionState::Current {
                manager.install(spec)?;
            }
            manager.start(spec)?;
            Report {
                action,
                dry_run: false,
                result: "started".to_string(),
                installed: true,
                running: None,
                detail: None,
                steps: Vec::new(),
            }
        }
        Action::Stop => {
            if installed_before {
                manager.stop(spec)?;
            }
            Report {
                action,
                dry_run: false,
                result: if installed_before {
                    "stopped".to_string()
                } else {
                    "not-installed".to_string()
                },
                installed: installed_before,
                running: None,
                detail: None,
                steps: Vec::new(),
            }
        }
        Action::Restart => {
            if state != DefinitionState::Current {
                manager.install(spec)?;
            }
            manager.restart(spec)?;
            Report {
                action,
                dry_run: false,
                result: "restarted".to_string(),
                installed: true,
                running: None,
                detail: None,
                steps: Vec::new(),
            }
        }
        Action::Status => {
            if !installed_before {
                Report {
                    action,
                    dry_run: false,
                    result: "not-installed".to_string(),
                    installed: false,
                    running: Some(false),
                    detail: Some("not installed".to_string()),
                    steps: Vec::new(),
                }
            } else {
                let status = manager.status(spec)?;
                Report {
                    action,
                    dry_run: false,
                    result: if status.running {
                        "running".to_string()
                    } else {
                        "stopped".to_string()
                    },
                    installed: true,
                    running: Some(status.running),
                    detail: status.detail,
                    steps: Vec::new(),
                }
            }
        }
        Action::Remove => {
            if installed_before {
                manager.remove(spec)?;
            }
            Report {
                action,
                dry_run: false,
                result: if installed_before {
                    "removed".to_string()
                } else {
                    "not-installed".to_string()
                },
                installed: false,
                running: None,
                detail: None,
                steps: Vec::new(),
            }
        }
    };

    write_report(spec, &report, json, out)?;
    Ok(0)
}

fn write_report(spec: &Spec, report: &Report, json: bool, out: &mut dyn Write) -> io::Result<()> {
    let definition = path_text(&spec.definition_path)?;
    let binary = path_text(&spec.binary)?;
    let state_home = path_text(&spec.state_home)?;

    if json {
        let value = serde_json::json!({
            "action": action_name(report.action),
            "service": SERVICE,
            "manager": spec.kind.name(),
            "dry_run": report.dry_run,
            "result": &report.result,
            "installed": report.installed,
            "running": report.running,
            "detail": &report.detail,
            "definition": definition,
            "files": [definition],
            "binary": binary,
            "state_home": state_home,
            "steps": &report.steps,
        });
        serde_json::to_writer(&mut *out, &value).map_err(io::Error::other)?;
        writeln!(out)?;
    } else {
        writeln!(out, "service: {SERVICE} ({})", spec.kind.name())?;
        writeln!(out, "action: {}", action_name(report.action))?;
        if report.dry_run {
            writeln!(out, "mode: dry-run")?;
        }
        writeln!(out, "result: {}", report.result)?;
        writeln!(out, "installed: {}", yes_no(report.installed))?;
        if let Some(running) = report.running {
            writeln!(out, "running: {}", yes_no(running))?;
        }
        if let Some(detail) = &report.detail {
            writeln!(out, "detail: {detail}")?;
        }
        writeln!(out, "definition: {definition}")?;
        writeln!(out, "files:")?;
        writeln!(out, "  {definition}")?;
        writeln!(out, "binary: {binary}")?;
        writeln!(out, "state home: {state_home}")?;
        if !report.steps.is_empty() {
            writeln!(out, "steps:")?;
            for (index, step) in report.steps.iter().enumerate() {
                writeln!(out, "  {}. {step}", index + 1)?;
            }
        }
    }
    Ok(())
}

fn plan_steps(action: Action, spec: &Spec, state: DefinitionState) -> Vec<String> {
    let definition = spec.definition_path.display();
    let installed = state != DefinitionState::Missing;
    let mut steps = Vec::new();
    match action {
        Action::Start => {
            append_install_steps(&mut steps, spec, state);
            match spec.kind {
                Kind::Launchd => {
                    steps.push(format!("ensure launchd agent {SERVICE} is enabled"));
                    steps.push(format!("start launchd agent {}", spec.launchd_target()));
                }
                Kind::Systemd => {
                    let unit = spec.systemd_unit();
                    steps.push(format!("enable systemd user unit {unit}"));
                    steps.push(format!("start systemd user unit {unit}"));
                }
            }
        }
        Action::Stop => {
            if !installed {
                steps.push("no installed definition; nothing to stop".to_string());
            } else {
                match spec.kind {
                    Kind::Launchd => {
                        steps.push(format!("stop launchd agent {}", spec.launchd_target()));
                    }
                    Kind::Systemd => {
                        steps.push(format!("stop systemd user unit {}", spec.systemd_unit()));
                    }
                }
            }
        }
        Action::Restart => {
            append_install_steps(&mut steps, spec, state);
            match spec.kind {
                Kind::Launchd => {
                    steps.push(format!("restart launchd agent {}", spec.launchd_target()));
                }
                Kind::Systemd => {
                    steps.push(format!("restart systemd user unit {}", spec.systemd_unit()));
                }
            }
        }
        Action::Status => {
            if !installed {
                steps.push("no installed definition; report not-installed".to_string());
            } else {
                match spec.kind {
                    Kind::Launchd => {
                        steps.push(format!("query launchd agent {}", spec.launchd_target()));
                    }
                    Kind::Systemd => {
                        steps.push(format!("query systemd user unit {}", spec.systemd_unit()));
                    }
                }
            }
        }
        Action::Remove => {
            if !installed {
                steps.push("no installed definition; nothing to remove".to_string());
            } else {
                match spec.kind {
                    Kind::Launchd => {
                        steps.push(format!("stop launchd agent {}", spec.launchd_target()));
                        steps.push(format!("remove definition {definition}"));
                    }
                    Kind::Systemd => {
                        steps.push(format!(
                            "disable and stop systemd user unit {}",
                            spec.systemd_unit()
                        ));
                        steps.push(format!("remove definition {definition}"));
                        steps.push("reload systemd user manager".to_string());
                    }
                }
            }
        }
    }
    steps
}

fn append_install_steps(steps: &mut Vec<String>, spec: &Spec, state: DefinitionState) {
    if state == DefinitionState::Current {
        return;
    }
    let definition = spec.definition_path.display();
    let binary = spec.binary.display();
    let state_home = spec.state_home.display();
    match spec.kind {
        Kind::Launchd => steps.push(format!(
            "write launchd definition {definition} for {binary} with PUFFKIP_HOME={state_home}"
        )),
        Kind::Systemd => {
            steps.push(format!(
                "write systemd user unit {definition} for {binary} with PUFFKIP_HOME={state_home}"
            ));
            steps.push("reload systemd user manager".to_string());
        }
    }
}

fn action_name(action: Action) -> &'static str {
    match action {
        Action::Start => "start",
        Action::Stop => "stop",
        Action::Status => "status",
        Action::Restart => "restart",
        Action::Remove => "remove",
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn stable_binary_path(home: &Path) -> PathBuf {
    home.join(".local").join("bin").join(SLUG)
}

fn resolve_binary(home: &Path, current_exe: &Path) -> io::Result<PathBuf> {
    let link = stable_binary_path(home);
    let is_link = fs::symlink_metadata(&link)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    if is_link
        && let (Ok(link_target), Ok(exe_target)) =
            (fs::canonicalize(&link), fs::canonicalize(current_exe))
        && link_target == exe_target
    {
        return Ok(link);
    }
    Ok(crate::onboard::brew_link(current_exe).unwrap_or_else(|| current_exe.to_path_buf()))
}

fn launchd_definition(binary: &str, state_home: &str) -> io::Result<String> {
    let binary = xml_escape(binary)?;
    let state_home = xml_escape(state_home)?;
    let marker = marker_line(Kind::Launchd);
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
{marker}\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n\
  <string>{SERVICE}</string>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{binary}</string>\n\
    <string>daemon</string>\n\
  </array>\n\
  <key>EnvironmentVariables</key>\n\
  <dict>\n\
    <key>{STATE_ENV}</key>\n\
    <string>{state_home}</string>\n\
  </dict>\n\
  <key>RunAtLoad</key>\n\
  <true/>\n\
  <key>KeepAlive</key>\n\
  <true/>\n\
  <key>ThrottleInterval</key>\n\
  <integer>10</integer>\n\
</dict>\n\
</plist>\n"
    ))
}

fn systemd_definition(binary: &str, state_home: &str) -> io::Result<String> {
    let binary = systemd_escape(binary, true)?;
    let environment = systemd_escape(&format!("{STATE_ENV}={state_home}"), false)?;
    let marker = marker_line(Kind::Systemd);
    Ok(format!(
        "{marker}\n\
[Unit]\n\
Description={NAME} local scheduler\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={binary} \"daemon\"\n\
Environment={environment}\n\
Restart=on-failure\n\
RestartSec=2\n\
\n\
[Install]\n\
WantedBy=default.target\n"
    ))
}

fn marker_line(kind: Kind) -> String {
    match kind {
        Kind::Launchd => format!("<!-- puffkip-managed: {SERVICE} -->"),
        Kind::Systemd => format!("# puffkip-managed: {SERVICE}"),
    }
}

fn is_owned_definition(kind: Kind, content: &str) -> bool {
    let marker = marker_line(kind);
    match kind {
        Kind::Launchd => {
            content.lines().any(|line| line.trim() == marker.as_str())
                && content.contains("<key>Label</key>")
                && content.contains(&format!("<string>{SERVICE}</string>"))
                && content.contains("<plist version=\"1.0\">")
        }
        Kind::Systemd => {
            content.lines().next() == Some(marker.as_str())
                && content.lines().any(|line| line.trim() == "[Unit]")
                && content.lines().any(|line| line.trim() == "[Service]")
        }
    }
}

fn xml_escape(value: &str) -> io::Result<String> {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_control() {
            return Err(invalid_input(
                "service path must not contain control characters",
            ));
        }
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    Ok(escaped)
}

fn systemd_escape(value: &str, escape_dollar: bool) -> io::Result<String> {
    if value.chars().any(char::is_control) {
        return Err(invalid_input(
            "service path must not contain control characters",
        ));
    }
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            '$' if escape_dollar => escaped.push_str("$$"),
            _ => escaped.push(character),
        }
    }
    escaped.push('"');
    Ok(escaped)
}

fn validate_identifier(value: &str, label: &str) -> io::Result<()> {
    let valid = !value.is_empty()
        && !value.starts_with('.')
        && !value.contains("--")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(invalid_input(format!("invalid {label} identifier")))
    }
}

fn require_absolute(path: &Path, label: &str) -> io::Result<()> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(invalid_input(format!("{label} must be absolute")))
    }
}

fn path_text(path: &Path) -> io::Result<&str> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid_input("path is not valid UTF-8"))?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(invalid_input(
            "path must not be empty or contain control characters",
        ));
    }
    Ok(text)
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn refuse(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

fn ambiguous(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn command_failure(program: &str, outcome: &CommandOutcome) -> io::Error {
    let raw = if !outcome.stderr.is_empty() {
        outcome.stderr.as_str()
    } else if !outcome.stdout.is_empty() {
        outcome.stdout.as_str()
    } else {
        "command failed"
    };
    let detail: String = raw.chars().take(512).collect();
    let code = outcome
        .code
        .map_or_else(|| "unknown".to_string(), |value| value.to_string());
    io::Error::other(format!("{program} failed (exit {code}): {}", detail.trim()))
}

fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not mutate state.
    unsafe { libc::geteuid() }
}

fn check_parent_chain(spec: &Spec) -> io::Result<()> {
    let home_meta = fs::metadata(&spec.home)?;
    if !home_meta.is_dir() {
        return Err(refuse(format!(
            "home is not a directory: {}",
            spec.home.display()
        )));
    }
    let parent = spec
        .definition_path
        .parent()
        .ok_or_else(|| invalid_input("service definition path has no parent directory"))?;
    let relative = parent.strip_prefix(&spec.home).map_err(|_| {
        refuse(format!(
            "service definition escapes home: {}",
            spec.definition_path.display()
        ))
    })?;
    let mut cursor = spec.home.clone();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(refuse(format!(
                "unsafe service definition directory: {}",
                spec.definition_path.display()
            )));
        };
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refuse(format!(
                    "refusing symlink service directory: {}",
                    cursor.display()
                )));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(refuse(format!(
                    "service directory is not a directory: {}",
                    cursor.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn ensure_parent_dir(spec: &Spec) -> io::Result<()> {
    let home_meta = fs::metadata(&spec.home)?;
    if !home_meta.is_dir() {
        return Err(refuse(format!(
            "home is not a directory: {}",
            spec.home.display()
        )));
    }
    let parent = spec
        .definition_path
        .parent()
        .ok_or_else(|| invalid_input("service definition path has no parent directory"))?;
    let relative = parent.strip_prefix(&spec.home).map_err(|_| {
        refuse(format!(
            "service definition escapes home: {}",
            spec.definition_path.display()
        ))
    })?;
    let mut cursor = spec.home.clone();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(refuse(format!(
                "unsafe service definition directory: {}",
                spec.definition_path.display()
            )));
        };
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refuse(format!(
                    "refusing symlink service directory: {}",
                    cursor.display()
                )));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(refuse(format!(
                    "service directory is not a directory: {}",
                    cursor.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match DirBuilder::new().mode(0o700).create(&cursor) {
                    Ok(()) => {}
                    Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&cursor)?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(refuse(format!(
                                "unsafe service directory: {}",
                                cursor.display()
                            )));
                        }
                    }
                    Err(create_error) => return Err(create_error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn inspect_definition(spec: &Spec) -> io::Result<DefinitionState> {
    check_parent_chain(spec)?;
    let path = &spec.definition_path;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(DefinitionState::Missing);
        }
        Err(error) => return Err(error),
    };
    if meta.file_type().is_symlink() {
        return Err(refuse(format!(
            "refusing foreign symlink at service definition {}",
            path.display()
        )));
    }
    if !meta.file_type().is_file() {
        return Err(refuse(format!(
            "refusing non-regular service definition {}",
            path.display()
        )));
    }
    if meta.uid() != current_uid() {
        return Err(refuse(format!(
            "refusing service definition not owned by this user: {}",
            path.display()
        )));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let file_meta = file.metadata()?;
    if !file_meta.is_file() || file_meta.uid() != current_uid() {
        return Err(refuse(format!(
            "refusing unsafe service definition {}",
            path.display()
        )));
    }
    let mut raw = Vec::new();
    let mut limited = file.take(MAX_DEFINITION_BYTES + 1);
    limited.read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_DEFINITION_BYTES {
        return Err(refuse(format!(
            "service definition exceeds size limit: {}",
            path.display()
        )));
    }
    let text = String::from_utf8(raw).map_err(|_| {
        refuse(format!(
            "refusing non-UTF-8 service definition {}",
            path.display()
        ))
    })?;
    if !is_owned_definition(spec.kind, &text) {
        return Err(refuse(format!(
            "refusing to manage foreign service definition {}",
            path.display()
        )));
    }
    if text == spec.content {
        Ok(DefinitionState::Current)
    } else {
        Ok(DefinitionState::Outdated)
    }
}

fn write_definition(spec: &Spec) -> io::Result<()> {
    match inspect_definition(spec)? {
        DefinitionState::Current => return Ok(()),
        DefinitionState::Missing | DefinitionState::Outdated => {}
    }
    ensure_parent_dir(spec)?;
    match inspect_definition(spec)? {
        DefinitionState::Current => return Ok(()),
        DefinitionState::Missing | DefinitionState::Outdated => {}
    }

    let parent = spec
        .definition_path
        .parent()
        .ok_or_else(|| invalid_input("service definition path has no parent directory"))?;
    let file_name = spec
        .definition_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid_input("invalid service definition file name"))?;

    let mut temporary = None;
    for _ in 0..TEMP_ATTEMPTS {
        let counter = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            counter
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let (temporary_path, mut file) = temporary
        .ok_or_else(|| io::Error::other("could not create temporary service definition"))?;

    let written = file
        .write_all(spec.content.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary_path, &spec.definition_path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

fn remove_definition(spec: &Spec) -> io::Result<bool> {
    match inspect_definition(spec)? {
        DefinitionState::Missing => Ok(false),
        DefinitionState::Current | DefinitionState::Outdated => {
            match fs::remove_file(&spec.definition_path) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn spec_for(kind: Kind, home: &Path, exe: &Path) -> Spec {
        Spec::build(
            kind,
            home.to_path_buf(),
            home.join(".puffkip"),
            exe.to_path_buf(),
            current_uid(),
        )
        .unwrap()
    }

    struct FakeRunner {
        calls: Vec<(String, Vec<String>)>,
        loaded: bool,
        active: bool,
        failures: VecDeque<String>,
    }

    impl FakeRunner {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                loaded: false,
                active: false,
                failures: VecDeque::new(),
            }
        }

        fn success() -> CommandOutcome {
            CommandOutcome {
                success: true,
                code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            }
        }

        fn failure() -> CommandOutcome {
            CommandOutcome {
                success: false,
                code: Some(1),
                stdout: String::new(),
                stderr: "not loaded".to_string(),
            }
        }
    }

    impl Runner for FakeRunner {
        fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
            self.calls.push((program.to_string(), args.to_vec()));
            if let Some(failure) = self.failures.pop_front() {
                return Ok(CommandOutcome {
                    success: false,
                    code: Some(1),
                    stdout: String::new(),
                    stderr: failure,
                });
            }
            if program == "launchctl" && args.first().is_some_and(|arg| arg == "print") {
                return Ok(if self.loaded {
                    CommandOutcome {
                        success: true,
                        code: Some(0),
                        stdout: "state = running".to_string(),
                        stderr: String::new(),
                    }
                } else {
                    Self::failure()
                });
            }
            if program == "systemctl" && args.iter().any(|arg| arg == "is-active") {
                return Ok(CommandOutcome {
                    success: self.active,
                    code: Some(if self.active { 0 } else { 3 }),
                    stdout: if self.active {
                        "active".to_string()
                    } else {
                        "inactive".to_string()
                    },
                    stderr: String::new(),
                });
            }
            Ok(Self::success())
        }
    }

    struct FakeManager {
        state: DefinitionState,
        running: bool,
        calls: Vec<String>,
    }

    impl FakeManager {
        fn new(state: DefinitionState) -> Self {
            Self {
                state,
                running: false,
                calls: Vec::new(),
            }
        }
    }

    impl Manager for FakeManager {
        fn inspect(&mut self, _spec: &Spec) -> io::Result<DefinitionState> {
            Ok(self.state)
        }

        fn install(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("install".to_string());
            self.state = DefinitionState::Current;
            Ok(())
        }

        fn remove(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("remove".to_string());
            self.state = DefinitionState::Missing;
            Ok(())
        }

        fn start(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("start".to_string());
            Ok(())
        }

        fn stop(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("stop".to_string());
            Ok(())
        }

        fn restart(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("restart".to_string());
            Ok(())
        }

        fn status(&mut self, _spec: &Spec) -> io::Result<ServiceStatus> {
            self.calls.push("status".to_string());
            Ok(ServiceStatus {
                running: self.running,
                detail: Some("fake".to_string()),
            })
        }
    }

    #[test]
    fn action_value_enum_names() {
        assert_eq!(
            <Action as clap::ValueEnum>::from_str("start", false).unwrap(),
            Action::Start
        );
        assert_eq!(
            <Action as clap::ValueEnum>::from_str("stop", false).unwrap(),
            Action::Stop
        );
        assert_eq!(
            <Action as clap::ValueEnum>::from_str("status", false).unwrap(),
            Action::Status
        );
        assert_eq!(
            <Action as clap::ValueEnum>::from_str("restart", false).unwrap(),
            Action::Restart
        );
        assert_eq!(
            <Action as clap::ValueEnum>::from_str("remove", false).unwrap(),
            Action::Remove
        );
    }

    #[test]
    fn stable_link_used_only_when_it_points_to_current_exe() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let release = home.join("opt/puffkip-1/bin/puffkip");
        fs::create_dir_all(release.parent().unwrap()).unwrap();
        fs::write(&release, b"binary").unwrap();
        let link = home.join(".local/bin/puffkip");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&release, &link).unwrap();

        let spec = Spec::build(
            Kind::Launchd,
            home.to_path_buf(),
            home.join(".puffkip"),
            release.clone(),
            current_uid(),
        )
        .unwrap();
        assert_eq!(spec.binary, link);

        let other = home.join("other/puffkip");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, b"other").unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();
        let spec = Spec::build(
            Kind::Launchd,
            home.to_path_buf(),
            home.join(".puffkip"),
            release,
            current_uid(),
        )
        .unwrap();
        assert_eq!(spec.binary, home.join("opt/puffkip-1/bin/puffkip"));
        assert_eq!(fs::read_link(&link).unwrap(), other);
    }

    #[test]
    fn launchd_definition_escapes_paths_and_has_explicit_state_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let exe = home.join("bin/puffkip");
        let state_home = home.join("state & < > \" '");
        let spec = Spec::build(
            Kind::Launchd,
            home.to_path_buf(),
            state_home,
            exe,
            current_uid(),
        )
        .unwrap();
        assert!(
            spec.definition_path
                .ends_with("Library/LaunchAgents/io.puffkip.daemon.plist")
        );
        assert!(spec.content.contains("&amp; &lt; &gt; &quot; &apos;"));
        assert!(spec.content.contains("<key>PUFFKIP_HOME</key>"));
        assert!(spec.content.contains("<string>daemon</string>"));
        assert!(spec.content.contains("<key>Label</key>"));
        assert!(is_owned_definition(Kind::Launchd, &spec.content));
    }

    #[test]
    fn systemd_definition_escapes_exec_and_environment() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let exe = home.join("bin dir/puffkip $100% \"q\" \\x");
        let state_home = home.join("state \"q\" % \\ $");
        let spec = Spec::build(
            Kind::Systemd,
            home.to_path_buf(),
            state_home.clone(),
            exe.clone(),
            current_uid(),
        )
        .unwrap();
        assert!(
            spec.definition_path
                .ends_with(".config/systemd/user/io.puffkip.daemon.service")
        );
        let exe_text = exe.to_str().unwrap();
        let expected_exec = exe_text
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        assert!(
            spec.content
                .contains(&format!("ExecStart=\"{expected_exec}\" \"daemon\""))
        );
        let state_text = state_home.to_str().unwrap();
        let expected_env = state_text
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        assert!(
            spec.content
                .contains(&format!("Environment=\"PUFFKIP_HOME={expected_env}\""))
        );
        assert!(is_owned_definition(Kind::Systemd, &spec.content));
    }

    #[test]
    fn rejects_relative_and_control_paths() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let exe = home.join("bin/puffkip");
        assert!(
            Spec::build(
                Kind::Systemd,
                PathBuf::from("relative"),
                home.join(".puffkip"),
                exe.clone(),
                current_uid()
            )
            .is_err()
        );
        assert!(
            Spec::build(
                Kind::Systemd,
                home.clone(),
                PathBuf::from("relative-state"),
                exe.clone(),
                current_uid()
            )
            .is_err()
        );
        assert!(
            Spec::build(
                Kind::Systemd,
                home.clone(),
                home.join("bad\nstate"),
                exe,
                current_uid()
            )
            .is_err()
        );
    }

    #[test]
    fn dry_run_prints_plan_with_no_side_effects_or_commands() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Systemd, home, &home.join("bin/puffkip"));
        let mut runner = FakeRunner::new();
        for action in [
            Action::Start,
            Action::Stop,
            Action::Status,
            Action::Restart,
            Action::Remove,
        ] {
            let mut output: Vec<u8> = Vec::new();
            let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
            let code = execute_with(action, true, false, &spec, &mut manager, &mut output).unwrap();
            assert_eq!(code, 0);
            let text = String::from_utf8(output).unwrap();
            assert!(text.contains("dry-run"));
            assert!(text.contains(spec.definition_path.to_str().unwrap()));
        }
        assert!(runner.calls.is_empty());
        assert!(!home.join(".config").exists());
        assert!(!home.join(".puffkip").exists());

        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        let code =
            execute_with(Action::Start, true, true, &spec, &mut manager, &mut output).unwrap();
        assert_eq!(code, 0);
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["dry_run"], true);
        assert_eq!(value["action"], "start");
        assert_eq!(value["result"], "plan");
        assert_eq!(value["files"][0], spec.definition_path.to_str().unwrap());
        assert!(
            value["steps"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty())
        );
        assert!(runner.calls.is_empty());
        assert!(!home.join(".config").exists());
    }

    #[test]
    fn injected_manager_orchestrates_actions() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Systemd, home, &home.join("bin/puffkip"));
        let mut manager = FakeManager::new(DefinitionState::Outdated);

        let mut output: Vec<u8> = Vec::new();
        execute_with(
            Action::Start,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(manager.calls, strings(&["install", "start"]));
        assert_eq!(manager.state, DefinitionState::Current);

        manager.calls.clear();
        execute_with(
            Action::Restart,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(manager.calls, strings(&["restart"]));

        manager.calls.clear();
        execute_with(Action::Stop, false, false, &spec, &mut manager, &mut output).unwrap();
        assert_eq!(manager.calls, strings(&["stop"]));

        manager.calls.clear();
        manager.running = true;
        output.clear();
        execute_with(
            Action::Status,
            false,
            true,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["result"], "running");
        assert_eq!(value["running"], true);
        assert_eq!(manager.calls, strings(&["status"]));

        manager.calls.clear();
        execute_with(
            Action::Remove,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(manager.calls, strings(&["remove"]));
        assert_eq!(manager.state, DefinitionState::Missing);
    }

    #[test]
    fn systemd_lifecycle_updates_and_removes_installed_file() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Systemd, home, &home.join("bin/puffkip"));
        let unit = spec.systemd_unit();
        let mut runner = FakeRunner::new();

        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        execute_with(
            Action::Start,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        let file = spec.definition_path.clone();
        assert_eq!(fs::read_to_string(&file).unwrap(), spec.content);
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert!(!spec.state_home.exists());
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&["--user", "daemon-reload"])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "enable", &unit])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "start", &unit])
                ),
            ]
        );

        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        execute_with(
            Action::Start,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&["--user", "enable", &unit])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "start", &unit])
                ),
            ]
        );

        let updated = Spec::build(
            Kind::Systemd,
            home.to_path_buf(),
            home.join("other-state"),
            home.join("bin/puffkip"),
            current_uid(),
        )
        .unwrap();
        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        execute_with(
            Action::Restart,
            false,
            false,
            &updated,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), updated.content);
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&["--user", "daemon-reload"])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "enable", &unit])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "restart", &unit])
                ),
            ]
        );

        runner.active = true;
        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        execute_with(
            Action::Status,
            false,
            true,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["installed"], true);
        assert_eq!(value["running"], true);
        assert_eq!(value["detail"], "active");
        assert_eq!(
            runner.calls,
            vec![(
                "systemctl".to_string(),
                strings(&["--user", "is-active", &unit])
            )]
        );

        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        execute_with(Action::Stop, false, false, &spec, &mut manager, &mut output).unwrap();
        assert!(file.exists());
        assert_eq!(
            runner.calls,
            vec![("systemctl".to_string(), strings(&["--user", "stop", &unit]))]
        );

        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        execute_with(
            Action::Remove,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert!(!file.exists());
        assert!(!spec.state_home.exists());
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&["--user", "disable", "--now", &unit])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "daemon-reload"])
                ),
            ]
        );
    }

    #[test]
    fn launchd_lifecycle_uses_loaded_state_without_disrupting_start() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Launchd, home, &home.join("bin/puffkip"));
        let target = spec.launchd_target();
        let domain = spec.launchd_domain();
        let path = spec.definition_path.to_str().unwrap().to_string();
        let mut runner = FakeRunner::new();

        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        execute_with(
            Action::Start,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(
            runner.calls,
            vec![
                ("launchctl".to_string(), strings(&["print", &target])),
                ("launchctl".to_string(), strings(&["enable", &target])),
                (
                    "launchctl".to_string(),
                    strings(&["bootstrap", &domain, &path])
                ),
            ]
        );
        assert!(spec.definition_path.exists());

        runner.loaded = true;
        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        execute_with(
            Action::Start,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(
            runner.calls,
            vec![
                ("launchctl".to_string(), strings(&["print", &target])),
                ("launchctl".to_string(), strings(&["enable", &target])),
                ("launchctl".to_string(), strings(&["kickstart", &target])),
            ]
        );

        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        execute_with(
            Action::Restart,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(
            runner.calls,
            vec![
                ("launchctl".to_string(), strings(&["print", &target])),
                ("launchctl".to_string(), strings(&["bootout", &target])),
                ("launchctl".to_string(), strings(&["enable", &target])),
                (
                    "launchctl".to_string(),
                    strings(&["bootstrap", &domain, &path])
                ),
            ]
        );

        runner.loaded = false;
        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        execute_with(Action::Stop, false, false, &spec, &mut manager, &mut output).unwrap();
        assert_eq!(
            runner.calls,
            vec![("launchctl".to_string(), strings(&["print", &target]))]
        );

        runner.loaded = true;
        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        execute_with(
            Action::Status,
            false,
            true,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["running"], true);
        assert_eq!(value["detail"], "running");
        assert_eq!(
            runner.calls,
            vec![("launchctl".to_string(), strings(&["print", &target]))]
        );

        runner.calls.clear();
        let mut output: Vec<u8> = Vec::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        execute_with(
            Action::Remove,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap();
        assert_eq!(
            runner.calls,
            vec![
                ("launchctl".to_string(), strings(&["print", &target])),
                ("launchctl".to_string(), strings(&["bootout", &target])),
            ]
        );
        assert!(!spec.definition_path.exists());
    }

    #[test]
    fn foreign_overwrites_and_symlinks_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let systemd = spec_for(Kind::Systemd, home, &home.join("bin/puffkip"));
        fs::create_dir_all(systemd.definition_path.parent().unwrap()).unwrap();
        fs::write(&systemd.definition_path, b"foreign definition").unwrap();
        let mut runner = FakeRunner::new();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        let mut output: Vec<u8> = Vec::new();
        let error = execute_with(
            Action::Start,
            false,
            false,
            &systemd,
            &mut manager,
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            fs::read_to_string(&systemd.definition_path).unwrap(),
            "foreign definition"
        );
        assert!(runner.calls.is_empty());

        let launchd = spec_for(Kind::Launchd, home, &home.join("bin/puffkip"));
        fs::create_dir_all(launchd.definition_path.parent().unwrap()).unwrap();
        let target = home.join("outside-target");
        fs::write(&target, b"keep").unwrap();
        symlink(&target, &launchd.definition_path).unwrap();
        let mut runner = FakeRunner::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        let mut output: Vec<u8> = Vec::new();
        let error = execute_with(
            Action::Remove,
            false,
            false,
            &launchd,
            &mut manager,
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(
            launchd
                .definition_path
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn symlinked_parent_directory_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Launchd, home, &home.join("bin/puffkip"));
        symlink(outside.path(), home.join("Library")).unwrap();
        let mut runner = FakeRunner::new();
        let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
        let mut output: Vec<u8> = Vec::new();
        let error = execute_with(
            Action::Start,
            false,
            false,
            &spec,
            &mut manager,
            &mut output,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(runner.calls.is_empty());
        assert!(
            !outside
                .path()
                .join("LaunchAgents/io.puffkip.daemon.plist")
                .exists()
        );
    }

    enum ScriptedResponse {
        Outcome(CommandOutcome),
        Error(io::ErrorKind, &'static str),
    }

    impl ScriptedResponse {
        fn ok(stdout: &str) -> Self {
            Self::Outcome(CommandOutcome {
                success: true,
                code: Some(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
            })
        }

        fn fail(code: i32, stderr: &str) -> Self {
            Self::Outcome(CommandOutcome {
                success: false,
                code: Some(code),
                stdout: String::new(),
                stderr: stderr.to_string(),
            })
        }
    }

    struct ScriptedRunner {
        calls: Vec<(String, Vec<String>)>,
        responses: VecDeque<ScriptedResponse>,
    }

    impl ScriptedRunner {
        fn new(responses: Vec<ScriptedResponse>) -> Self {
            Self {
                calls: Vec::new(),
                responses: responses.into_iter().collect(),
            }
        }
    }

    impl Runner for ScriptedRunner {
        fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
            self.calls.push((program.to_string(), args.to_vec()));
            match self.responses.pop_front() {
                Some(ScriptedResponse::Outcome(outcome)) => Ok(outcome),
                Some(ScriptedResponse::Error(kind, message)) => Err(io::Error::new(kind, message)),
                None => Err(io::Error::other(format!(
                    "unexpected command: {program} {args:?}"
                ))),
            }
        }
    }

    fn stable_spec_for(kind: Kind, home: &Path) -> Spec {
        Spec::build_stable(
            kind,
            home.to_path_buf(),
            home.join(".puffkip"),
            current_uid(),
        )
        .unwrap()
    }

    fn write_current_definition(spec: &Spec) {
        fs::create_dir_all(spec.definition_path.parent().unwrap()).unwrap();
        fs::write(&spec.definition_path, spec.content.as_bytes()).unwrap();
    }

    fn write_stable_link(home: &Path) -> PathBuf {
        let target = home.join("opt/puffkip-1/bin/puffkip");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"binary").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        let link = home.join(".local/bin/puffkip");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&target, &link).unwrap();
        link
    }

    #[test]
    fn stable_spec_uses_absolute_link_regardless_of_current_executable() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let link = write_stable_link(home);
        let other = home.join("opt/puffkip-2/bin/puffkip");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, b"newer").unwrap();
        for kind in [Kind::Launchd, Kind::Systemd] {
            let build = Spec::build(
                kind,
                home.to_path_buf(),
                home.join(".puffkip"),
                other.clone(),
                current_uid(),
            )
            .unwrap();
            assert_eq!(build.binary, other);
            let stable = stable_spec_for(kind, home);
            assert_eq!(stable.binary, link);
            assert_eq!(stable.binary, home.join(".local/bin/puffkip"));
            assert!(stable.content.contains(link.to_str().unwrap()));
            assert!(!stable.content.contains(other.to_str().unwrap()));
            assert!(is_owned_definition(kind, &stable.content));
        }
    }

    #[test]
    fn managed_pid_requires_current_definition_for_stable_link() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let systemd = stable_spec_for(Kind::Systemd, home);
        let mut runner = ScriptedRunner::new(Vec::new());
        assert_eq!(managed_pid_with(&systemd, &mut runner).unwrap(), None);
        assert!(runner.calls.is_empty());

        let launchd = stable_spec_for(Kind::Launchd, home);
        assert_eq!(managed_pid_with(&launchd, &mut runner).unwrap(), None);
        assert!(runner.calls.is_empty());

        write_current_definition(&systemd);
        let mut ok_runner = ScriptedRunner::new(vec![ScriptedResponse::ok("1234\n")]);
        assert_eq!(
            managed_pid_with(&systemd, &mut ok_runner).unwrap(),
            Some(1234)
        );
        assert_eq!(
            ok_runner.calls,
            vec![(
                "systemctl".to_string(),
                strings(&[
                    "--user",
                    "show",
                    "io.puffkip.daemon.service",
                    "--property=MainPID",
                    "--value"
                ])
            )]
        );

        let other = home.join("opt/other/puffkip");
        let outdated = Spec::build(
            Kind::Systemd,
            home.to_path_buf(),
            home.join(".puffkip"),
            other,
            current_uid(),
        )
        .unwrap();
        fs::write(&systemd.definition_path, &outdated.content).unwrap();
        let mut outdated_runner = ScriptedRunner::new(Vec::new());
        let error = managed_pid_with(&systemd, &mut outdated_runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(outdated_runner.calls.is_empty());

        let other_state = Spec::build_stable(
            Kind::Systemd,
            home.to_path_buf(),
            home.join("other-state"),
            current_uid(),
        )
        .unwrap();
        fs::write(&systemd.definition_path, &other_state.content).unwrap();
        let mut state_runner = ScriptedRunner::new(Vec::new());
        let error = managed_pid_with(&systemd, &mut state_runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(state_runner.calls.is_empty());
    }

    #[test]
    fn systemd_managed_pid_parses_exact_main_pid_and_refuses_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(Kind::Systemd, home);
        write_current_definition(&spec);

        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok("4321\n")]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), Some(4321));
        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok("0\n")]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), None);

        for stdout in [
            "",
            "not-a-pid",
            "12 34",
            "-1",
            "12\n34",
            "2147483648",
            "4294967296",
        ] {
            let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(stdout)]);
            let error = managed_pid_with(&spec, &mut runner).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidData,
                "stdout {stdout:?}"
            );
            assert_eq!(runner.calls.len(), 1);
        }

        let mut runner =
            ScriptedRunner::new(vec![ScriptedResponse::fail(1, "Failed to connect to bus")]);
        let error = managed_pid_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("Failed to connect to bus"));
        assert_eq!(runner.calls.len(), 1);

        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::Error(
            io::ErrorKind::NotFound,
            "systemctl missing",
        )]);
        let error = managed_pid_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn launchd_managed_pid_parses_exact_pid_and_refuses_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(Kind::Launchd, home);
        write_current_definition(&spec);
        let target = spec.launchd_target();

        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(
            "\tstate = running\n\tpid = 2468\n",
        )]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), Some(2468));
        assert_eq!(
            runner.calls,
            vec![("launchctl".to_string(), strings(&["print", &target]))]
        );

        let mut runner =
            ScriptedRunner::new(vec![ScriptedResponse::ok("state = running\npid = 1\n")]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), Some(1));

        let nested_running = "gui/501/io.puffkip.daemon = {\n\
\tactive count = 1\n\
\tpath = /tmp/io.puffkip.daemon.plist\n\
\ttype = LaunchAgent\n\
\tstate = running\n\
\tprogram = /tmp/.local/bin/puffkip\n\
\targuments = {\n\
\t\t/tmp/.local/bin/puffkip\n\
\t\tdaemon\n\
\t}\n\
\tpid = 3210\n\
\tresource coalition = {\n\
\t\tstate = active\n\
\t\tpid = 3210\n\
\t\tpath = /tmp/io.puffkip.daemon.plist\n\
\t}\n\
\tendpoints = {\n\
\t\tstate = active\n\
\t}\n\
\tlast exit code = 0\n\
}\n";
        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(nested_running)]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), Some(3210));

        let nested_stopped = "gui/501/io.puffkip.daemon = {\n\
\tactive count = 0\n\
\tstate = not running\n\
\tresource coalition = {\n\
\t\tstate = active\n\
\t}\n\
}\n";
        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(nested_stopped)]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), None);

        let nested_single_line = "gui/501/io.puffkip.daemon = {\n\
\tstate = running\n\
\tpid = 4321\n\
\tresource coalition = { state = active }\n\
}\n";
        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(nested_single_line)]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), Some(4321));

        for stdout in [
            "state = not running\n",
            "state = waiting\n",
            "state = exited\n",
            "state = spawn scheduled\n",
        ] {
            let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(stdout)]);
            assert_eq!(
                managed_pid_with(&spec, &mut runner).unwrap(),
                None,
                "stdout {stdout:?}"
            );
        }

        for stdout in [
            "",
            "state = running\n",
            "state = running\npid = 0\n",
            "state = running\npid = abc\n",
            "state = running\npid = -5\n",
            "state = running\npid = 1\npid = 2\n",
            "state = running\npid = 1\npid = 1\n",
            "state = not running\npid = 1\n",
            "state = unknown\n",
            "state = suspended\n",
        ] {
            let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok(stdout)]);
            let error = managed_pid_with(&spec, &mut runner).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidData,
                "stdout {stdout:?}"
            );
        }

        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::fail(
            113,
            "Could not find service \"io.puffkip.daemon\" in domain for port",
        )]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), None);

        let mut runner =
            ScriptedRunner::new(vec![ScriptedResponse::fail(1, "Could not find service")]);
        assert_eq!(managed_pid_with(&spec, &mut runner).unwrap(), None);

        let mut runner =
            ScriptedRunner::new(vec![ScriptedResponse::fail(1, "Operation not permitted")]);
        let error = managed_pid_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("Operation not permitted"));
    }

    #[test]
    fn systemd_maintenance_stop_rechecks_expected_pid_and_only_stops() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(Kind::Systemd, home);
        write_current_definition(&spec);
        let original = fs::read_to_string(&spec.definition_path).unwrap();

        let mut runner = ScriptedRunner::new(vec![
            ScriptedResponse::ok("555\n"),
            ScriptedResponse::ok(""),
        ]);
        maintenance_stop_with(&spec, 555, &mut runner).unwrap();
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&[
                        "--user",
                        "show",
                        "io.puffkip.daemon.service",
                        "--property=MainPID",
                        "--value"
                    ])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "stop", "io.puffkip.daemon.service"])
                ),
            ]
        );
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);
        assert!(spec.definition_path.exists());

        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok("556\n")]);
        let error = maintenance_stop_with(&spec, 555, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(runner.calls.len(), 1);
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);

        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok("0\n")]);
        let error = maintenance_stop_with(&spec, 555, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(runner.calls.len(), 1);
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);

        let mut runner = ScriptedRunner::new(vec![
            ScriptedResponse::ok("555\n"),
            ScriptedResponse::fail(1, "stop refused"),
        ]);
        let error = maintenance_stop_with(&spec, 555, &mut runner).unwrap_err();
        assert!(error.to_string().contains("stop refused"));
        assert_eq!(runner.calls.len(), 2);
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);
    }

    #[test]
    fn launchd_maintenance_stop_rechecks_expected_pid_and_only_boots_out() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(Kind::Launchd, home);
        write_current_definition(&spec);
        let original = fs::read_to_string(&spec.definition_path).unwrap();
        let target = spec.launchd_target();

        let mut runner = ScriptedRunner::new(vec![
            ScriptedResponse::ok("\tstate = running\n\tpid = 777\n"),
            ScriptedResponse::ok(""),
        ]);
        maintenance_stop_with(&spec, 777, &mut runner).unwrap();
        assert_eq!(
            runner.calls,
            vec![
                ("launchctl".to_string(), strings(&["print", &target])),
                ("launchctl".to_string(), strings(&["bootout", &target])),
            ]
        );
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);
        assert!(spec.definition_path.exists());

        let mut runner =
            ScriptedRunner::new(vec![ScriptedResponse::ok("state = running\npid = 778\n")]);
        let error = maintenance_stop_with(&spec, 777, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(runner.calls.len(), 1);
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);

        let mut runner =
            ScriptedRunner::new(vec![ScriptedResponse::fail(113, "Could not find service")]);
        let error = maintenance_stop_with(&spec, 777, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(runner.calls.len(), 1);

        let mut runner = ScriptedRunner::new(vec![
            ScriptedResponse::ok("state = running\npid = 777\n"),
            ScriptedResponse::fail(1, "bootout failed"),
        ]);
        let error = maintenance_stop_with(&spec, 777, &mut runner).unwrap_err();
        assert!(error.to_string().contains("bootout failed"));
        assert_eq!(runner.calls.len(), 2);
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);
    }

    fn exercise_maintenance_start(kind: Kind) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        write_current_definition(&spec);
        let link = write_stable_link(home);
        let original = fs::read_to_string(&spec.definition_path).unwrap();
        let mut runner = ScriptedRunner::new(vec![ScriptedResponse::ok("")]);
        maintenance_start_with(&spec, &mut runner).unwrap();
        let expected = match kind {
            Kind::Systemd => vec![(
                "systemctl".to_string(),
                strings(&["--user", "start", "io.puffkip.daemon.service"]),
            )],
            Kind::Launchd => {
                let domain = spec.launchd_domain();
                let path = spec.definition_path.to_str().unwrap();
                vec![(
                    "launchctl".to_string(),
                    strings(&["bootstrap", &domain, path]),
                )]
            }
        };
        assert_eq!(runner.calls, expected);
        assert_eq!(fs::read_to_string(&spec.definition_path).unwrap(), original);
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        write_stable_link(home);
        let mut runner = ScriptedRunner::new(Vec::new());
        let error = maintenance_start_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(runner.calls.is_empty());

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        let other_state = Spec::build_stable(
            kind,
            home.to_path_buf(),
            home.join("other-state"),
            current_uid(),
        )
        .unwrap();
        fs::create_dir_all(spec.definition_path.parent().unwrap()).unwrap();
        fs::write(&spec.definition_path, &other_state.content).unwrap();
        write_stable_link(home);
        let mut runner = ScriptedRunner::new(Vec::new());
        let error = maintenance_start_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(runner.calls.is_empty());

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        write_current_definition(&spec);
        let mut runner = ScriptedRunner::new(Vec::new());
        let error = maintenance_start_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(runner.calls.is_empty());

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        write_current_definition(&spec);
        let link = home.join(".local/bin/puffkip");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        fs::write(&link, b"not a symlink").unwrap();
        let mut runner = ScriptedRunner::new(Vec::new());
        let error = maintenance_start_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(runner.calls.is_empty());

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        write_current_definition(&spec);
        let link = home.join(".local/bin/puffkip");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(home.join("missing-target"), &link).unwrap();
        let mut runner = ScriptedRunner::new(Vec::new());
        let error = maintenance_start_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(runner.calls.is_empty());

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = stable_spec_for(kind, home);
        write_current_definition(&spec);
        let target = home.join("opt/puffkip-1/bin/puffkip");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"binary").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let link = home.join(".local/bin/puffkip");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&target, &link).unwrap();
        let mut runner = ScriptedRunner::new(Vec::new());
        let error = maintenance_start_with(&spec, &mut runner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn systemd_maintenance_start_validates_current_definition_and_stable_link() {
        exercise_maintenance_start(Kind::Systemd);
    }

    #[test]
    fn launchd_maintenance_start_validates_current_definition_and_stable_link() {
        exercise_maintenance_start(Kind::Launchd);
    }

    #[test]
    fn bounded_runner_returns_output_and_enforces_timeout() {
        let outcome = run_bounded(
            "/bin/sh",
            &strings(&["-c", "printf out; printf err >&2"]),
            Duration::from_secs(2),
            1024,
        )
        .unwrap();
        assert!(outcome.success);
        assert_eq!(outcome.stdout, "out");
        assert_eq!(outcome.stderr, "err");

        let error = run_bounded(
            "/bin/sh",
            &strings(&["-c", "exec sleep 5"]),
            Duration::from_millis(50),
            1024,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);

        let error = run_bounded(
            "/bin/sh",
            &strings(&["-c", "printf 1234567890"]),
            Duration::from_secs(2),
            4,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
    }
}
