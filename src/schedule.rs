//! Opt-in daily update schedule using a launchd agent on macOS or a systemd
//! user timer on Linux.
//!
//! Definitions are managed only when they carry the exact Puffkip marker and
//! the SHA-256 digest of the generated content. Foreign files and edited
//! managed files are refused. Changes are committed through `changes` so file
//! failures roll back, and manager failures restore or remove the files again.
//! Preview is the default; `--yes` applies changes.

use crate::brand::{NAME, SLUG, STATE_ENV};
use crate::changes::{self, Change, Node};
use crate::service::CommandOutcome;
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const SCHEDULE: &str = "io.puffkip.schedule";
const MARKER: &str = "puffkip-managed: io.puffkip.schedule";
const MAX_DEFINITION_BYTES: u64 = 1024 * 1024;
const MAX_MANAGER_CALLS: usize = 16;
const MAX_MANAGER_OUTPUT: usize = 64 * 1024;
const MAX_ERROR_CHARS: usize = 512;
const DAILY_HOUR: u8 = 9;
const DAILY_MINUTE: u8 = 0;

/// Scheduled update mode passed to the hidden `__scheduled` command.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Notify,
    Apply,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Apply => "apply",
        }
    }
}

/// Schedule actions. Enable and disable preview unless `--yes` is supplied.
#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Enable the opt-in daily update schedule.
    Enable {
        /// Scheduled action: notify only or apply updates.
        #[arg(long, value_enum)]
        mode: Mode,
        /// Apply the previewed files and manager registration.
        #[arg(long, conflicts_with = "dry_run")]
        yes: bool,
        /// Print the plan without touching files or calling the manager.
        #[arg(long)]
        dry_run: bool,
    },
    /// Disable and remove the managed daily update schedule.
    Disable {
        /// Apply the previewed removal.
        #[arg(long, conflicts_with = "dry_run")]
        yes: bool,
        /// Print the plan without touching files or calling the manager.
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect the managed schedule and manager registration.
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Launchd,
    Systemd,
}

impl Kind {
    fn current() -> io::Result<Self> {
        match std::env::consts::OS {
            "macos" => Ok(Self::Launchd),
            "linux" => Ok(Self::Systemd),
            _ => Err(io::Error::other("unsupported platform")),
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
enum Role {
    Launchd,
    SystemdService,
    SystemdTimer,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::Launchd => "launchd",
            Self::SystemdService => "systemd service",
            Self::SystemdTimer => "systemd timer",
        }
    }
}

#[derive(Clone, Debug)]
struct Spec {
    kind: Kind,
    home: PathBuf,
    state_home: PathBuf,
    codex_home: Option<PathBuf>,
    path_env: String,
    binary: PathBuf,
    uid: u32,
}

impl Spec {
    fn from_environment(kind: Kind) -> io::Result<Self> {
        let home = crate::distribution::home()?;
        let state_home = match env::var_os(STATE_ENV) {
            Some(value) => PathBuf::from(value),
            None => home.join(format!(".{SLUG}")),
        };
        let codex_home = env::var_os("CODEX_HOME").map(PathBuf::from);
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        Self::build(kind, home, state_home, codex_home, uid)
    }

    fn build(
        kind: Kind,
        home: PathBuf,
        state_home: PathBuf,
        codex_home: Option<PathBuf>,
        uid: u32,
    ) -> io::Result<Self> {
        require_absolute(&home, "HOME")?;
        require_absolute(&state_home, STATE_ENV)?;
        if let Some(codex) = &codex_home {
            require_absolute(codex, "CODEX_HOME")?;
        }
        path_text(&home)?;
        path_text(&state_home)?;
        if let Some(codex) = &codex_home {
            path_text(codex)?;
        }
        let binary = home.join(".local").join("bin").join(SLUG);
        path_text(&binary)?;
        let path_env = trusted_path(kind, &home)?;
        Ok(Self {
            kind,
            home,
            state_home,
            codex_home,
            path_env,
            binary,
            uid,
        })
    }

    fn definition_paths(&self) -> Vec<(PathBuf, Role)> {
        definition_paths(self.kind, &self.home)
    }

    fn launchd_domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    fn launchd_target(&self) -> String {
        format!("gui/{}/{}", self.uid, SCHEDULE)
    }

    fn systemd_timer(&self) -> String {
        format!("{SCHEDULE}.timer")
    }
}

fn launchd_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{SCHEDULE}.plist"))
}

fn systemd_user_dir(home: &Path) -> PathBuf {
    home.join(".config").join("systemd").join("user")
}

fn systemd_service_path(home: &Path) -> PathBuf {
    systemd_user_dir(home).join(format!("{SCHEDULE}.service"))
}

fn systemd_timer_path(home: &Path) -> PathBuf {
    systemd_user_dir(home).join(format!("{SCHEDULE}.timer"))
}

fn definition_paths(kind: Kind, home: &Path) -> Vec<(PathBuf, Role)> {
    match kind {
        Kind::Launchd => vec![(launchd_path(home), Role::Launchd)],
        Kind::Systemd => vec![
            (systemd_service_path(home), Role::SystemdService),
            (systemd_timer_path(home), Role::SystemdTimer),
        ],
    }
}

fn trusted_path(kind: Kind, home: &Path) -> io::Result<String> {
    let local = path_text(&home.join(".local").join("bin"))?.to_owned();
    let system = match kind {
        Kind::Launchd => "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        Kind::Systemd => "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
    };
    Ok(format!("{local}:{system}"))
}

fn digest_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn launchd_marker(digest: &str) -> String {
    format!("<!-- {MARKER} sha256={digest} -->")
}

fn wrap_systemd(body: &str) -> String {
    let digest = digest_hex(body.as_bytes());
    format!("# {MARKER} sha256={digest}\n{body}")
}

