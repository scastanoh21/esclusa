//! Local CLI client for the Esclusa daemon.
//!
//! Only job metadata, never argv, environment or output, is sent to the
//! daemon. A scheduled command keeps one authenticated connection from
//! submission through the final `Finish` acknowledgement so that a grant can
//! never be executed twice.

use crate::ipc;
use crate::protocol::{Job, Phase, Reply, Request, Response};
use clap::Subcommand;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::Duration;

const MIB: u64 = 1024 * 1024;
const COMMAND_MIB: u64 = 5120;
const BUILD_MIB: u64 = 6144;
const SPAWN_FAILURE_CODE: i32 = 127;
const MAX_ID_BYTES: usize = 64;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Client subcommands. The binary supplies the global `--json` flag and
/// flattens this enum into its top-level command.
#[derive(Debug, Subcommand)]
pub enum ClientCommand {
    /// Submit a command to the local scheduler.
    Run {
        /// Optional job id (alphanumeric, dash or underscore, 1..64 bytes).
        #[arg(long, value_parser = parse_job_id)]
        id: Option<String>,
        /// Explicit reservation size in MiB instead of estimating from argv.
        #[arg(long)]
        mib: Option<u64>,
        /// Command and arguments, supplied after `--`.
        #[arg(last = true, required = true)]
        argv: Vec<OsString>,
    },
    /// Show the admission decision for a command without running it.
    Plan {
        /// Explicit reservation size in MiB instead of estimating from argv.
        #[arg(long)]
        mib: Option<u64>,
        /// Command and arguments, supplied after `--`.
        #[arg(last = true, required_unless_present = "mib")]
        argv: Vec<OsString>,
    },
    /// Report scheduler diagnostics and degraded measurement state.
    Doctor,
    /// Explain the state and decision history of one job.
    Why {
        #[arg(value_parser = parse_job_id)]
        id: String,
    },
    /// Report queue, active jobs and drain state.
    Status,
    /// Poll one job until it reaches a terminal phase.
    Wait {
        #[arg(value_parser = parse_job_id)]
        id: String,
    },
    /// Stop granting queued work while allowing active jobs to finish.
    Drain,
    /// Resume granting queued work.
    Resume,
    /// Request cancellation of one job.
    Cancel {
        #[arg(value_parser = parse_job_id)]
        id: String,
    },
}

/// Execute one client subcommand and return the process exit status.
///
/// Control responses are written to stdout in human or JSON form with the
/// daemon host always included. `run` keeps stdout and stderr free of client
/// protocol output so the child owns them, and returns the child status.
pub fn execute(command: ClientCommand, json: bool) -> io::Result<i32> {
    execute_with(command, json, launch_command, || {
        Ok(crate::runtime::directory()?.join("socket"))
    })
}

fn execute_with<F, S>(
    command: ClientCommand,
    json: bool,
    launch: F,
    socket_path: S,
) -> io::Result<i32>
where
    F: FnOnce(&[OsString]) -> io::Result<i32>,
    S: FnOnce() -> io::Result<PathBuf>,
{
    match command {
        ClientCommand::Run { id, mib, argv } => {
            if argv.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "run requires a command after --",
                ));
            }
            let id = match id {
                Some(id) => {
                    ensure_job_id(&id)?;
                    Some(id)
                }
                None => None,
            };
            let bytes = requested_bytes(mib, &argv)?;
            if bytes == 0 {
                // Ordinary commands bypass the scheduler before touching the
                // runtime directory, generating an id or opening a socket.
                return launch(&argv);
            }
            let id = match id {
                Some(id) => id,
                None => random_job_id()?,
            };
            let socket = socket_path()?;
            run_job(&socket, &id, bytes, &argv, launch)
        }
        ClientCommand::Plan { mib, argv } => {
            if mib.is_none() && argv.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "plan requires --mib N or a command after --",
                ));
            }
            let bytes = requested_bytes(mib, &argv)?;
            let socket = socket_path()?;
            let response = single(&socket, Request::Plan { bytes })?;
            print_response(&response, json)?;
            Ok(response_exit_code(&response.result))
        }
        ClientCommand::Doctor => control(&socket_path()?, Request::Doctor, json),
        ClientCommand::Status => control(&socket_path()?, Request::Status, json),
        ClientCommand::Drain => control(&socket_path()?, Request::Drain, json),
        ClientCommand::Resume => control(&socket_path()?, Request::Resume, json),
        ClientCommand::Why { id } => {
            ensure_job_id(&id)?;
            let socket = socket_path()?;
            let response = single(&socket, Request::Why { id: id.clone() })?;
            if let Reply::Job { job, .. } = &response.result {
                validate_job_identity(job, &id)?;
            }
            print_response(&response, json)?;
            Ok(response_exit_code(&response.result))
        }
        ClientCommand::Cancel { id } => {
            ensure_job_id(&id)?;
            control(&socket_path()?, Request::Cancel { id }, json)
        }
        ClientCommand::Wait { id } => {
            let socket = socket_path()?;
            let (response, code) = wait_for_terminal(&socket, &id)?;
            print_response(&response, json)?;
            Ok(code)
        }
    }
}

