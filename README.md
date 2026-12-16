# Esclusa

A Rust scheduler for memory-intensive commands launched by coding agents.

See [agent integrations](docs/INTEGRATIONS.md) for Herdr, Orca, MCP and SSH, and the [shared skill](skills/esclusa/SKILL.md) for command scheduling.

Each execution host owns its queue. A Mac running Herdr schedules its own builds. A Linux VPS schedules its own builds. An SSH client can inspect the remote queue without reserving local RAM. Editing and ordinary shell work stay independent.

## Native packages

See the [operations guide](docs/OPERATIONS.md) for compatibility, installation and rollback. Review the [threat model](docs/THREAT_MODEL.md) before enabling adapters or remote access.

From a clean source checkout with the pinned Rust toolchain and Python 3.9 or later, run the same checks as CI.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
python3 scripts/package.py
(cd target/dist && shasum -a 256 -c *.tar.gz.sha256)
```

The script builds one native release with the lockfile, packs the same inputs twice with fixed metadata and compares the bytes. It checks every archive entry and runs the extracted CLI in temporary storage. The checks cover version, help, argv, exit status and refusal to start scheduled work without a daemon. The digest covers the unsigned archive. Reproducibility here applies to packaging identical inputs with the same tools. Independent builds can differ by compiler, SDK, linker and compression library. CI exercises both platforms and discards the packages without uploading them.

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

## Terminal dashboard and shell adapters

Open `esclusa dashboard` in an interactive terminal. Use ↑ and ↓ to select a job, Page Up and Page Down to scroll diagnostics, and q or Esc to leave. The view pins the host on first refresh and only reads status, doctor and why. For scripts use `esclusa status --json`.

To opt in for the current session, activate mise first, ensure Esclusa is on PATH and review the generated functions with `esclusa adapters bash` or `esclusa adapters zsh`. In Bash, including macOS Bash 3.2, use a private regular file. Process substitution can return success without installing the functions.

```bash
if esclusa_tmp=$(mktemp "${TMPDIR:-/tmp}/esclusa.XXXXXXXX"); then
  if esclusa adapters bash > "$esclusa_tmp" && source "$esclusa_tmp"; then
    declare -F pnpm
  fi
  rm -f -- "$esclusa_tmp"
  unset esclusa_tmp
fi
```

In Zsh use `source <(esclusa adapters zsh)`. Run `esclusa_adapters_cleanup` to remove installed functions. No startup files are modified.

For a **small measured test project only**, use `export ESCLUSA_ADAPTER_MIB=512` in the test shell. This sets the reservation for every recognized heavy adapter call in that environment, including Docker. Use `unset ESCLUSA_ADAPTER_MIB` afterwards. Invalid or zero values reject heavy calls. The setting leaves the host margin, pressure policy and explicit CLI defaults intact. To limit an override to one job, use `esclusa run --mib 512 -- pnpm exec tsc -b`.

The functions schedule common Cargo builds, tests, checks, Clippy, run, bench, doc and rustc subcommands, compiler inputs, pnpm typecheck and build scripts, tsc, known Node build entries, Vite builds, Vitest runs and Docker builds including Compose. Watchers, development servers and ordinary Compose startup bypass automatic admission. See the [classification matrix](docs/INTEGRATIONS.md#r7-command-coverage). Informational commands go directly to the PATH executable. Existing functions and aliases take precedence. Calls from subprocesses, absolute paths, custom aliases, `command cargo` and other unrecognized forms can bypass the functions. Use explicit `esclusa run` where coverage matters. The [adapter checks](docs/INTEGRATIONS.md#adapter-coverage) describe the measured scope.

## Dry-run calibration

Label a scheduled build with `esclusa run --mode cold -- cargo build` or `esclusa run --mode incremental -- cargo build`. Choose the mode from the actual cache state. Unlabelled runs leave calibration unchanged. Use `esclusa estimate cargo --mode cold --json` to see the fixed and predicted decisions on the same host. MCP plan returns both sets of estimates alongside the fixed decision.

The daemon retains the latest 32 successful measurements per tool and mode. The local profiles cargo, rustc, tsc, vite, vitest and build use the kernel's peak RSS from waiting on the main child. This can miss concurrent memory across descendants. Docker stays on its fixed estimate because the CLI footprint excludes the external builder. With fewer than three observations the estimate uses the fixed baseline. Afterwards it uses the 90th percentile plus 20% and the median duration. Predictions never authorize execution.

## Containment and recovery

Update the daemon and CLI together for protocol v2. A scheduled client prepares a separate process group and waits for the daemon to persist the launch identity before releasing the command. Admission expires if the client fails to register the child within ten seconds. A nested request must fit the verified parent reservation. Shell commands that deliberately leave the group may escape tracking.

On Linux, `esclusa run --scope --mib 5120 -- cargo build` requires a systemd user manager, busctl and a cgroup v2 memory controller. It sets MemoryHigh, MemoryMax and MemorySwapMax individually to the requested bytes and checks the resulting files and membership before launch. The swap allowance is separate from RAM. An increased oom_kill counter supplies OOM evidence. A missing counter leaves the cause unknown. macOS limits are advisory.

Treat Docker builds as external. A scope around the CLI cannot constrain the separate builder. Failed builds or a lost client can leave an uncertain reservation. Check `esclusa status` and independently confirm that the command, descendants and any external builder work have stopped. Then use `esclusa recover E43 --ticket 7 --verified-stopped` with the actual ID and ticket. This records the recovery and cancels the reservation. It cannot stop processes. Never reuse that request ID for new work.

See the [implementation ledger](docs/ROADMAP.md) for verified functionality and the [design](docs/DESIGN.md) for planned guarantees.
