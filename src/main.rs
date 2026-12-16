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
    let cli = Cli::parse();
    match cli.command {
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