fn parse_job_id(value: &str) -> Result<String, String> {
    if is_valid_job_id(value) {
        Ok(value.to_owned())
    } else {
        Err("job id must be 1..=64 characters of ASCII alphanumeric, dash or underscore".to_owned())
    }
}

fn is_valid_job_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn ensure_job_id(id: &str) -> io::Result<()> {
    if is_valid_job_id(id) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "job id must be 1..=64 characters of ASCII alphanumeric, dash or underscore",
        ))
    }
}

fn random_job_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    let mut random = std::fs::File::open("/dev/urandom")?;
    random.read_exact(&mut bytes)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut id = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        id.push(HEX[(byte >> 4) as usize] as char);
        id.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(id)
}

fn estimate_bytes(argv: &[OsString]) -> u64 {
    let Some(executable) = argv.first() else {
        return 0;
    };
    let Some(name) = Path::new(executable.as_os_str()).file_name() else {
        return 0;
    };
    if name == OsStr::new("cargo") || name == OsStr::new("rustc") {
        return COMMAND_MIB * MIB;
    }
    if name == OsStr::new("docker") {
        let is_build = match argv.get(1) {
            Some(subcommand) => {
                let subcommand = subcommand.as_os_str();
                subcommand == OsStr::new("build") || subcommand == OsStr::new("buildx")
            }
            None => false,
        };
        if is_build {
            return BUILD_MIB * MIB;
        }
    }
    0
}

fn requested_bytes(mib: Option<u64>, argv: &[OsString]) -> io::Result<u64> {
    match mib {
        Some(value) => value.checked_mul(MIB).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "requested MiB value overflows bytes",
            )
        }),
        None => Ok(estimate_bytes(argv)),
    }
}

fn single(path: &Path, request: Request) -> io::Result<Response> {
    let mut connection = Connection::open(path)?;
    connection.exchange(request)
}

fn control(path: &Path, request: Request, json: bool) -> io::Result<i32> {
    let response = single(path, request)?;
    print_response(&response, json)?;
    Ok(response_exit_code(&response.result))
}

fn response_exit_code(reply: &Reply) -> i32 {
    match reply {
        Reply::Error(_) => 1,
        _ => 0,
    }
}

fn is_terminal(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Finished(_) | Phase::Cancelled | Phase::Rejected
    )
}

fn phase_exit_code(phase: &Phase) -> i32 {
    match phase {
        Phase::Finished(code) => *code,
        Phase::Queued | Phase::Running | Phase::Uncertain | Phase::Cancelled | Phase::Rejected => 1,
    }
}

fn wait_for_terminal(path: &Path, id: &str) -> io::Result<(Response, i32)> {
    wait_until_terminal(path, id, WAIT_POLL_INTERVAL)
}

fn wait_until_terminal(
    path: &Path,
    id: &str,
    poll_interval: Duration,
) -> io::Result<(Response, i32)> {
    ensure_job_id(id)?;
    let mut host = None;
    loop {
        let response = single(path, Request::Why { id: id.to_owned() })?;
        record_host(&mut host, &response.host)?;
        let terminal_code = match &response.result {
            Reply::Job { job, .. } => {
                validate_job_identity(job, id)?;
                if is_terminal(&job.phase) {
                    Some(phase_exit_code(&job.phase))
                } else {
                    None
                }
            }
            Reply::Error(_) => Some(1),
            _ => return Err(protocol_error("expected Job or Error in response to Why")),
        };
        if let Some(code) = terminal_code {
            return Ok((response, code));
        }
        thread::sleep(poll_interval);
    }
}

fn validate_job_identity(job: &Job, expected_id: &str) -> io::Result<()> {
    if job.id == expected_id {
        Ok(())
    } else {
        Err(protocol_error(format!(
            "job id {} does not match expected {expected_id}",
            job.id
        )))
    }
}

fn validate_run_job(
    job: &Job,
    expected_id: &str,
    expected_bytes: u64,
    expected_phase: &Phase,
) -> io::Result<()> {
    validate_job_identity(job, expected_id)?;
    if job.bytes != expected_bytes {
        return Err(protocol_error(format!(
            "job {} reported {} bytes, expected {expected_bytes}",
            job.id, job.bytes
        )));
    }
    if &job.phase != expected_phase {
        return Err(protocol_error(format!(
            "job {} reported phase {:?}, expected {expected_phase:?}",
            job.id, job.phase
        )));
    }
    Ok(())
}

fn terminal_job_code(job: &Job, expected_id: &str) -> io::Result<i32> {
    validate_job_identity(job, expected_id)?;
    Ok(phase_exit_code(&job.phase))
}

fn finish_job(connection: &mut Connection, id: &str, ticket: u64, code: i32) -> io::Result<()> {
    let response = connection.exchange(Request::Finish {
        id: id.to_owned(),
        ticket,
        code,
    })?;
    match response.result {
        Reply::Ok => Ok(()),
        Reply::Error(message) => Err(io::Error::other(message)),
        _ => Err(protocol_error("expected Ok in response to Finish")),
    }
}

