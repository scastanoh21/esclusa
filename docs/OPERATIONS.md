# Operations guide

This guide covers a private, user-local native install on macOS or Linux. It does not publish, deploy or change system-wide configuration. The installation step modifies only files under your home directory and requires no root access.

## Packaged archive

The local packaging script `python3 scripts/package.py` writes these files to `target/dist`.

- `esclusa-0.2.0-<rust-host-triple>.tar.gz`
- `esclusa-0.2.0-<rust-host-triple>.tar.gz.sha256`

The checksum file uses `sha256sum` format. The archive contains one root directory named `esclusa-0.2.0-<rust-host-triple>` with `bin/esclusa`, `README.md`, `docs/*.md` and `skills/esclusa/SKILL.md`. The archive is native to the host triple and architecture. Do not install an archive built for another host.

Rust 1.94.0 is required only to build from source. A packaged binary needs no Rust toolchain.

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
| Install, uninstall and rollback | User-local files and symlink | User-local files and symlink | No service manager or package manager changes |

The ledger records local macOS arm64 verification and hosted Ubuntu and macOS CI. R7 operator QA includes an interactive dashboard and an external Docker Compose build. Automated fixtures simulate external tools and memory readings. Real systemd scopes and OOM behavior remain unverified.

## Verify and install

Run these commands from the repository root. Replace the sample triple with the matching archive triple printed by `rustc -vV` or present in `target/dist`. Do not download external tools for verification.

Linux checksum check.

```sh
set -eu
triple=x86_64-unknown-linux-gnu
release="esclusa-0.2.0-$triple"
(cd target/dist && sha256sum -c "$release.tar.gz.sha256")
```

macOS checksum check.

```sh
set -eu
triple=aarch64-apple-darwin
release="esclusa-0.2.0-$triple"
(cd target/dist && shasum -a 256 -c "$release.tar.gz.sha256")
```

Extract into a private version directory and place a symlink in `$HOME/.local/bin`. This keeps the previous version directory available for rollback.

```sh
set -eu
: "${triple:?Select the verified native triple first}"
release="esclusa-0.2.0-$triple"
archive="target/dist/$release.tar.gz"
prefix="$HOME/.local/opt/esclusa"
version_dir="$prefix/$release"
mkdir -p "$prefix" "$HOME/.local/bin"
chmod 700 "$prefix"
test ! -e "$version_dir" && test ! -L "$version_dir" || exit 1
link="$HOME/.local/bin/esclusa"
if test -L "$link"; then
    case "$(readlink "$link")" in
        "$prefix"/esclusa-*/bin/esclusa) ;;
        *) exit 1 ;;
    esac
elif test -e "$link"; then
    exit 1
fi
staging="$(mktemp -d "$prefix/.install.XXXXXX")"
tar -xzf "$archive" -C "$staging"
test -x "$staging/$release/bin/esclusa"
mv "$staging/$release" "$version_dir"
rmdir "$staging"
ln -sfn "$version_dir/bin/esclusa" "$HOME/.local/bin/esclusa"
"$HOME/.local/bin/esclusa" --version
```

Add `$HOME/.local/bin` to `PATH` in your own shell configuration if needed. Install does not edit startup files.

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

Preserve the previous extracted release directory. Before upgrading, drain and finish or resolve all active, queued and uncertain jobs. Stop the daemon, keep the state directory in place, extract the new archive into a separate version directory, repoint the symlink and start the new daemon with the same `ESCLUSA_HOME`.

Keep a private state backup only when a rollback may need to discard newer state. Create it while the daemon is stopped.

```sh
: "${ESCLUSA_HOME:?Set the actual host state directory}"
umask 077
cp -p "$ESCLUSA_HOME/state.json" "$ESCLUSA_HOME/state.json.before-upgrade"
```

Rollback steps.

1. Drain, resolve queued and uncertain jobs and wait for running jobs to finish with the new binary.
2. Stop the new daemon.
3. Point `$HOME/.local/bin/esclusa` back to the preserved release directory with `ln -sfn`. Replace the example path with the actual private previous directory.
4. Start the previous daemon with the same `ESCLUSA_HOME` and confirm that `status --json` shows the same host ID.
5. Resume admissions only after `doctor` and `status` look correct.

```sh
export ESCLUSA_HOME="$HOME/.esclusa"
previous_dir="/path/to/preserved/esclusa-release"
ln -sfn "$previous_dir/bin/esclusa" "$HOME/.local/bin/esclusa"
esclusa daemon
```

A rollback binary must support IPC protocol 2 and state format version 1. Restoring `state.json.before-upgrade` is optional and only valid while the daemon is stopped. Restoring it discards all jobs, events and calibration recorded after the backup. It can reuse tickets and event sequences. Reconcile all work first, invalidate old cursors and never replay missing requests automatically. Never restore state produced on another host.

## Uninstall

Stop the daemon cleanly after the drain and queue steps. Remove the user-local symlink and version directory. Keep the state directory to preserve the host ID and history for a later reinstall.

```sh
set -eu
: "${triple:?Select the verified native triple first}"
release="esclusa-0.2.0-$triple"
prefix="$HOME/.local/opt/esclusa"
link="$HOME/.local/bin/esclusa"
test -L "$link"
test "$(readlink "$link")" = "$prefix/$release/bin/esclusa"
rm "$link"
rm -r -- "$prefix/$release"
rmdir "$prefix" 2>/dev/null || true
```

No startup files were modified, so no startup cleanup is needed. Existing shell wrappers disappear with their shell or after `esclusa_adapters_cleanup`.