fn xml_escape(value: &str) -> io::Result<String> {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_control() {
            return Err(invalid_input(
                "schedule path must not contain control characters",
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
            "schedule path must not contain control characters",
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

fn launchd_definition(spec: &Spec, mode: Mode) -> io::Result<String> {
    let binary = xml_escape(path_text(&spec.binary)?)?;
    let home = xml_escape(path_text(&spec.home)?)?;
    let state = xml_escape(path_text(&spec.state_home)?)?;
    let path_env = xml_escape(&spec.path_env)?;
    let codex = match &spec.codex_home {
        Some(path) => Some(xml_escape(path_text(path)?)?),
        None => None,
    };
    let mut environment = format!(
        "    <key>HOME</key>\n    <string>{home}</string>\n    <key>{STATE_ENV}</key>\n    <string>{state}</string>\n"
    );
    if let Some(codex) = codex {
        environment.push_str(&format!(
            "    <key>CODEX_HOME</key>\n    <string>{codex}</string>\n"
        ));
    }
    environment.push_str(&format!(
        "    <key>PATH</key>\n    <string>{path_env}</string>\n"
    ));
    let mode = mode.name();
    let body = format!(
        "<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n\
  <string>{SCHEDULE}</string>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{binary}</string>\n\
    <string>__scheduled</string>\n\
    <string>{mode}</string>\n\
  </array>\n\
  <key>EnvironmentVariables</key>\n\
  <dict>\n\
{environment}  </dict>\n\
  <key>StartCalendarInterval</key>\n\
  <dict>\n\
    <key>Hour</key>\n\
    <integer>{DAILY_HOUR}</integer>\n\
    <key>Minute</key>\n\
    <integer>{DAILY_MINUTE}</integer>\n\
  </dict>\n\
  <key>ProcessType</key>\n\
  <string>Background</string>\n\
</dict>\n\
</plist>\n"
    );
    let prefix = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";
    let bare = format!("{prefix}{body}");
    let digest = digest_hex(bare.as_bytes());
    Ok(format!("{prefix}{}\n{body}", launchd_marker(&digest)))
}

fn systemd_service_body(spec: &Spec, mode: Mode) -> io::Result<String> {
    let binary = systemd_escape(path_text(&spec.binary)?, true)?;
    let home = path_text(&spec.home)?;
    let state = path_text(&spec.state_home)?;
    let mut environment = String::new();
    for (key, value) in [("HOME", home), (STATE_ENV, state)] {
        let entry = format!("{key}={value}");
        environment.push_str(&format!("Environment={}\n", systemd_escape(&entry, false)?));
    }
    if let Some(codex) = &spec.codex_home {
        let entry = format!("CODEX_HOME={}", path_text(codex)?);
        environment.push_str(&format!("Environment={}\n", systemd_escape(&entry, false)?));
    }
    let entry = format!("PATH={}", spec.path_env);
    environment.push_str(&format!("Environment={}\n", systemd_escape(&entry, false)?));
    let mode = mode.name();
    Ok(format!(
        "[Unit]\n\
Description={NAME} daily scheduled updates\n\
\n\
[Service]\n\
Type=oneshot\n\
ExecStart={binary} \"__scheduled\" \"{mode}\"\n\
{environment}"
    ))
}

fn systemd_timer_body() -> String {
    format!(
        "[Unit]\n\
Description={NAME} daily scheduled updates timer\n\
\n\
[Timer]\n\
OnCalendar=daily\n\
Persistent=true\n\
Unit={SCHEDULE}.service\n\
\n\
[Install]\n\
WantedBy=timers.target\n"
    )
}

fn desired_files(spec: &Spec, mode: Mode) -> io::Result<Vec<DesiredFile>> {
    match spec.kind {
        Kind::Launchd => Ok(vec![DesiredFile {
            path: launchd_path(&spec.home),
            content: launchd_definition(spec, mode)?,
            role: Role::Launchd,
        }]),
        Kind::Systemd => Ok(vec![
            DesiredFile {
                path: systemd_service_path(&spec.home),
                content: wrap_systemd(&systemd_service_body(spec, mode)?),
                role: Role::SystemdService,
            },
            DesiredFile {
                path: systemd_timer_path(&spec.home),
                content: wrap_systemd(&systemd_timer_body()),
                role: Role::SystemdTimer,
            },
        ]),
    }
}

struct DesiredFile {
    path: PathBuf,
    content: String,
    role: Role,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ownership {
    Foreign,
    Edited,
    Owned,
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn launchd_ownership(text: &str) -> Ownership {
    let prefix = format!("<!-- {MARKER} sha256=");
    let mut marker_count = 0usize;
    let mut digest = None;
    let mut remaining = String::with_capacity(text.len());
    for chunk in text.split_inclusive('\n') {
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        if line.starts_with("<!-- puffkip-managed:") {
            marker_count += 1;
            if let Some(rest) = line.strip_prefix(&prefix)
                && let Some(hash) = rest.strip_suffix(" -->")
                && is_sha256(hash)
            {
                digest = Some(hash.to_string());
            }
        } else {
            remaining.push_str(chunk);
        }
    }
    if marker_count == 0 {
        return Ownership::Foreign;
    }
    if marker_count != 1 {
        return Ownership::Edited;
    }
    let Some(hash) = digest else {
        return Ownership::Edited;
    };
    if remaining.contains(MARKER) || digest_hex(remaining.as_bytes()) != hash {
        return Ownership::Edited;
    }
    Ownership::Owned
}

fn systemd_ownership(text: &str) -> Ownership {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    if !first.starts_with("# puffkip-managed:") {
        return Ownership::Foreign;
    }
    let prefix = format!("# {MARKER} sha256=");
    let Some(hash) = first.strip_prefix(&prefix) else {
        return Ownership::Edited;
    };
    if !is_sha256(hash) || rest.contains(MARKER) || digest_hex(rest.as_bytes()) != hash {
        return Ownership::Edited;
    }
    Ownership::Owned
}

fn structure_ok(kind: Kind, role: Role, text: &str) -> bool {
    match (kind, role) {
        (Kind::Launchd, Role::Launchd) => {
            text.contains("<key>Label</key>")
                && text.contains(&format!("<string>{SCHEDULE}</string>"))
                && text.contains("<key>StartCalendarInterval</key>")
                && text.contains("<string>__scheduled</string>")
        }
        (Kind::Systemd, Role::SystemdService) => {
            text.contains("\n[Service]\n")
                && text.contains("ExecStart=")
                && text.contains("__scheduled")
                && !text.contains("\n[Timer]\n")
        }
        (Kind::Systemd, Role::SystemdTimer) => {
            text.contains("\n[Timer]\n")
                && text.contains("OnCalendar=daily")
                && text.contains(&format!("Unit={SCHEDULE}.service"))
                && !text.contains("\n[Service]\n")
        }
        _ => false,
    }
}

fn ownership(kind: Kind, role: Role, text: &str) -> Ownership {
    let marker = match kind {
        Kind::Launchd => launchd_ownership(text),
        Kind::Systemd => systemd_ownership(text),
    };
    if marker != Ownership::Owned {
        return marker;
    }
    if structure_ok(kind, role, text) {
        Ownership::Owned
    } else {
        Ownership::Edited
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DefinitionState {
    Missing,
    Owned(String),
    Foreign,
    Edited,
}

fn inspect_definition(path: &Path, kind: Kind, role: Role) -> io::Result<DefinitionState> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(DefinitionState::Foreign),
        Ok(meta) if meta.is_file() && meta.len() > MAX_DEFINITION_BYTES => {
            return Err(refuse(format!(
                "schedule definition exceeds size limit: {}",
                path.display()
            )));
        }
        _ => {}
    }
    let node = changes::read(path)?;
    match node {
        Node::Missing => Ok(DefinitionState::Missing),
        Node::Link(_) => Ok(DefinitionState::Foreign),
        Node::File(bytes) => {
            if bytes.len() as u64 > MAX_DEFINITION_BYTES {
                return Err(refuse(format!(
                    "schedule definition exceeds size limit: {}",
                    path.display()
                )));
            }
            let Ok(text) = String::from_utf8(bytes) else {
                return Ok(DefinitionState::Foreign);
            };
            Ok(match ownership(kind, role, &text) {
                Ownership::Owned => DefinitionState::Owned(text),
                Ownership::Edited => DefinitionState::Edited,
                Ownership::Foreign => DefinitionState::Foreign,
            })
        }
    }
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn refuse(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

fn require_absolute(path: &Path, label: &str) -> io::Result<()> {
    if !path.is_absolute() || path == Path::new("/") {
        return Err(invalid_input(format!(
            "{label} must be an absolute non-root path"
        )));
    }
    Ok(())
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

trait Runner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome>;
}

struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
        crate::service::run_bounded(
            program,
            args,
            std::time::Duration::from_secs(10),
            MAX_MANAGER_OUTPUT,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScheduleStatus {
    active: bool,
    detail: Option<String>,
}

trait Manager {
    fn activate(&mut self, spec: &Spec) -> io::Result<()>;
    fn deactivate(&mut self, spec: &Spec) -> io::Result<()>;
    fn status(&mut self, spec: &Spec) -> io::Result<ScheduleStatus>;
    fn restore(&mut self, spec: &Spec, previous_installed: bool) -> io::Result<()>;
}

struct SystemManager<'a> {
    kind: Kind,
    runner: &'a mut dyn Runner,
    calls: usize,
}

impl<'a> SystemManager<'a> {
    fn new(kind: Kind, runner: &'a mut dyn Runner) -> Self {
        Self {
            kind,
            runner,
            calls: 0,
        }
    }

    fn call(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
        if self.calls >= MAX_MANAGER_CALLS {
            return Err(io::Error::other("manager call limit reached"));
        }
        self.calls += 1;
        self.runner.run(program, args)
    }

    fn checked(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
        let outcome = self.call(program, args)?;
        if outcome.success {
            return Ok(outcome);
        }
        let raw = if !outcome.stderr.is_empty() {
            outcome.stderr.as_str()
        } else if !outcome.stdout.is_empty() {
            outcome.stdout.as_str()
        } else {
            "command failed"
        };
        let detail: String = raw.chars().take(MAX_ERROR_CHARS).collect();
        let code = outcome
            .code
            .map_or_else(|| "unknown".to_string(), |value| value.to_string());
        Err(io::Error::other(format!(
            "{program} failed (exit {code}): {}",
            detail.trim()
        )))
    }

    fn systemctl_call(&mut self, args: &[&str]) -> io::Result<CommandOutcome> {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("--user".to_string());
        full.extend(args.iter().map(|value| (*value).to_string()));
        self.call("systemctl", &full)
    }

    fn systemctl_checked(&mut self, args: &[&str]) -> io::Result<CommandOutcome> {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("--user".to_string());
        full.extend(args.iter().map(|value| (*value).to_string()));
        self.checked("systemctl", &full)
    }

    fn launchd_loaded(&mut self, spec: &Spec) -> io::Result<bool> {
        let args = vec!["print".to_string(), spec.launchd_target()];
        let outcome = self.call("launchctl", &args)?;
        Ok(outcome.success)
    }
}

impl Manager for SystemManager<'_> {
    fn activate(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                if self.launchd_loaded(spec)? {
                    let args = vec!["bootout".to_string(), spec.launchd_target()];
                    self.checked("launchctl", &args)?;
                }
                let enable = vec!["enable".to_string(), spec.launchd_target()];
                self.checked("launchctl", &enable)?;
                let path = path_text(&launchd_path(&spec.home))?.to_string();
                let bootstrap = vec!["bootstrap".to_string(), spec.launchd_domain(), path];
                self.checked("launchctl", &bootstrap)?;
            }
            Kind::Systemd => {
                self.systemctl_checked(&["daemon-reload"])?;
                let timer = spec.systemd_timer();
                self.systemctl_checked(&["enable", "--now", &timer])?;
            }
        }
        Ok(())
    }

    fn deactivate(&mut self, spec: &Spec) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                if self.launchd_loaded(spec)? {
                    let args = vec!["bootout".to_string(), spec.launchd_target()];
                    self.checked("launchctl", &args)?;
                }
            }
            Kind::Systemd => {
                let timer = spec.systemd_timer();
                self.systemctl_checked(&["disable", "--now", &timer])?;
                self.systemctl_checked(&["daemon-reload"])?;
            }
        }
        Ok(())
    }

    fn status(&mut self, spec: &Spec) -> io::Result<ScheduleStatus> {
        match self.kind {
            Kind::Launchd => {
                let args = vec!["print".to_string(), spec.launchd_target()];
                let outcome = self.call("launchctl", &args)?;
                let active = outcome.success;
                Ok(ScheduleStatus {
                    active,
                    detail: Some(if active { "loaded" } else { "not loaded" }.to_string()),
                })
            }
            Kind::Systemd => {
                let timer = spec.systemd_timer();
                let outcome = self.systemctl_call(&["is-active", &timer])?;
                let state = outcome.stdout.trim();
                let active = outcome.success && state == "active";
                let detail = if state.is_empty() {
                    if outcome.success {
                        "active".to_string()
                    } else {
                        "inactive".to_string()
                    }
                } else {
                    state.to_string()
                };
                Ok(ScheduleStatus {
                    active,
                    detail: Some(detail),
                })
            }
        }
    }

    fn restore(&mut self, spec: &Spec, previous_installed: bool) -> io::Result<()> {
        match self.kind {
            Kind::Launchd => {
                if self.launchd_loaded(spec)? {
                    let args = vec!["bootout".to_string(), spec.launchd_target()];
                    self.checked("launchctl", &args)?;
                }
                if previous_installed {
                    let enable = vec!["enable".to_string(), spec.launchd_target()];
                    self.checked("launchctl", &enable)?;
                    let path = path_text(&launchd_path(&spec.home))?.to_string();
                    let bootstrap = vec!["bootstrap".to_string(), spec.launchd_domain(), path];
                    self.checked("launchctl", &bootstrap)?;
                }
            }
            Kind::Systemd => {
                let timer = spec.systemd_timer();
                if previous_installed {
                    self.systemctl_checked(&["daemon-reload"])?;
                    self.systemctl_checked(&["enable", "--now", &timer])?;
                } else {
                    let _ = self.systemctl_call(&["disable", "--now", &timer]);
                    self.systemctl_checked(&["daemon-reload"])?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct Report {
    action: &'static str,
    mode: Option<Mode>,
    dry_run: bool,
    result: String,
    installed: bool,
    active: Option<bool>,
    detail: Option<String>,
    steps: Vec<String>,
}

fn rollback_changes(changes: &[Change]) -> Option<io::Error> {
    if changes.is_empty() {
        return None;
    }
    let inverse: Vec<Change> = changes
        .iter()
        .rev()
        .map(|change| Change {
            path: change.path.clone(),
            before: change.after.clone(),
            after: change.before.clone(),
        })
        .collect();
    changes::commit(&inverse).err()
}

fn combine_failure(
    primary: io::Error,
    files: Option<io::Error>,
    manager: Option<io::Error>,
) -> io::Error {
    let kind = primary.kind();
    let mut message = primary.to_string();
    if let Some(error) = files {
        message.push_str(&format!("; file rollback failed: {error}"));
    }
    if let Some(error) = manager {
        message.push_str(&format!("; manager rollback failed: {error}"));
    }
    io::Error::new(kind, message)
}

fn append_activate_steps(spec: &Spec, steps: &mut Vec<String>) {
    match spec.kind {
        Kind::Launchd => {
            steps.push(format!("load launchd agent {}", spec.launchd_target()));
        }
        Kind::Systemd => {
            steps.push("reload systemd user manager".to_string());
            steps.push(format!(
                "enable and start systemd user timer {}",
                spec.systemd_timer()
            ));
        }
    }
}

fn append_deactivate_steps(spec: &Spec, steps: &mut Vec<String>) {
    match spec.kind {
        Kind::Launchd => {
            steps.push(format!("unload launchd agent {}", spec.launchd_target()));
        }
        Kind::Systemd => {
            steps.push(format!(
                "disable and stop systemd user timer {}",
                spec.systemd_timer()
            ));
            steps.push("reload systemd user manager".to_string());
        }
    }
}

fn enable<M: Manager>(
    spec: &Spec,
    mode: Mode,
    apply: bool,
    json: bool,
    manager: &mut M,
    out: &mut dyn Write,
) -> io::Result<i32> {
    let desired = desired_files(spec, mode)?;
    let mut states = Vec::with_capacity(desired.len());
    for file in &desired {
        let state = inspect_definition(&file.path, spec.kind, file.role)?;
        match &state {
            DefinitionState::Foreign => {
                return Err(refuse(format!(
                    "refusing foreign schedule definition {}",
                    file.path.display()
                )));
            }
            DefinitionState::Edited => {
                return Err(refuse(format!(
                    "refusing edited managed schedule definition {}",
                    file.path.display()
                )));
            }
            DefinitionState::Missing | DefinitionState::Owned(_) => {}
        }
        states.push(state);
    }
    let installed_before = states
        .iter()
        .any(|state| matches!(state, DefinitionState::Owned(_)));
    let mut changes = Vec::new();
    let mut steps = Vec::new();
    for (file, state) in desired.iter().zip(states.iter()) {
        match state {
            DefinitionState::Missing => {
                steps.push(format!(
                    "write managed {} definition {}",
                    file.role.label(),
                    file.path.display()
                ));
                changes.push(Change {
                    path: file.path.clone(),
                    before: Node::Missing,
                    after: Node::File(file.content.clone().into_bytes()),
                });
            }
            DefinitionState::Owned(text) if text == &file.content => {
                steps.push(format!(
                    "keep managed {} definition {}",
                    file.role.label(),
                    file.path.display()
                ));
            }
            DefinitionState::Owned(text) => {
                steps.push(format!(
                    "update managed {} definition {}",
                    file.role.label(),
                    file.path.display()
                ));
                changes.push(Change {
                    path: file.path.clone(),
                    before: Node::File(text.clone().into_bytes()),
                    after: Node::File(file.content.clone().into_bytes()),
                });
            }
            DefinitionState::Foreign | DefinitionState::Edited => unreachable!(),
        }
    }
    append_activate_steps(spec, &mut steps);
    if !apply {
        let report = Report {
            action: "enable",
            mode: Some(mode),
            dry_run: true,
            result: "plan".to_string(),
            installed: installed_before,
            active: None,
            detail: None,
            steps,
        };
        write_report(spec, &report, json, out)?;
        return Ok(0);
    }
    if !changes.is_empty() {
        changes::commit(&changes)?;
    }
    if let Err(error) = manager.activate(spec) {
        let files = rollback_changes(&changes);
        let restore = manager.restore(spec, installed_before).err();
        return Err(combine_failure(error, files, restore));
    }
    let report = Report {
        action: "enable",
        mode: Some(mode),
        dry_run: false,
        result: "enabled".to_string(),
        installed: true,
        active: None,
        detail: None,
        steps: Vec::new(),
    };
    write_report(spec, &report, json, out)?;
    Ok(0)
}

fn disable<M: Manager>(
    spec: &Spec,
    apply: bool,
    json: bool,
    manager: &mut M,
    out: &mut dyn Write,
) -> io::Result<i32> {
    let definitions = spec.definition_paths();
    let mut states = Vec::with_capacity(definitions.len());
    for (path, role) in &definitions {
        let state = inspect_definition(path, spec.kind, *role)?;
        match &state {
            DefinitionState::Foreign => {
                return Err(refuse(format!(
                    "refusing foreign schedule definition {}",
                    path.display()
                )));
            }
            DefinitionState::Edited => {
                return Err(refuse(format!(
                    "refusing edited managed schedule definition {}",
                    path.display()
                )));
            }
            DefinitionState::Missing | DefinitionState::Owned(_) => {}
        }
        states.push((path, role, state));
    }
    let mut changes = Vec::new();
    let mut steps = Vec::new();
    let mut owned = Vec::new();
    for (path, role, state) in states {
        if let DefinitionState::Owned(text) = state {
            owned.push((path.clone(), *role));
            changes.push(Change {
                path: path.clone(),
                before: Node::File(text.into_bytes()),
                after: Node::Missing,
            });
        }
    }
    let installed_before = !owned.is_empty();
    if !installed_before {
        steps.push("no installed definition; nothing to remove".to_string());
    } else {
        append_deactivate_steps(spec, &mut steps);
        for (path, role) in &owned {
            steps.push(format!(
                "remove managed {} definition {}",
                role.label(),
                path.display()
            ));
        }
    }
    if !apply {
        let report = Report {
            action: "disable",
            mode: None,
            dry_run: true,
            result: "plan".to_string(),
            installed: installed_before,
            active: None,
            detail: None,
            steps,
        };
        write_report(spec, &report, json, out)?;
        return Ok(0);
    }
    if !installed_before {
        let report = Report {
            action: "disable",
            mode: None,
            dry_run: false,
            result: "not-installed".to_string(),
            installed: false,
            active: Some(false),
            detail: Some("not installed".to_string()),
            steps: Vec::new(),
        };
        write_report(spec, &report, json, out)?;
        return Ok(0);
    }
    if let Some(notice) = crate::distribution::notice_removal(&spec.home)? {
        changes.push(notice)
    }
    manager.deactivate(spec)?;
    if let Err(error) = changes::commit(&changes) {
        let restore = manager.restore(spec, true).err();
        return Err(combine_failure(error, None, restore));
    }
    let report = Report {
        action: "disable",
        mode: None,
        dry_run: false,
        result: "disabled".to_string(),
        installed: false,
        active: Some(false),
        detail: Some("disabled".to_string()),
        steps: Vec::new(),
    };
    write_report(spec, &report, json, out)?;
    Ok(0)
}

fn status<M: Manager>(
    spec: &Spec,
    json: bool,
    manager: &mut M,
    out: &mut dyn Write,
) -> io::Result<i32> {
    let definitions = spec.definition_paths();
    let mut any_owned = false;
    let mut any_foreign = false;
    let mut any_edited = false;
    for (path, role) in &definitions {
        match inspect_definition(path, spec.kind, *role)? {
            DefinitionState::Missing => {}
            DefinitionState::Owned(_) => any_owned = true,
            DefinitionState::Foreign => any_foreign = true,
            DefinitionState::Edited => any_edited = true,
        }
    }
    let report = if any_foreign || any_edited {
        Report {
            action: "status",
            mode: None,
            dry_run: false,
            result: if any_edited { "edited" } else { "foreign" }.to_string(),
            installed: false,
            active: None,
            detail: Some("foreign or edited definition present; refusing management".to_string()),
            steps: Vec::new(),
        }
    } else if !any_owned {
        Report {
            action: "status",
            mode: None,
            dry_run: false,
            result: "not-installed".to_string(),
            installed: false,
            active: Some(false),
            detail: Some("not installed".to_string()),
            steps: Vec::new(),
        }
    } else {
        let status = manager.status(spec)?;
        let mode = if matches_mode_for(spec, Mode::Notify)? {
            Some(Mode::Notify)
        } else if matches_mode_for(spec, Mode::Apply)? {
            Some(Mode::Apply)
        } else {
            None
        };
        Report {
            action: "status",
            mode,
            dry_run: false,
            result: if status.active {
                "active".to_string()
            } else {
                "inactive".to_string()
            },
            installed: true,
            active: Some(status.active),
            detail: status.detail,
            steps: Vec::new(),
        }
    };
    write_report(spec, &report, json, out)?;
    Ok(0)
}

fn execute_with<M: Manager>(
    spec: &Spec,
    cmd: Command,
    json: bool,
    manager: &mut M,
    out: &mut dyn Write,
) -> io::Result<i32> {
    match cmd {
        Command::Enable { mode, yes, dry_run } => {
            enable(spec, mode, yes && !dry_run, json, manager, out)
        }
        Command::Disable { yes, dry_run } => disable(spec, yes && !dry_run, json, manager, out),
        Command::Status => status(spec, json, manager, out),
    }
}

fn write_report(spec: &Spec, report: &Report, json: bool, out: &mut dyn Write) -> io::Result<()> {
    let files = spec
        .definition_paths()
        .into_iter()
        .map(|(path, _)| path_text(&path).map(str::to_owned))
        .collect::<io::Result<Vec<_>>>()?;
    let binary = path_text(&spec.binary)?;
    let home = path_text(&spec.home)?;
    let state_home = path_text(&spec.state_home)?;
    let codex_home = match &spec.codex_home {
        Some(path) => Some(path_text(path)?.to_string()),
        None => None,
    };
    if json {
        let value = serde_json::json!({
            "action": report.action,
            "schedule": SCHEDULE,
            "manager": spec.kind.name(),
            "mode": report.mode.map(|mode| mode.name()),
            "dry_run": report.dry_run,
            "result": &report.result,
            "installed": report.installed,
            "active": report.active,
            "detail": &report.detail,
            "files": &files,
            "binary": binary,
            "home": home,
            "state_home": state_home,
            "codex_home": codex_home,
            "path": &spec.path_env,
            "steps": &report.steps,
        });
        serde_json::to_writer(&mut *out, &value).map_err(io::Error::other)?;
        writeln!(out)?;
    } else {
        writeln!(out, "schedule: {SCHEDULE} ({})", spec.kind.name())?;
        writeln!(out, "action: {}", report.action)?;
        if let Some(mode) = report.mode {
            writeln!(out, "update mode: {}", mode.name())?;
        }
        if report.dry_run {
            writeln!(out, "dry-run: yes")?;
        }
        writeln!(out, "result: {}", report.result)?;
        writeln!(out, "installed: {}", yes_no(report.installed))?;
        if let Some(active) = report.active {
            writeln!(out, "active: {}", yes_no(active))?;
        }
        if let Some(detail) = &report.detail {
            writeln!(out, "detail: {detail}")?;
        }
        writeln!(out, "files:")?;
        for file in &files {
            writeln!(out, "  {file}")?;
        }
        writeln!(out, "binary: {binary}")?;
        writeln!(out, "home: {home}")?;
        writeln!(out, "state home: {state_home}")?;
        if let Some(codex) = codex_home {
            writeln!(out, "codex home: {codex}")?;
        }
        writeln!(out, "PATH: {}", spec.path_env)?;
        if !report.steps.is_empty() {
            writeln!(out, "steps:")?;
            for (index, step) in report.steps.iter().enumerate() {
                writeln!(out, "  {}. {step}", index + 1)?;
            }
        }
    }
    Ok(())
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn installed_for(kind: Kind, home: &Path) -> io::Result<bool> {
    for (path, _) in definition_paths(kind, home) {
        match changes::read(&path)? {
            Node::Missing => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
}

/// Whether any schedule definition path currently exists. Used to guard
/// uninstall so the managed schedule is disabled first.
pub fn installed() -> io::Result<bool> {
    let kind = Kind::current()?;
    let home = crate::distribution::home()?;
    installed_for(kind, &home)
}

fn parse_mode(value: &str) -> io::Result<Mode> {
    match value {
        "notify" => Ok(Mode::Notify),
        "apply" => Ok(Mode::Apply),
        _ => Err(invalid_input("expected schedule mode notify or apply")),
    }
}

fn matches_mode_for(spec: &Spec, mode: Mode) -> io::Result<bool> {
    for file in desired_files(spec, mode)? {
        match inspect_definition(&file.path, spec.kind, file.role)? {
            DefinitionState::Owned(text) if text == file.content => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Verify installed definitions fully match the requested mode and the
/// current home, state, Codex and binary paths.
pub(crate) fn matches_mode(mode: &str) -> io::Result<bool> {
    let mode = parse_mode(mode)?;
    let kind = Kind::current()?;
    let spec = Spec::from_environment(kind)?;
    matches_mode_for(&spec, mode)
}

pub(crate) fn configured_mode() -> io::Result<&'static str> {
    if !installed()? {
        return Ok("off");
    }
    for name in ["notify", "apply"] {
        if matches_mode(name)? {
            return Ok(name);
        }
    }
    Err(io::Error::other(
        "Unrecognized schedule. Inspect with puffkip updates status.",
    ))
}
pub(crate) fn change_mode(expected: &str, next: &str) -> io::Result<()> {
    if next != "off" {
        crate::onboard::require_release()?;
    }
    let _guard = crate::distribution::schedule_guard()?;
    if configured_mode()? != expected {
        return Err(io::Error::other("Schedule changed. Reopen to review."));
    }
    let kind = Kind::current()?;
    let spec = Spec::from_environment(kind)?;
    let cmd = if next == "off" {
        Command::Disable {
            yes: true,
            dry_run: false,
        }
    } else {
        Command::Enable {
            mode: parse_mode(next)?,
            yes: true,
            dry_run: false,
        }
    };
    let mut runner = SystemRunner;
    let mut manager = SystemManager::new(kind, &mut runner);
    match execute_with(&spec, cmd, true, &mut manager, &mut io::sink())? {
        0 => Ok(()),
        _ => Err(io::Error::other("Schedule change failed")),
    }
}

/// Execute one schedule action and return the process exit code.
pub fn execute(cmd: Command, json: bool) -> io::Result<i32> {
    if matches!(cmd, Command::Enable { .. }) {
        crate::onboard::require_release()?;
    }
    let kind = Kind::current()?;
    let spec = Spec::from_environment(kind)?;
    let _guard = match &cmd {
        Command::Enable { yes: true, .. } | Command::Disable { yes: true, .. } => {
            Some(crate::distribution::schedule_guard()?)
        }
        _ => None,
    };
    let mut runner = SystemRunner;
    let mut manager = SystemManager::new(kind, &mut runner);
    let mut out = io::stdout().lock();
    execute_with(&spec, cmd, json, &mut manager, &mut out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn spec_for(kind: Kind, home: &Path) -> Spec {
        Spec::build(
            kind,
            home.to_path_buf(),
            home.join(".puffkip"),
            None,
            current_uid(),
        )
        .unwrap()
    }

    fn current_uid() -> u32 {
        // SAFETY: geteuid has no preconditions and does not mutate state.
        unsafe { libc::geteuid() }
    }

    #[derive(Default)]
    struct FakeManager {
        calls: Vec<String>,
        restores: Vec<bool>,
        active: bool,
        activate_failure: bool,
        deactivate_failure: bool,
    }

    impl Manager for FakeManager {
        fn activate(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("activate".to_string());
            if self.activate_failure {
                return Err(io::Error::other("injected activate failure"));
            }
            self.active = true;
            Ok(())
        }

        fn deactivate(&mut self, _spec: &Spec) -> io::Result<()> {
            self.calls.push("deactivate".to_string());
            if self.deactivate_failure {
                return Err(io::Error::other("injected deactivate failure"));
            }
            self.active = false;
            Ok(())
        }

        fn status(&mut self, _spec: &Spec) -> io::Result<ScheduleStatus> {
            self.calls.push("status".to_string());
            Ok(ScheduleStatus {
                active: self.active,
                detail: Some("fake".to_string()),
            })
        }

        fn restore(&mut self, _spec: &Spec, previous_installed: bool) -> io::Result<()> {
            self.calls.push("restore".to_string());
            self.restores.push(previous_installed);
            self.active = previous_installed;
            Ok(())
        }
    }

    struct FakeRunner {
        calls: Vec<(String, Vec<String>)>,
        loaded: bool,
        active: bool,
        failures: VecDeque<String>,
        fail_on: Option<(String, String)>,
    }

    impl FakeRunner {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                loaded: false,
                active: false,
                failures: VecDeque::new(),
                fail_on: None,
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

        fn failure(message: &str) -> CommandOutcome {
            CommandOutcome {
                success: false,
                code: Some(1),
                stdout: String::new(),
                stderr: message.to_string(),
            }
        }
    }

    impl Runner for FakeRunner {
        fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutcome> {
            self.calls.push((program.to_string(), args.to_vec()));
            if let Some((fail_program, fail_arg)) = &self.fail_on
                && fail_program == program
                && args.iter().any(|arg| arg == fail_arg)
            {
                return Ok(Self::failure("injected manager failure"));
            }
            if let Some(failure) = self.failures.pop_front() {
                return Ok(Self::failure(&failure));
            }
            if program == "launchctl" {
                if args.first().is_some_and(|arg| arg == "print") {
                    return Ok(if self.loaded {
                        CommandOutcome {
                            success: true,
                            code: Some(0),
                            stdout: "state = waiting".to_string(),
                            stderr: String::new(),
                        }
                    } else {
                        Self::failure("not loaded")
                    });
                }
                if args.first().is_some_and(|arg| arg == "bootout") {
                    self.loaded = false;
                    return Ok(Self::success());
                }
                if args.first().is_some_and(|arg| arg == "bootstrap") {
                    self.loaded = true;
                    return Ok(Self::success());
                }
                return Ok(Self::success());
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

    #[test]
    fn mode_values_parse() {
        assert_eq!(
            <Mode as clap::ValueEnum>::from_str("notify", false).unwrap(),
            Mode::Notify
        );
        assert_eq!(
            <Mode as clap::ValueEnum>::from_str("apply", false).unwrap(),
            Mode::Apply
        );
        assert!(<Mode as clap::ValueEnum>::from_str("other", false).is_err());
    }

    #[test]
    fn launchd_definition_uses_stable_binary_and_escapes_environment() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let state = home.join("state & < > \" '");
        let codex = home.join("codex & '");
        let spec = Spec::build(
            Kind::Launchd,
            home.clone(),
            state,
            Some(codex),
            current_uid(),
        )
        .unwrap();
        let files = desired_files(&spec, Mode::Notify).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, launchd_path(&home));
        assert_eq!(files[0].role, Role::Launchd);
        let content = &files[0].content;
        assert!(content.contains(&format!(
            "<string>{}</string>",
            home.join(".local/bin/puffkip").display()
        )));
        assert!(content.contains("<string>__scheduled</string>"));
        assert!(content.contains("<string>notify</string>"));
        assert!(content.contains("<key>HOME</key>"));
        assert!(content.contains("<key>PUFFKIP_HOME</key>"));
        assert!(content.contains("<key>CODEX_HOME</key>"));
        assert!(content.contains("<key>PATH</key>"));
        assert!(content.contains("&amp; &lt; &gt; &quot; &apos;"));
        assert!(content.contains("<key>StartCalendarInterval</key>"));
        assert_eq!(
            ownership(Kind::Launchd, Role::Launchd, content),
            Ownership::Owned
        );
        assert!(files[0].content.contains("__scheduled"));
        assert!(files[0].content.contains("notify"));

        let apply = desired_files(&spec, Mode::Apply).unwrap();
        assert!(apply[0].content.contains("<string>apply</string>"));
        assert_eq!(
            ownership(Kind::Launchd, Role::Launchd, &apply[0].content),
            Ownership::Owned
        );

        let plain = Spec::build(
            Kind::Launchd,
            home.clone(),
            home.join(".puffkip"),
            None,
            current_uid(),
        )
        .unwrap();
        let plain_files = desired_files(&plain, Mode::Notify).unwrap();
        assert!(!plain_files[0].content.contains("<key>CODEX_HOME</key>"));
        assert!(
            plain_files[0]
                .content
                .contains(&format!("{}:", home.join(".local/bin").display()))
        );
        assert!(plain_files[0].content.contains("/opt/homebrew/bin"));
    }

    #[test]
    fn systemd_definitions_escape_paths_and_define_daily_timer() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home dir $100% \"q\" \\x");
        fs::create_dir_all(&home).unwrap();
        let state = home.join("state $ % \" q \\");
        let codex = home.join("codex % $");
        let spec = Spec::build(
            Kind::Systemd,
            home.clone(),
            state,
            Some(codex),
            current_uid(),
        )
        .unwrap();
        let files = desired_files(&spec, Mode::Apply).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, systemd_service_path(&home));
        assert_eq!(files[0].role, Role::SystemdService);
        assert_eq!(files[1].path, systemd_timer_path(&home));
        assert_eq!(files[1].role, Role::SystemdTimer);

        let service = &files[0].content;
        let binary = path_text(&spec.binary).unwrap();
        let expected_binary = binary
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        assert!(service.contains(&format!(
            "ExecStart=\"{expected_binary}\" \"__scheduled\" \"apply\""
        )));
        assert!(service.contains("Environment=\"HOME="));
        assert!(service.contains("PUFFKIP_HOME="));
        assert!(service.contains("CODEX_HOME="));
        assert!(service.contains("Environment=\"PATH="));
        assert!(service.contains("$$"));
        assert!(service.contains("%%"));
        assert_eq!(
            ownership(Kind::Systemd, Role::SystemdService, service),
            Ownership::Owned
        );

        let timer = &files[1].content;
        assert!(timer.contains("OnCalendar=daily"));
        assert!(timer.contains("Persistent=true"));
        assert!(timer.contains(&format!("Unit={SCHEDULE}.service")));
        assert!(timer.contains("WantedBy=timers.target"));
        assert_eq!(
            ownership(Kind::Systemd, Role::SystemdTimer, timer),
            Ownership::Owned
        );
        assert!(!files[1].content.contains("/opt/homebrew/bin"));
        assert!(
            service.contains(&systemd_escape(&format!("PATH={}", spec.path_env), false).unwrap())
        );
    }

    #[test]
    fn rejects_relative_state_codex_and_control_paths() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_path_buf();
        let uid = current_uid();
        assert!(
            Spec::build(
                Kind::Launchd,
                PathBuf::from("relative"),
                home.join(".puffkip"),
                None,
                uid
            )
            .is_err()
        );
        assert!(
            Spec::build(
                Kind::Launchd,
                home.clone(),
                PathBuf::from("relative-state"),
                None,
                uid
            )
            .is_err()
        );
        assert!(
            Spec::build(
                Kind::Launchd,
                home.clone(),
                home.join(".puffkip"),
                Some(PathBuf::from("relative-codex")),
                uid
            )
            .is_err()
        );
        assert!(
            Spec::build(
                Kind::Launchd,
                home.clone(),
                home.join("bad\nstate"),
                None,
                uid
            )
            .is_err()
        );
        assert!(
            Spec::build(
                Kind::Launchd,
                PathBuf::from("/"),
                home.join(".puffkip"),
                None,
                uid
            )
            .is_err()
        );
    }

    #[test]
    fn installed_for_tracks_both_definitions() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        for kind in [Kind::Launchd, Kind::Systemd] {
            assert!(!installed_for(kind, home).unwrap());
            let spec = spec_for(kind, home);
            let files = desired_files(&spec, Mode::Notify).unwrap();
            let changes: Vec<Change> = files
                .into_iter()
                .map(|file| Change {
                    path: file.path,
                    before: Node::Missing,
                    after: Node::File(file.content.into_bytes()),
                })
                .collect();
            changes::commit(&changes).unwrap();
            assert!(installed_for(kind, home).unwrap());
            let removal: Vec<Change> = changes
                .iter()
                .map(|change| Change {
                    path: change.path.clone(),
                    before: change.after.clone(),
                    after: Node::Missing,
                })
                .collect();
            changes::commit(&removal).unwrap();
            assert!(!installed_for(kind, home).unwrap());
        }
    }

    #[test]
    fn preview_is_default_and_has_no_side_effects_for_both_managers() {
        for kind in [Kind::Launchd, Kind::Systemd] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let spec = spec_for(kind, home);
            let mut manager = FakeManager::default();
            let mut output = Vec::new();
            let code = execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: false,
                    dry_run: false,
                },
                true,
                &mut manager,
                &mut output,
            )
            .unwrap();
            assert_eq!(code, 0);
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["dry_run"], true);
            assert_eq!(value["result"], "plan");
            assert!(
                definition_paths(kind, home)
                    .iter()
                    .all(|(path, _)| !path.exists())
            );
            assert!(manager.calls.is_empty());

            output.clear();
            execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: true,
                    dry_run: true,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap();
            assert!(
                definition_paths(kind, home)
                    .iter()
                    .all(|(path, _)| !path.exists())
            );
            assert!(manager.calls.is_empty());

            output.clear();
            execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: true,
                    dry_run: false,
                },
                true,
                &mut manager,
                &mut output,
            )
            .unwrap();
            assert_eq!(manager.calls, strings(&["activate"]));
            manager.calls.clear();
            output.clear();
            let code = execute_with(
                &spec,
                Command::Disable {
                    yes: false,
                    dry_run: false,
                },
                true,
                &mut manager,
                &mut output,
            )
            .unwrap();
            assert_eq!(code, 0);
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["dry_run"], true);
            assert_eq!(value["result"], "plan");
            assert!(manager.calls.is_empty());
            assert!(
                definition_paths(kind, home)
                    .iter()
                    .all(|(path, _)| path.exists())
            );
        }
    }

    #[test]
    fn enable_status_disable_roundtrip_for_both_managers() {
        for kind in [Kind::Launchd, Kind::Systemd] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let spec = spec_for(kind, home);
            let mut manager = FakeManager::default();
            let mut output = Vec::new();
            let code = execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Apply,
                    yes: true,
                    dry_run: false,
                },
                true,
                &mut manager,
                &mut output,
            )
            .unwrap();
            assert_eq!(code, 0);
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["result"], "enabled");
            assert_eq!(value["installed"], true);
            assert_eq!(value["mode"], "apply");
            assert_eq!(manager.calls, strings(&["activate"]));
            for file in desired_files(&spec, Mode::Apply).unwrap() {
                assert_eq!(fs::read(&file.path).unwrap(), file.content.as_bytes());
                assert_eq!(
                    fs::metadata(&file.path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }

            manager.calls.clear();
            output.clear();
            execute_with(&spec, Command::Status, true, &mut manager, &mut output).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["result"], "active");
            assert_eq!(value["installed"], true);
            assert_eq!(value["active"], true);
            assert_eq!(value["detail"], "fake");
            assert_eq!(manager.calls, strings(&["status"]));

            manager.calls.clear();
            output.clear();
            execute_with(
                &spec,
                Command::Disable {
                    yes: true,
                    dry_run: false,
                },
                true,
                &mut manager,
                &mut output,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["result"], "disabled");
            assert_eq!(value["installed"], false);
            assert_eq!(manager.calls, strings(&["deactivate"]));
            assert!(
                definition_paths(kind, home)
                    .iter()
                    .all(|(path, _)| !path.exists())
            );

            manager.calls.clear();
            output.clear();
            execute_with(
                &spec,
                Command::Disable {
                    yes: true,
                    dry_run: false,
                },
                true,
                &mut manager,
                &mut output,
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["result"], "not-installed");
            assert!(manager.calls.is_empty());
        }
    }

    #[test]
    fn refuses_foreign_and_edited_definitions_for_both_managers() {
        for kind in [Kind::Launchd, Kind::Systemd] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let spec = spec_for(kind, home);
            let target = definition_paths(kind, home)[0].0.clone();
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, b"foreign schedule\n").unwrap();
            let mut manager = FakeManager::default();
            let mut output = Vec::new();
            let error = execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains("foreign"));
            assert_eq!(fs::read(&target).unwrap(), b"foreign schedule\n");
            assert!(manager.calls.is_empty());

            output.clear();
            execute_with(&spec, Command::Status, true, &mut manager, &mut output).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["result"], "foreign");
            assert!(manager.calls.is_empty());

            fs::remove_file(&target).unwrap();
            output.clear();
            execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap();
            manager.calls.clear();
            let original = fs::read_to_string(&target).unwrap();
            let edited = format!("{original}\nuser edit\n");
            fs::write(&target, edited.as_bytes()).unwrap();

            let error = execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Apply,
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains("edited"));
            assert_eq!(fs::read_to_string(&target).unwrap(), edited);
            let error = execute_with(
                &spec,
                Command::Disable {
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap_err();
            assert!(error.to_string().contains("edited"));
            assert_eq!(fs::read_to_string(&target).unwrap(), edited);
            assert!(manager.calls.is_empty());

            output.clear();
            execute_with(&spec, Command::Status, true, &mut manager, &mut output).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(value["result"], "edited");
            assert!(manager.calls.is_empty());
        }
    }

    #[test]
    fn manager_failure_rolls_back_created_and_updated_files() {
        for kind in [Kind::Launchd, Kind::Systemd] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let spec = spec_for(kind, home);
            let mut manager = FakeManager {
                activate_failure: true,
                ..Default::default()
            };
            let mut output = Vec::new();
            let error = execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap_err();
            assert!(error.to_string().contains("injected activate failure"));
            assert!(
                definition_paths(kind, home)
                    .iter()
                    .all(|(path, _)| !path.exists())
            );
            assert_eq!(manager.restores, vec![false]);

            manager.activate_failure = false;
            manager.calls.clear();
            manager.restores.clear();
            output.clear();
            execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Notify,
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap();
            let original = desired_files(&spec, Mode::Notify).unwrap();
            let old: Vec<Vec<u8>> = original
                .iter()
                .map(|file| fs::read(&file.path).unwrap())
                .collect();
            manager.activate_failure = true;
            manager.restores.clear();
            let error = execute_with(
                &spec,
                Command::Enable {
                    mode: Mode::Apply,
                    yes: true,
                    dry_run: false,
                },
                false,
                &mut manager,
                &mut output,
            )
            .unwrap_err();
            assert!(error.to_string().contains("injected activate failure"));
            for (file, old_bytes) in original.iter().zip(old.iter()) {
                assert_eq!(&fs::read(&file.path).unwrap(), old_bytes);
            }
            assert_eq!(manager.restores, vec![true]);
        }
    }

    #[test]
    fn systemd_manager_commands_and_status_are_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Systemd, home);
        let timer = spec.systemd_timer();
        let mut runner = FakeRunner::new();
        {
            let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
            manager.activate(&spec).unwrap();
        }
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&["--user", "daemon-reload"])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "enable", "--now", &timer])
                ),
            ]
        );
        runner.calls.clear();
        runner.active = true;
        {
            let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
            let status = manager.status(&spec).unwrap();
            assert!(status.active);
            assert_eq!(status.detail.as_deref(), Some("active"));
        }
        assert_eq!(
            runner.calls,
            vec![(
                "systemctl".to_string(),
                strings(&["--user", "is-active", &timer])
            )]
        );
        runner.calls.clear();
        {
            let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
            manager.deactivate(&spec).unwrap();
        }
        assert_eq!(
            runner.calls,
            vec![
                (
                    "systemctl".to_string(),
                    strings(&["--user", "disable", "--now", &timer])
                ),
                (
                    "systemctl".to_string(),
                    strings(&["--user", "daemon-reload"])
                ),
            ]
        );
        assert!(runner.calls.len() <= MAX_MANAGER_CALLS);

        runner.calls.clear();
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        let mut failed = false;
        for _ in 0..20 {
            if manager.activate(&spec).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed);
        assert_eq!(runner.calls.len(), MAX_MANAGER_CALLS);
    }

    #[test]
    fn launchd_manager_commands_handle_unloaded_and_loaded_agents() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Launchd, home);
        let target = spec.launchd_target();
        let domain = spec.launchd_domain();
        let path = path_text(&launchd_path(home)).unwrap().to_string();
        let mut runner = FakeRunner::new();
        {
            let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
            manager.activate(&spec).unwrap();
        }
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
        runner.calls.clear();
        {
            let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
            let status = manager.status(&spec).unwrap();
            assert!(status.active);
            assert_eq!(status.detail.as_deref(), Some("loaded"));
        }
        assert_eq!(
            runner.calls,
            vec![("launchctl".to_string(), strings(&["print", &target]))]
        );
        runner.calls.clear();
        {
            let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
            manager.activate(&spec).unwrap();
        }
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
        runner.calls.clear();
        {
            let mut manager = SystemManager::new(Kind::Launchd, &mut runner);
            manager.deactivate(&spec).unwrap();
        }
        assert_eq!(
            runner.calls,
            vec![
                ("launchctl".to_string(), strings(&["print", &target])),
                ("launchctl".to_string(), strings(&["bootout", &target])),
            ]
        );
    }

    #[test]
    fn systemd_manager_failure_rolls_back_files_and_restores_registration() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let spec = spec_for(Kind::Systemd, home);
        let mut runner = FakeRunner::new();
        runner.fail_on = Some(("systemctl".to_string(), "enable".to_string()));
        let mut manager = SystemManager::new(Kind::Systemd, &mut runner);
        let mut output = Vec::new();
        let error = execute_with(
            &spec,
            Command::Enable {
                mode: Mode::Notify,
                yes: true,
                dry_run: false,
            },
            false,
            &mut manager,
            &mut output,
        )
        .unwrap_err();
        assert!(error.to_string().contains("injected manager failure"));
        assert!(
            definition_paths(Kind::Systemd, home)
                .iter()
                .all(|(path, _)| !path.exists())
        );
        assert!(runner.calls.len() <= MAX_MANAGER_CALLS);
        assert!(runner.calls.iter().any(
            |(program, args)| program == "systemctl" && args.iter().any(|arg| arg == "disable")
        ));
    }

    #[test]
    fn matches_mode_verifies_mode_current_paths_and_full_content() {
        assert_eq!(parse_mode("notify").unwrap(), Mode::Notify);
        assert_eq!(parse_mode("apply").unwrap(), Mode::Apply);
        assert_eq!(
            parse_mode("other").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        for kind in [Kind::Launchd, Kind::Systemd] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let spec = spec_for(kind, home);
            assert!(!matches_mode_for(&spec, Mode::Notify).unwrap());

            let files = desired_files(&spec, Mode::Notify).unwrap();
            let changes: Vec<Change> = files
                .iter()
                .map(|file| Change {
                    path: file.path.clone(),
                    before: Node::Missing,
                    after: Node::File(file.content.clone().into_bytes()),
                })
                .collect();
            changes::commit(&changes).unwrap();
            assert!(matches_mode_for(&spec, Mode::Notify).unwrap());
            assert!(!matches_mode_for(&spec, Mode::Apply).unwrap());

            let moved = Spec::build(
                kind,
                home.to_path_buf(),
                home.join(".other"),
                None,
                current_uid(),
            )
            .unwrap();
            assert!(!matches_mode_for(&moved, Mode::Notify).unwrap());
            let codex = Spec::build(
                kind,
                home.to_path_buf(),
                home.join(".puffkip"),
                Some(home.join(".codex-alt")),
                current_uid(),
            )
            .unwrap();
            assert!(!matches_mode_for(&codex, Mode::Notify).unwrap());

            let target = &files[0].path;
            let original = fs::read_to_string(target).unwrap();
            fs::write(target, format!("{original}\nedited\n")).unwrap();
            assert!(!matches_mode_for(&spec, Mode::Notify).unwrap());
            fs::write(target, original).unwrap();
            assert!(matches_mode_for(&spec, Mode::Notify).unwrap());

            for change in changes {
                changes::commit(&[Change {
                    path: change.path,
                    before: change.after,
                    after: Node::Missing,
                }])
                .unwrap();
            }
            assert!(!matches_mode_for(&spec, Mode::Notify).unwrap());
        }
    }
}