fn run_job<F>(path: &Path, id: &str, bytes: u64, argv: &[OsString], launch: F) -> io::Result<i32>
where
    F: FnOnce(&[OsString]) -> io::Result<i32>,
{
    ensure_job_id(id)?;
    let mut connection = Connection::open(path)?;
    let submitted = connection.exchange(Request::Submit {
        id: id.to_owned(),
        bytes,
    })?;
    let queued = match submitted.result {
        Reply::Queued(job) => job,
        Reply::Job { job, .. } => return terminal_job_code(&job, id),
        Reply::Error(message) => return Err(io::Error::other(message)),
        _ => {
            return Err(protocol_error(
                "expected Queued, Job or Error in response to Submit",
            ));
        }
    };
    validate_run_job(&queued, id, bytes, &Phase::Queued)?;
    let ticket = queued.ticket;

    let offered_response = connection.receive()?;
    let offered = match offered_response.result {
        Reply::Offer(job) => job,
        Reply::Job { job, .. } => return terminal_job_code(&job, id),
        Reply::Error(message) => return Err(io::Error::other(message)),
        _ => return Err(protocol_error("expected Offer, Job or Error after Queued")),
    };
    validate_run_job(&offered, id, bytes, &Phase::Queued)?;
    if offered.ticket != ticket {
        return Err(protocol_error(
            "offer ticket does not match the queued ticket",
        ));
    }

    let confirmed = connection.exchange(Request::Confirm {
        id: offered.id.clone(),
        ticket,
    })?;
    let permit = match confirmed.result {
        Reply::Permit(job) => job,
        Reply::Job { job, .. } => return terminal_job_code(&job, id),
        Reply::Error(message) => return Err(io::Error::other(message)),
        _ => {
            return Err(protocol_error(
                "expected Permit, Job or Error in response to Confirm",
            ));
        }
    };
    validate_run_job(&permit, id, bytes, &Phase::Running)?;
    if permit.ticket != ticket {
        return Err(protocol_error(
            "permit ticket does not match the offered ticket",
        ));
    }

    match launch(argv) {
        Ok(code) => {
            finish_job(&mut connection, id, ticket, code)?;
            Ok(code)
        }
        Err(error) => {
            finish_job(&mut connection, id, ticket, SPAWN_FAILURE_CODE)?;
            Err(error)
        }
    }
}

fn launch_command(argv: &[OsString]) -> io::Result<i32> {
    let Some((program, arguments)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing command after --",
        ));
    };
    let status = Command::new(program).args(arguments).status()?;
    Ok(exit_status_code(status))
}

fn exit_status_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

fn protocol_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn record_host(expected: &mut Option<String>, host: &str) -> io::Result<()> {
    match expected {
        Some(existing) if existing.as_str() != host => Err(protocol_error(format!(
            "host changed from {existing} to {host}"
        ))),
        Some(_) => Ok(()),
        None => {
            *expected = Some(host.to_owned());
            Ok(())
        }
    }
}

struct Connection {
    stream: UnixStream,
    host: Option<String>,
}

impl Connection {
    fn open(path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        ipc::authenticate(&stream)?;
        Ok(Self { stream, host: None })
    }

    fn exchange(&mut self, request: Request) -> io::Result<Response> {
        ipc::send(&mut self.stream, &request)?;
        self.receive()
    }

    fn receive(&mut self) -> io::Result<Response> {
        let response: Response = ipc::receive(&mut self.stream)?;
        record_host(&mut self.host, &response.host)?;
        Ok(response)
    }
}

fn print_response(response: &Response, json: bool) -> io::Result<()> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    write_response(&mut output, response, json)?;
    output.flush()
}

fn write_response(out: &mut impl Write, response: &Response, json: bool) -> io::Result<()> {
    if json {
        serde_json::to_writer(&mut *out, response).map_err(io::Error::other)?;
        writeln!(out)?;
        return Ok(());
    }
    writeln!(out, "host: {}", response.host)?;
    match &response.result {
        Reply::Queued(job) => {
            write!(out, "queued ")?;
            write_job(out, job)?;
            writeln!(out)?;
        }
        Reply::Offer(job) => {
            write!(out, "offer ")?;
            write_job(out, job)?;
            writeln!(out)?;
        }
        Reply::Permit(job) => {
            write!(out, "permit ")?;
            write_job(out, job)?;
            writeln!(out)?;
        }
        Reply::Job { job, decision } => {
            write_job(out, job)?;
            writeln!(out)?;
            if let Some(decision) = decision {
                write_decision(out, decision)?;
            }
        }
        Reply::Status {
            draining,
            jobs,
            total,
        } => {
            writeln!(out, "draining: {draining}")?;
            writeln!(out, "total: {total}")?;
            for job in jobs {
                write!(out, "  ")?;
                write_job(out, job)?;
                writeln!(out)?;
            }
        }
        Reply::Doctor {
            degraded,
            diagnostics,
            available,
        } => {
            writeln!(out, "degraded: {degraded}")?;
            match available {
                Some(bytes) => writeln!(out, "available: {bytes}")?,
                None => writeln!(out, "available: unknown")?,
            }
            if diagnostics.is_empty() {
                writeln!(out, "diagnostics: none")?;
            } else {
                writeln!(out, "diagnostics: {}", diagnostics.join(", "))?;
            }
        }
        Reply::Plan(decision) => write_decision(out, decision)?,
        Reply::Ok => writeln!(out, "ok")?,
        Reply::Error(message) => writeln!(out, "error: {message}")?,
    }
    Ok(())
}

