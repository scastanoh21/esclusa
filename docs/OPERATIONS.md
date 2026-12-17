# Operations guide

This guide covers a private, user-local native install on macOS or Linux. It does not publish, deploy or change system-wide configuration. The installation step modifies only files under your home directory and requires no root access.

## Private packages

Version 0.3.0 installs a native executable without Rust, Python or root access. Packages remain private. Homebrew and crates.io are deferred. Each archive contains one versioned directory with the binary, README, documentation and shared skill. The installer extracts the binary only. The skill and adapter generators are embedded.

| Machine | Artifact | Archive suffix |
| --- | --- | --- |
| Apple Silicon | esclusa-aarch64-apple-darwin | aarch64-apple-darwin.tar.gz |
| Linux amd64 | esclusa-x86_64-unknown-linux-musl | x86_64-unknown-linux-musl.tar.gz |
| Linux arm64 | esclusa-aarch64-unknown-linux-musl | aarch64-unknown-linux-musl.tar.gz |

## Compatibility matrix

| Area | macOS | Linux | Limits |
| --- | --- | --- | --- |
| Native binary and CLI | Verified locally on arm64 | Hosted CI and fixture coverage | Archive must match host OS and architecture |
| Native sampler | vm_statistics, pressure and swap activity | procfs MemAvailable, PSI, swap and cgroup v2 | `doctor` reports degraded measurements |
| Process identity and groups | Supported | Supported | Deliberately escaped process groups are not tracked |
| Enforced memory limits | None, limits are advisory | Opt-in `run --scope` with systemd user manager, busctl and cgroup v2 | Scope verification fails closed when unavailable |
| Dashboard | Interactive terminal | Interactive terminal | Noninteractive use is rejected |
| Shell adapters | Bash and Zsh, synthetic fixture passed | Bash and Zsh from shared source | Opt-in per session and existing functions take precedence |
| Read-only MCP stdio | Supported | Supported | Requires the local daemon socket |
| Docker external reservation | Supported | Supported | Builder runs outside the scope and failed builds can remain uncertain |
| Install, uninstall and rollback | User-local files and symlink | User-local files and symlink | Optional user services only |

The ledger records local macOS arm64 verification and hosted Ubuntu and macOS CI. R7 operator QA includes an interactive dashboard and an external Docker Compose build. Automated fixtures simulate external tools and memory readings. Real systemd scopes and OOM behavior remain unverified.

## Get a package without a release

In GitHub Actions, choose **Private packages**, select main and leave **publish** unchecked. Three independent runners build the matrix. Linux ARM64 uses a QEMU smoke check. Download the matching artifact from the completed run and unzip it, or use an authenticated GitHub CLI with read access to the private repository. Use a fresh directory, a trusted run ID and the artifact name above.

```sh
repo=OWNER/REPO
run=123456
artifact=esclusa-aarch64-apple-darwin
gh run download "$run" -R "$repo" -n "$artifact" -D package
cd package
```

Artifacts expire after seven days. The manual workflow creates a GitHub Release only with explicit publication enabled on the exact matching version tag in a private repository. That separate job checks visibility and checksums and generates release notes. Pushing main or creating a tag alone never publishes anything.

## Verify and install offline

On macOS use `shasum -a 256 -c ./*.sha256`. On Linux use `sha256sum -c ./*.sha256`. Check the installer as well as the archive. Stop on any failure. A checksum detects corruption. Authenticate the source independently because the files are unsigned.

```sh
sh install.sh --from ./*.tar.gz
export PATH="$HOME/.local/bin:$PATH"
esclusa --version
esclusa doctor
esclusa top --demo
```

Exactly one native archive and its adjacent `.tar.gz.sha256` file are needed. Paths may contain spaces. A source checkout can build the local pair with `python3 scripts/package.py` and use the files in `target/dist`. A regular Linux GNU native package also works offline on a compatible system. The Mac installer expects a native arm64 shell.

With a trusted copy of `install.sh`, these alternatives use the credentials already managed by `gh`. Choose one. Never pass a token on the command line or enable shell tracing. The first example works before any release exists.

```sh
sh install.sh --repo "$repo" --run "$run"
sh install.sh --repo "$repo" --version 0.3.0
sh install.sh --repo "$repo"
```

The last two commands require a published private release, either a specific version or the latest. The installer checks the platform, checksum and executable version. It places content-addressed binaries under `~/.local/opt/esclusa` and switches `~/.local/bin/esclusa` atomically. Foreign links and edited binaries are refused. For an older manual installation, first stop the old daemon, inspect the existing link and move it aside yourself. Keep the old binary and state.

## Choose integrations

