use clap::{Parser, Subcommand};
use esclusa::{
    client::{self, ClientCommand},
    daemon,
    platform::{Monitor, Sampler},
    runtime,
};
use std::{io, sync::atomic::AtomicBool};

#[derive(Parser)]
#[command(version, about = "Schedule memory-intensive commands on this host")]
struct Cli {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Explore this host's queue and blockers in a read-only terminal.
    Dashboard,
    /// Print opt-in shell functions for bash or zsh.
    Adapters { shell: String },
    /// Dispatch an invocation from an opt-in shell function.
    Adapt {
        tool: String,
        #[arg(last = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Serve read-only local queries over MCP stdio for one pinned host.
    Mcp {
        #[arg(long)]
        host: String,
    },
    /// Serve this user's queue in the foreground.
    Daemon {
        #[arg(long, default_value_t = 2048)]
        margin_mib: u64,
        #[arg(long, default_value_t = 1024)]
        swap_floor_mib: u64,
    },
    #[command(flatten)]
    Client(ClientCommand),
}
fn run() -> io::Result<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|s| s == "__gate") {
        let fd = args
            .next()
            .and_then(|s| s.to_str()?.parse::<i32>().ok())
            .filter(|&fd| fd >= 3)
            .ok_or_else(|| io::Error::other("invalid gate"))?;
        // Verify this inherited descriptor is a connected local stream before
        // transferring ownership to the helper.
        use std::os::fd::FromRawFd;
        // SAFETY: dup only borrows a descriptor and returns a fresh owned one.
        let copy = unsafe { libc::dup(fd) };
        if copy < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: copy belongs exclusively to this process.
        let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(copy) };
        if esclusa::ipc::authenticate(&socket)? != unsafe { libc::getppid() } as u32 {
            return Err(io::Error::other("gate peer mismatch"));
        }
        // SAFETY: the original inherited descriptor is no longer needed.
        unsafe { libc::close(fd) };
        return match esclusa::runner::helper(socket, &args.collect::<Vec<_>>()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(127),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(126),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(125),
            result => result.map(|()| 0),
        };
    }
    let cli = Cli::parse();
    match cli.command {
        Action::Dashboard => {
            let path = runtime::existing_directory()?.join("socket");
            esclusa::dashboard::run(|request| {
                let mut stream = std::os::unix::net::UnixStream::connect(&path)?;
                esclusa::ipc::authenticate(&stream)?;
                let timeout = Some(std::time::Duration::from_secs(3));
                stream.set_read_timeout(timeout)?;
                stream.set_write_timeout(timeout)?;
                esclusa::ipc::send(&mut stream, &request)?;
                esclusa::ipc::receive(&mut stream)
            })?;
            Ok(0)
        }
        Action::Adapters { shell } => {
            use std::io::Write;
            let text = esclusa::adapters::script(&shell)?;
            let mut output = io::stdout().lock();
            output.write_all(text.as_bytes())?;
            output.flush()?;
            Ok(0)
        }
        Action::Adapt { tool, args } => esclusa::adapters::execute(&tool, args),
        Action::Mcp { host } => {
            use esclusa::{
                ipc, mcp,
                protocol::{Reply, Request, Response},
            };
            if host.len() != 32 || !host.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::other("expected host ID from status --json"));
            }
            let path = runtime::existing_directory()?.join("socket");
            mcp::serve(io::stdin().lock(), io::stdout().lock(), &host, |query| {
                let mut stream = std::os::unix::net::UnixStream::connect(&path)?;
                ipc::authenticate(&stream)?;
                let timeout = Some(std::time::Duration::from_secs(3));
                stream.set_read_timeout(timeout)?;
                stream.set_write_timeout(timeout)?;
                ipc::send(
                    &mut stream,
                    &Request::Read {
                        host: host.clone(),
                        query,
                    },
                )?;
                let response: Response = ipc::receive(&mut stream)?;
                if response.host == host
                    && let Reply::Read(value) = response.result
                {
                    return Ok(value);
                }
                Err(io::Error::other("read unavailable"))
            })?;
            Ok(0)
        }
        Action::Daemon {
            margin_mib,
            swap_floor_mib,
        } => {
            let bytes = |n: u64| {
                n.checked_mul(1 << 20)
                    .ok_or_else(|| io::Error::other("invalid MiB"))
            };
            daemon::serve(
                &runtime::directory()?,
                <Monitor as Sampler>::new(bytes(swap_floor_mib)?),
                bytes(margin_mib)?,
                &AtomicBool::new(false),
            )?;
            Ok(0)
        }
        Action::Client(command) => client::execute(command, cli.json),
    }
}
fn main() {
    std::process::exit(run().unwrap_or_else(|e| {
        eprintln!("esclusa: {e}");
        1
    }))
}