fn write_job(out: &mut impl Write, job: &Job) -> io::Result<()> {
    write!(
        out,
        "job {} ticket {} bytes {} phase {}",
        job.id,
        job.ticket,
        job.bytes,
        phase_label(&job.phase)
    )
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

fn write_decision(out: &mut impl Write, decision: &crate::policy::Decision) -> io::Result<()> {
    writeln!(out, "outcome: {:?}", decision.outcome)?;
    if decision.reasons.is_empty() {
        writeln!(out, "reasons: none")?;
    } else {
        write!(out, "reasons:")?;
        for reason in &decision.reasons {
            write!(out, " {reason:?}")?;
        }
        writeln!(out)?;
    }
    writeln!(out, "pending_growth: {}", decision.pending_growth)?;
    writeln!(out, "budget: {}", decision.budget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;

    const TEST_HOST: &str = "synthetic-host";

    #[derive(Debug, Parser)]
    struct TestCli {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: ClientCommand,
    }

    fn parse(args: &[&str]) -> ClientCommand {
        let cli = TestCli::try_parse_from(args.iter().copied()).expect("synthetic CLI parse");
        assert!(!cli.json);
        cli.command
    }

    fn synthetic_job(id: &str, ticket: u64, bytes: u64, phase: Phase) -> Job {
        Job {
            id: id.to_owned(),
            ticket,
            bytes,
            phase,
        }
    }

    fn test_listener() -> (tempfile::TempDir, PathBuf, UnixListener) {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join("socket");
        let listener = UnixListener::bind(&path).expect("bind synthetic socket");
        (dir, path, listener)
    }

    fn synthetic_stream(listener: &UnixListener) -> UnixStream {
        let (stream, _) = listener.accept().expect("accept synthetic client");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set synthetic read timeout");
        ipc::authenticate(&stream).expect("authenticate synthetic client");
        stream
    }

    fn run_job_rejected_with_fixture(
        id: &'static str,
        bytes: u64,
        queued: Job,
        offer: Job,
        permit: Job,
    ) {
        let confirm_id = offer.id.clone();
        let confirm_ticket = offer.ticket;
        let (_dir, path, listener) = test_listener();
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit {
                    id: request_id,
                    bytes: request_bytes,
                } => {
                    assert_eq!(request_id, id);
                    assert_eq!(request_bytes, bytes);
                }
                other => panic!("expected Submit, got {other:?}"),
            }
            let _ = ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Queued(queued),
                },
            );
            let _ = ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Offer(offer),
                },
            );
            if let Ok(Request::Confirm {
                id: request_id,
                ticket,
            }) = ipc::receive::<Request>(&mut stream)
            {
                assert_eq!(request_id, confirm_id);
                assert_eq!(ticket, confirm_ticket);
                let _ = ipc::send(
                    &mut stream,
                    &Response {
                        host: TEST_HOST.to_owned(),
                        result: Reply::Permit(permit),
                    },
                );
            }
        });
        let argv = vec![OsString::from("cargo")];
        let mut launches = 0usize;
        let error = run_job(&path, id, bytes, &argv, |_| {
            launches += 1;
            Ok(0)
        })
        .expect_err("invalid run sequence must fail before launch");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(launches, 0);
        server.join().expect("synthetic server");
    }

    #[test]
    fn ordinary_run_zero_bytes_bypasses_before_directory_id_generation_or_ipc() {
        let argv = vec![
            OsString::from("synthetic-tool"),
            OsString::from("--flag"),
            OsString::from("argument"),
        ];
        let mut launched = None;
        let code = execute_with(
            ClientCommand::Run {
                id: None,
                mib: None,
                argv: argv.clone(),
            },
            false,
            |received| {
                launched = Some(received.to_vec());
                Ok(9)
            },
            || -> io::Result<PathBuf> { panic!("socket path must not be resolved for bypass") },
        )
        .expect("synthetic bypass");
        assert_eq!(code, 9);
        assert_eq!(launched, Some(argv));

        let mut explicit_zero_launched = None;
        let code = execute_with(
            ClientCommand::Run {
                id: Some("ignored-for-bypass".to_owned()),
                mib: Some(0),
                argv: vec![OsString::from("cargo"), OsString::from("build")],
            },
            false,
            |received| {
                explicit_zero_launched = Some(received.to_vec());
                Ok(4)
            },
            || -> io::Result<PathBuf> { panic!("socket path must not be resolved for --mib 0") },
        )
        .expect("synthetic zero mib bypass");
        assert_eq!(code, 4);
        assert_eq!(
            explicit_zero_launched,
            Some(vec![OsString::from("cargo"), OsString::from("build")])
        );

        let mut invalid_launched = false;
        let error = execute_with(
            ClientCommand::Run {
                id: Some("bad id".to_owned()),
                mib: None,
                argv: vec![OsString::from("synthetic-tool")],
            },
            false,
            |_| {
                invalid_launched = true;
                Ok(0)
            },
            || -> io::Result<PathBuf> { panic!("socket path must not be resolved for invalid id") },
        )
        .expect_err("invalid id must fail before bypass");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!invalid_launched);

        let mut scheduled_launched = false;
        let error = execute_with(
            ClientCommand::Run {
                id: Some("job-1".to_owned()),
                mib: Some(1),
                argv: vec![OsString::from("cargo"), OsString::from("build")],
            },
            false,
            |_| {
                scheduled_launched = true;
                Ok(0)
            },
            || Err(io::Error::other("synthetic socket unavailable")),
        )
        .expect_err("scheduled run needs the daemon socket");
        assert_eq!(error.to_string(), "synthetic socket unavailable");
        assert!(!scheduled_launched);
    }

    #[test]
    fn run_rejects_queued_and_offer_bytes_phases_and_tickets_before_launch() {
        let id = "fixture-queued";
        let bytes = 2 * MIB;

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 5, bytes, Phase::Running),
            synthetic_job(id, 5, bytes, Phase::Queued),
            synthetic_job(id, 5, bytes, Phase::Running),
        );

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 5, bytes + 1, Phase::Queued),
            synthetic_job(id, 5, bytes, Phase::Queued),
            synthetic_job(id, 5, bytes, Phase::Running),
        );

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 5, bytes, Phase::Queued),
            synthetic_job(id, 5, bytes, Phase::Running),
            synthetic_job(id, 5, bytes, Phase::Running),
        );

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 5, bytes, Phase::Queued),
            synthetic_job(id, 5, bytes + 1, Phase::Queued),
            synthetic_job(id, 5, bytes, Phase::Running),
        );

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 5, bytes, Phase::Queued),
            synthetic_job(id, 6, bytes, Phase::Queued),
            synthetic_job(id, 5, bytes, Phase::Running),
        );
    }

    #[test]
    fn run_rejects_permitted_bytes_phase_and_ticket_mismatches_before_launch() {
        let id = "fixture-permitted";
        let bytes = 2 * MIB;

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 7, bytes, Phase::Queued),
            synthetic_job(id, 7, bytes, Phase::Queued),
            synthetic_job(id, 7, bytes, Phase::Queued),
        );

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 7, bytes, Phase::Queued),
            synthetic_job(id, 7, bytes, Phase::Queued),
            synthetic_job(id, 7, bytes + 1, Phase::Running),
        );

        run_job_rejected_with_fixture(
            id,
            bytes,
            synthetic_job(id, 7, bytes, Phase::Queued),
            synthetic_job(id, 7, bytes, Phase::Queued),
            synthetic_job(id, 8, bytes, Phase::Running),
        );
    }

    #[test]
    fn parser_accepts_run_and_plan_argv_after_double_dash() {
        match parse(&["esclusa", "run", "--", "cargo", "build"]) {
            ClientCommand::Run { id, mib, argv } => {
                assert!(id.is_none());
                assert!(mib.is_none());
                assert_eq!(argv, [OsString::from("cargo"), OsString::from("build")]);
            }
            other => panic!("unexpected command {other:?}"),
        }

        match parse(&[
            "esclusa", "run", "--id", "build_1", "--mib", "42", "--", "cargo", "test",
        ]) {
            ClientCommand::Run { id, mib, argv } => {
                assert_eq!(id.as_deref(), Some("build_1"));
                assert_eq!(mib, Some(42));
                assert_eq!(argv, [OsString::from("cargo"), OsString::from("test")]);
            }
            other => panic!("unexpected command {other:?}"),
        }

        match parse(&["esclusa", "plan", "--mib", "7"]) {
            ClientCommand::Plan { mib, argv } => {
                assert_eq!(mib, Some(7));
                assert!(argv.is_empty());
            }
            other => panic!("unexpected command {other:?}"),
        }

        match parse(&["esclusa", "plan", "--", "docker", "buildx", "build", "."]) {
            ClientCommand::Plan { mib, argv } => {
                assert!(mib.is_none());
                assert_eq!(
                    argv,
                    [
                        OsString::from("docker"),
                        OsString::from("buildx"),
                        OsString::from("build"),
                        OsString::from(".")
                    ]
                );
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn parser_accepts_control_commands_and_global_json() {
        let cli = TestCli::try_parse_from(["esclusa", "--json", "status"]).unwrap();
        assert!(cli.json);
        assert!(matches!(cli.command, ClientCommand::Status));
        assert!(matches!(
            parse(&["esclusa", "doctor"]),
            ClientCommand::Doctor
        ));
        assert!(matches!(parse(&["esclusa", "drain"]), ClientCommand::Drain));
        assert!(matches!(
            parse(&["esclusa", "resume"]),
            ClientCommand::Resume
        ));
        match parse(&["esclusa", "why", "job-1"]) {
            ClientCommand::Why { id } => assert_eq!(id, "job-1"),
            other => panic!("unexpected command {other:?}"),
        }
        match parse(&["esclusa", "wait", "job_2"]) {
            ClientCommand::Wait { id } => assert_eq!(id, "job_2"),
            other => panic!("unexpected command {other:?}"),
        }
        match parse(&["esclusa", "cancel", "J3"]) {
            ClientCommand::Cancel { id } => assert_eq!(id, "J3"),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn parser_preserves_non_utf8_argv_os_strings() {
        let raw = OsString::from_vec(vec![b'e', b'c', 0xff]);
        let args = vec![
            OsString::from("esclusa"),
            OsString::from("run"),
            OsString::from("--"),
            OsString::from("tool"),
            raw.clone(),
        ];
        let cli = TestCli::try_parse_from(args).expect("non-UTF-8 argv");
        match cli.command {
            ClientCommand::Run { argv, .. } => {
                assert_eq!(argv, [OsString::from("tool"), raw]);
            }
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn parser_rejects_invalid_job_ids_and_missing_run_argv() {
        assert!(TestCli::try_parse_from(["esclusa", "run"]).is_err());
        assert!(TestCli::try_parse_from(["esclusa", "plan"]).is_err());
        assert!(TestCli::try_parse_from(["esclusa", "run", "--id", "", "--", "true"]).is_err());
        assert!(
            TestCli::try_parse_from(["esclusa", "run", "--id", "bad id", "--", "true"]).is_err()
        );
        assert!(
            TestCli::try_parse_from(["esclusa", "run", "--id", "bad/id", "--", "true"]).is_err()
        );
        let too_long = "a".repeat(MAX_ID_BYTES + 1);
        assert!(
            TestCli::try_parse_from(["esclusa", "run", "--id", too_long.as_str(), "--", "true"])
                .is_err()
        );
        assert!(TestCli::try_parse_from(["esclusa", "why", "bad id"]).is_err());
        assert!(TestCli::try_parse_from(["esclusa", "wait", ""]).is_err());
        assert!(TestCli::try_parse_from(["esclusa", "cancel", "bad/id"]).is_err());
        assert!(TestCli::try_parse_from(["esclusa", "run", "--mib", "12", "cargo"]).is_err());
    }

    #[test]
    fn job_identity_rules_and_random_ids_are_synthetic_safe() {
        assert!(is_valid_job_id("a"));
        assert!(is_valid_job_id("A0-_z"));
        assert!(is_valid_job_id(&"x".repeat(MAX_ID_BYTES)));
        assert!(!is_valid_job_id(""));
        assert!(!is_valid_job_id(&"x".repeat(MAX_ID_BYTES + 1)));
        assert!(!is_valid_job_id("with space"));
        assert!(!is_valid_job_id("slash/id"));
        assert!(!is_valid_job_id("unicode\u{00e9}"));
        assert_eq!(
            ensure_job_id("bad id").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        let id = random_job_id().expect("read synthetic random id");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(is_valid_job_id(&id));
    }

    #[test]
    fn estimator_matches_supported_commands_and_bypasses_others() {
        let argv = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            estimate_bytes(&argv(&["/usr/bin/cargo", "build"])),
            COMMAND_MIB * MIB
        );
        assert_eq!(
            estimate_bytes(&argv(&["rustc", "src/main.rs"])),
            COMMAND_MIB * MIB
        );
        assert_eq!(
            estimate_bytes(&argv(&["/usr/bin/docker", "build", "."])),
            BUILD_MIB * MIB
        );
        assert_eq!(
            estimate_bytes(&argv(&["docker", "buildx", "build", "."])),
            BUILD_MIB * MIB
        );
        assert_eq!(estimate_bytes(&argv(&["echo", "hello"])), 0);
        assert_eq!(estimate_bytes(&argv(&["docker", "run", "image"])), 0);
        assert_eq!(estimate_bytes(&[]), 0);
    }

    #[test]
    fn explicit_mib_overrides_estimate_and_overflow_is_rejected() {
        let argv = vec![OsString::from("cargo"), OsString::from("build")];
        assert_eq!(requested_bytes(Some(3), &argv).unwrap(), 3 * MIB);
        assert_eq!(requested_bytes(None, &argv).unwrap(), COMMAND_MIB * MIB);
        assert_eq!(
            requested_bytes(Some(u64::MAX), &argv).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn phases_classify_terminal_states_without_treating_uncertain_as_terminal() {
        assert!(!is_terminal(&Phase::Queued));
        assert!(!is_terminal(&Phase::Running));
        assert!(!is_terminal(&Phase::Uncertain));
        assert!(is_terminal(&Phase::Cancelled));
        assert!(is_terminal(&Phase::Rejected));
        assert!(is_terminal(&Phase::Finished(0)));
        assert_eq!(phase_exit_code(&Phase::Finished(9)), 9);
        assert_eq!(phase_exit_code(&Phase::Cancelled), 1);
    }

    #[test]
    fn run_executes_once_after_matching_permit_and_finishes_on_same_connection() {
        let (_dir, path, listener) = test_listener();
        let id = "job-1";
        let bytes = 3 * MIB;
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit {
                    id: request_id,
                    bytes: request_bytes,
                } => {
                    assert_eq!(request_id, id);
                    assert_eq!(request_bytes, bytes);
                }
                other => panic!("expected Submit, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Queued(synthetic_job(id, 7, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Offer(synthetic_job(id, 7, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Confirm {
                    id: request_id,
                    ticket,
                } => {
                    assert_eq!(request_id, id);
                    assert_eq!(ticket, 7);
                }
                other => panic!("expected Confirm, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Permit(synthetic_job(id, 7, bytes, Phase::Running)),
                },
            )
            .unwrap();
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Finish {
                    id: request_id,
                    ticket,
                    code,
                } => {
                    assert_eq!(request_id, id);
                    assert_eq!(ticket, 7);
                    assert_eq!(code, 42);
                }
                other => panic!("expected Finish, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Ok,
                },
            )
            .unwrap();
        });

        let argv = vec![
            OsString::from("cargo"),
            OsString::from("build"),
            OsString::from("--secret-marker"),
        ];
        let mut launches = 0usize;
        let mut seen_argv = Vec::new();
        let code = run_job(&path, id, bytes, &argv, |received| {
            launches += 1;
            seen_argv = received.to_vec();
            Ok(42)
        })
        .expect("synthetic run");
        assert_eq!(code, 42);
        assert_eq!(launches, 1);
        assert_eq!(seen_argv, argv);
        server.join().expect("synthetic server");
    }

    #[test]
    fn run_sends_finish_and_never_retries_when_spawn_fails() {
        let (_dir, path, listener) = test_listener();
        let id = "spawn-fail";
        let bytes = 2 * MIB;
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit { .. } => {}
                other => panic!("expected Submit, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Queued(synthetic_job(id, 9, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Offer(synthetic_job(id, 9, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Confirm { ticket, .. } => assert_eq!(ticket, 9),
                other => panic!("expected Confirm, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Permit(synthetic_job(id, 9, bytes, Phase::Running)),
                },
            )
            .unwrap();
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Finish { ticket, code, .. } => {
                    assert_eq!(ticket, 9);
                    assert_eq!(code, SPAWN_FAILURE_CODE);
                }
                other => panic!("expected Finish, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Ok,
                },
            )
            .unwrap();
        });

        let argv = vec![OsString::from("missing")];
        let mut launches = 0usize;
        let error = run_job(&path, id, bytes, &argv, |_| {
            launches += 1;
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "synthetic missing executable",
            ))
        })
        .expect_err("spawn failure");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(launches, 1);
        server.join().expect("synthetic server");
    }

    #[test]
    fn run_does_not_launch_when_permit_ticket_mismatches_offer() {
        let (_dir, path, listener) = test_listener();
        let id = "ticket-mismatch";
        let bytes = MIB;
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit { .. } => {}
                other => panic!("expected Submit, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Queued(synthetic_job(id, 3, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Offer(synthetic_job(id, 3, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Confirm { ticket, .. } => assert_eq!(ticket, 3),
                other => panic!("expected Confirm, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Permit(synthetic_job(id, 4, bytes, Phase::Running)),
                },
            )
            .unwrap();
        });

        let argv = vec![OsString::from("cargo")];
        let mut launches = 0usize;
        let error = run_job(&path, id, bytes, &argv, |_| {
            launches += 1;
            Ok(0)
        })
        .expect_err("mismatched permit must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(launches, 0);
        server.join().expect("synthetic server");
    }

    #[test]
    fn run_stops_when_host_changes_or_job_identity_mismatches() {
        let (_dir, path, listener) = test_listener();
        let id = "host-check";
        let bytes = MIB;
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit { .. } => {}
                other => panic!("expected Submit, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: "host-a".to_owned(),
                    result: Reply::Queued(synthetic_job(id, 1, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            ipc::send(
                &mut stream,
                &Response {
                    host: "host-b".to_owned(),
                    result: Reply::Offer(synthetic_job(id, 1, bytes, Phase::Queued)),
                },
            )
            .unwrap();
        });
        let argv = vec![OsString::from("cargo")];
        let error = run_job(&path, id, bytes, &argv, |_| Ok(0)).expect_err("host change must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        server.join().expect("synthetic server");

        let (_dir, path, listener) = test_listener();
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit { .. } => {}
                other => panic!("expected Submit, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Queued(synthetic_job(id, 1, bytes, Phase::Queued)),
                },
            )
            .unwrap();
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Offer(synthetic_job("other-job", 1, bytes, Phase::Queued)),
                },
            )
            .unwrap();
        });
        let mut launches = 0usize;
        let error = run_job(&path, id, bytes, &argv, |_| {
            launches += 1;
            Ok(0)
        })
        .expect_err("offered identity mismatch must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(launches, 0);
        server.join().expect("synthetic server");
    }

    #[test]
    fn run_returns_terminal_job_code_without_launching() {
        let (_dir, path, listener) = test_listener();
        let id = "terminal";
        let bytes = MIB;
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Submit { .. } => {}
                other => panic!("expected Submit, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Job {
                        job: synthetic_job(id, 0, bytes, Phase::Finished(9)),
                        decision: None,
                    },
                },
            )
            .unwrap();
        });
        let argv = vec![OsString::from("cargo")];
        let mut launches = 0usize;
        let code = run_job(&path, id, bytes, &argv, |_| {
            launches += 1;
            Ok(0)
        })
        .expect("terminal job response");
        assert_eq!(code, 9);
        assert_eq!(launches, 0);
        server.join().expect("synthetic server");
    }

    #[test]
    fn wait_polls_uncertain_until_terminal_and_checks_host() {
        let (_dir, path, listener) = test_listener();
        let id = "wait-1";
        let server = thread::spawn(move || {
            for phase in [Phase::Uncertain, Phase::Finished(5)] {
                let mut stream = synthetic_stream(&listener);
                match ipc::receive::<Request>(&mut stream).unwrap() {
                    Request::Why { id: request_id } => assert_eq!(request_id, id),
                    other => panic!("expected Why, got {other:?}"),
                }
                ipc::send(
                    &mut stream,
                    &Response {
                        host: "wait-host".to_owned(),
                        result: Reply::Job {
                            job: synthetic_job(id, 2, 1, phase),
                            decision: None,
                        },
                    },
                )
                .unwrap();
            }
        });
        let (response, code) =
            wait_until_terminal(&path, id, Duration::ZERO).expect("wait to terminal");
        assert_eq!(code, 5);
        match response.result {
            Reply::Job { job, .. } => assert_eq!(job.phase, Phase::Finished(5)),
            other => panic!("unexpected reply {other:?}"),
        }
        server.join().expect("synthetic server");
    }

    #[test]
    fn wait_rejects_host_changes_between_polls() {
        let (_dir, path, listener) = test_listener();
        let id = "wait-host";
        let server = thread::spawn(move || {
            for (host, phase) in [("host-a", Phase::Running), ("host-b", Phase::Finished(0))] {
                let mut stream = synthetic_stream(&listener);
                match ipc::receive::<Request>(&mut stream).unwrap() {
                    Request::Why { .. } => {}
                    other => panic!("expected Why, got {other:?}"),
                }
                ipc::send(
                    &mut stream,
                    &Response {
                        host: host.to_owned(),
                        result: Reply::Job {
                            job: synthetic_job(id, 1, 1, phase),
                            decision: None,
                        },
                    },
                )
                .unwrap();
            }
        });
        let error =
            wait_until_terminal(&path, id, Duration::ZERO).expect_err("host change must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        server.join().expect("synthetic server");
    }

    #[test]
    fn control_exchange_is_single_request_and_json_includes_host() {
        let (_dir, path, listener) = test_listener();
        let server = thread::spawn(move || {
            let mut stream = synthetic_stream(&listener);
            match ipc::receive::<Request>(&mut stream).unwrap() {
                Request::Status => {}
                other => panic!("expected Status, got {other:?}"),
            }
            ipc::send(
                &mut stream,
                &Response {
                    host: TEST_HOST.to_owned(),
                    result: Reply::Status {
                        draining: true,
                        jobs: vec![synthetic_job("job-7", 4, 2 * MIB, Phase::Running)],
                        total: 1,
                    },
                },
            )
            .unwrap();
        });
        let response = single(&path, Request::Status).expect("single status exchange");
        assert_eq!(response.host, TEST_HOST);
        match &response.result {
            Reply::Status {
                draining, total, ..
            } => {
                assert!(*draining);
                assert_eq!(*total, 1);
            }
            other => panic!("unexpected reply {other:?}"),
        }
        server.join().expect("synthetic server");

        let mut json_output = Vec::new();
        write_response(&mut json_output, &response, true).expect("write JSON response");
        let text = String::from_utf8(json_output).expect("UTF-8 JSON output");
        assert!(text.ends_with('\n'));
        let value: serde_json::Value = serde_json::from_str(&text).expect("valid JSON response");
        assert_eq!(value.get("host").and_then(|v| v.as_str()), Some(TEST_HOST));
        assert!(value.get("result").is_some());

        let mut human_output = Vec::new();
        write_response(&mut human_output, &response, false).expect("write human response");
        let text = String::from_utf8(human_output).expect("UTF-8 human output");
        assert!(text.contains(TEST_HOST));
        assert!(text.contains("draining: true"));
    }
}
