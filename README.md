# Esclusa

A Rust scheduler for memory-intensive commands launched by coding agents.

Each execution host owns its queue. A Mac running Herdr schedules its own builds. A Linux VPS schedules its own builds. An SSH client can inspect the remote queue without reserving local RAM. Editing and ordinary shell work stay independent.

## Local workflow

Build with `cargo build --locked`. Run `target/debug/esclusa daemon` in the foreground on each execution host. Use a private, machine-local home directory. If home is shared, set `ESCLUSA_HOME` to an absolute, private local directory on that machine for both daemon and clients. The default is `~/.esclusa`. Keep this directory between restarts.

With the binary on PATH, use a separate shell on the same host.

```sh
esclusa plan -- cargo build
esclusa run --id E43 -- cargo build
esclusa status --json
esclusa why E43
```

Use `run --mib N -- command ...` for explicit reservations. Ordinary commands bypass the daemon. `doctor` shows degraded measurements. `drain` pauses admissions, `resume` reopens them, `cancel E43` removes a queued request and `wait E43` returns the terminal status. IDs are retained, so use a new ID for new work. Status includes active work and up to 32 recent terminal jobs.

R1 tracks the main command. Lost running clients retain an uncertain reservation. See the [implementation ledger](docs/ROADMAP.md) for verified functionality and the [design](docs/DESIGN.md) for planned guarantees.