`esclusa init` detects tools, asks for integrations on a terminal and previews changes. In automation select features explicitly. Without `--yes` the noninteractive command previews only. Substitute bash for zsh when appropriate.

```sh
esclusa init --non-interactive --shell zsh --skill --dry-run
esclusa init --non-interactive --shell zsh --skill --yes
esclusa service start --dry-run
esclusa service start
esclusa service status --json
esclusa status --json
esclusa init --non-interactive --mcp --yes
```

Shell setup adds a marked block in `~/.bashrc` or `~/.zshrc` sourcing a private regular file in `~/.config/esclusa`. Ensure the executable is on PATH in that shell. Bash login shells must read the chosen startup file. The skill goes to `~/.agents/skills/esclusa/SKILL.md`. The standalone `~/.config/esclusa/mcp.json` fragment can be imported into a compatible client. It pins the daemon host ID. For offline setup supply `--mcp --host HEX` with the saved 32-digit host ID. Ensure the MCP process inherits the matching state location and PATH. Existing client configurations are never merged automatically.

## User services

Service controls use the current user's launchd GUI domain on macOS and `systemctl --user` on Linux. Start installs and enables the definition. Stop leaves the definition installed. Remove unregisters it. Linux requires a functioning systemd user bus. Use `esclusa daemon` in the foreground when no manager is available. The managed files are `~/Library/LaunchAgents/io.esclusa.daemon.plist` and `~/.config/systemd/user/io.esclusa.daemon.service`. Use the same HOME and ESCLUSA_HOME for management and for clients. Check `doctor` after startup because service registration can precede socket availability.

For maintenance, drain and resolve work as described below, then use `esclusa service stop`, `esclusa service restart` or `esclusa service remove`. Only resume after checking host identity. Use `--dry-run` on any action to avoid contacting the manager.

## Private state directory

Start one foreground daemon per user and execution host. The default state directory is `$HOME/.esclusa`. Set `ESCLUSA_HOME` to an absolute private local directory when needed, and use the same value for the daemon and every client on that host. The directory must be owned by your user ID with mode `0700`. A shared or network home must not share one state directory across machines.

```sh
export ESCLUSA_HOME="$HOME/.esclusa"
mkdir -p "$ESCLUSA_HOME"
chmod 700 "$ESCLUSA_HOME"
esclusa daemon
```

`daemon` accepts `--margin-mib N` and `--swap-floor-mib N`. Defaults are 2048 MiB and 1024 MiB. The swap floor applies only where configured swap exists. Keep the daemon outside scheduled task limits.

State continuity rules.

- Keep `ESCLUSA_HOME` across daemon restarts, upgrades, rollbacks and normal uninstalls. It holds the host ID, jobs, events, drain flag, calibration history and launch attribution.
- Never copy `state.json` or the state directory to another host. The host ID anchors status, MCP queries and event cursors.
- The daemon writes `state.json` atomically with mode `0600`. `socket` and `lock` are runtime files.
- The IPC protocol version is 2 and the state format version is 1. Update daemon and CLI together and do not mix binary versions.
- The daemon owns the queue. The CLI holds command output, environment and streams and sends only metadata.

## CLI examples

Check diagnostics and preview reservations without launching.

```sh
esclusa doctor
esclusa doctor --json
esclusa status
esclusa status --json
esclusa plan -- cargo build
esclusa plan --mib 3584 -- ./heavy-build
esclusa estimate cargo --mode cold --json
```

Schedule work with a fresh request ID. IDs allow 1 to 64 ASCII letters, digits, underscores or dashes. Retained IDs cannot be reused for new work.

```sh
esclusa run --id E43 -- cargo build
esclusa run --id E44 --mode cold -- cargo build
esclusa run --id E45 --mib 5120 -- ./heavy-build
```

Use `--mib N` for a heavy command that is not recognized from argv. Ordinary commands with a zero estimate bypass the scheduler, so wrap only the expensive operation. Label local build calibration only with the actual cache state.

Linux only. Request verified systemd user scope limits and fail closed if unavailable.

```sh
esclusa run --id E46 --scope --mib 5120 -- cargo build
```

Inspect, follow and control jobs.

```sh
esclusa why E43
esclusa wait E43
esclusa cancel E42
esclusa drain
esclusa resume
esclusa recover E47 --ticket 9 --verified-stopped
```

`cancel` succeeds only for a queued job. `wait` polls until a terminal phase and returns the child exit code for a finished job. `recover` only cancels a matching uncertain ticket after independent confirmation that the whole process group and any external builder have stopped. It cannot stop processes. Never reuse a recovered or cancelled request ID.

Operator interfaces.

```sh
esclusa dashboard
esclusa adapters bash
esclusa adapters zsh
source <(esclusa adapters zsh)   # Zsh only
esclusa mcp --host 0123456789abcdef0123456789abcdef
```

In Bash 3.2 use a private regular file. Process substitution can silently fail to load the functions.

```bash
if esclusa_tmp=$(mktemp "${TMPDIR:-/tmp}/esclusa.XXXXXXXX"); then
  if esclusa adapters bash > "$esclusa_tmp" && source "$esclusa_tmp"; then
    declare -F pnpm
  fi
  rm -f -- "$esclusa_tmp"
  unset esclusa_tmp
fi
```

Use `export ESCLUSA_ADAPTER_MIB=512` only for a small test session with known requirements. Unset the variable before returning to larger builds. See [R7 coverage](INTEGRATIONS.md#r7-command-coverage).

`dashboard` requires an interactive terminal. Shell adapters change only the current shell and provide `esclusa_adapters_cleanup`. For a local MCP server use executable `esclusa` with `mcp --host HOST`, where `HOST` is the 32-character hex value from `status --json`. Keep stdout reserved for JSON-RPC.

## macOS diagnostics

Inspect `esclusa doctor --json` on the execution host. Compare `notification_level`, `sysctl_pressure_level`, `swapout_bytes_per_sec` and `recovery_state` over time. A retained dispatch warning may outlast current kernel pressure. Fresh warnings and critical alerts reset recovery. Reopening requires 30 seconds of normal kernel samples and measured swap-out below 1 MiB/s. Missing inputs and sampling gaps over 1.5 seconds interrupt recovery. Lowering a reservation cannot override pressure. Avoid starting another daemon to bypass a closure.

The launch helper authenticates the parent before acknowledging readiness. It receives permission only after the parent registers the group. Investigate a gate error using the original request ID. Never automatically repeat a command whose launch outcome is unclear. R7 reads the boot session UUID. An old macOS timestamp alone cannot establish that a previous group exited.

## Safe drain and queue handling

`drain` persists the drain flag and pauses positive-size admissions. Active jobs can finish. Queued jobs stay queued and are not granted while draining. New reserved submissions are rejected with an admission error. Zero-size ordinary commands bypass scheduling and the daemon, so drain does not block them.

Handle every job before stopping the daemon for an upgrade, rollback or uninstall.

1. Run `esclusa drain` and inspect `esclusa status --json`.
2. For each queued ID, choose one action. Run `esclusa cancel ID` to remove it before stopping, or run `esclusa resume` and let it complete with other submitters paused. Drain again and verify the queue before proceeding.
3. For each running ID, inspect `esclusa why ID` and run `esclusa wait ID` until terminal. Do not stop the daemon while a running job may still need final acknowledgement.
4. For each uncertain ID, independently confirm that the process group, descendants, scope and any external builder work have stopped. Then run `esclusa recover ID --ticket N --verified-stopped` with the actual ticket from `status`.
5. Stop the foreground daemon with Ctrl-C or its normal termination signal, start the replacement binary with the same `ESCLUSA_HOME`, then run `esclusa resume` when admissions should reopen.

Queued jobs do not survive a daemon restart. On open, queued jobs become `cancelled`. Running jobs become `uncertain` unless a recorded main exit and verified dead unscoped non-external group allow `finished`. The drain flag persists across restart. After restart, verify that `doctor` is healthy and that `status --json` reports the same host ID.

Never resubmit work under a fresh ID to bypass a queue or an uncertain reservation. A lost client connection leaves the outcome unknown. Preserve the original ID with the host ID until the job reaches a terminal phase.

## Upgrade and rollback

After draining and resolving every job, stop the daemon. Keep the same private state directory. Choose one update source.

```sh
esclusa update --from "/path/to/verified/esclusa-0.3.0-aarch64-apple-darwin.tar.gz"
esclusa update --repo "$repo" --run "$run"
esclusa update --repo "$repo" --version 0.3.0
```

Use `esclusa rollback` while stopped to switch to the previous verified local binary. A second rollback switches back. This never rewinds state. The old binary must understand the existing state format. Keep backups private and avoid replaying a request after any uncertain result. Restart the service, compare the host ID with your saved value, review `doctor`, then run `esclusa resume`. Rerun init for any selected integrations you want to refresh.

## Uninstall

Drain and resolve jobs first. Run `esclusa service remove` if managed, or stop the foreground daemon. Run `esclusa uninstall` to preview and `esclusa uninstall --yes` to apply. Managed binaries, the stable link and unchanged setup integrations are removed. Edited and unrelated files remain. The state directory and its host identity, tickets, events and calibration history are preserved. In open shells use `esclusa_adapters_cleanup`. Remove any copies of the MCP fragment imported manually into another client.
