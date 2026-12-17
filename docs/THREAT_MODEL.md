# Threat model

Puffkip is a local coordination control for memory-intensive commands. It reduces overlapping heavy launches on one host and preserves evidence when outcomes are uncertain. It is not a sandbox, a security boundary between processes of one user or a way to enforce arbitrary command policy.

## Assets and trust boundary

Protected assets are host memory and responsiveness, scheduler state and integrity, host identity and event cursors, request attribution and the operator's ability to distinguish finished, failed and uncertain work.

The daemon trusts the operating system, the installing user, the Puffkip binary and the private state directory. Linux and macOS are supported. Socket peer credential inspection returns an error on other platforms.

One user is the security boundary. The daemon authenticates peer UID and rejects other UIDs. On Linux it uses `SO_PEERCRED`. On macOS it uses `getpeereid` and `LOCAL_PEERPID`. The private runtime directory must be user-owned and mode `0700`. The lock and state snapshot files are opened with `0600`, `O_NOFOLLOW` where applicable, and a single lock holder binds the daemon socket.

All processes of the same UID are trusted peers. They can read or modify scheduler state, connect to the socket, submit or alter work in their own interest, signal jobs, replace the binary and run commands directly. File and socket permissions exclude other users, not a compromised or malicious process running as the same user. Root and platform security controls are outside this model.

## State and metadata

Only job metadata crosses the local socket. Command arguments, environment, working directory, terminal streams and output remain with the client. Persisted state contains host ID, draining flag, job IDs, tickets, reserved bytes, phases, events, launch identities, calibration samples, recovered tickets and attribution metadata. It does not store argv, environment or command output.

Request IDs are caller-chosen and retained. Treat them as operational metadata. Attribution stores lower-case 32-character hexadecimal domain-separated digests for terminal, parent and workspace context. These are redacted handles but remain linkable metadata. They never grant launch rights.

The state snapshot is replaced atomically by the single daemon writer. State is expected on machine-local private storage. The host ID is random and identifies persisted state. Never clone a state directory onto another host. Both copies would advertise the same ID and could diverge without a host mismatch.

State confidentiality depends on the user account and filesystem. Same-UID processes and administrators can read it. Loss or corruption of state loses reservations and history, and a rebuilt database has a new host ID. Clients must reselect the host and cursors.

## Pressure and admission

Admission is host-local. Linux samples `/proc/meminfo`, PSI, swap-out deltas and cgroup v2 limits. macOS uses native memory accounting, pressure notifications and swap counters. Required readings that are missing, malformed, stale or inconsistent fail closed. The decision function reserves requested memory, defaults to one active heavy operation and respects stricter Linux ancestor limits.

These controls coordinate only commands that go through Puffkip. Untracked commands, other users, escaped processes and external builders are not constrained. On macOS all memory limits are advisory. On Linux, memory limits are enforced only with the opt-in `--scope` path, which requires a systemd user manager and cgroup v2 memory controller and verifies the limits and PID membership before launch. Even then, processes that deliberately leave their cgroup or use external services are not governed by the scope. `doctor` reports degraded readings and uncertainty.

Calibration persists only successful observations and retains a bounded history. It uses main-child peak RSS, which can miss concurrent descendants and external builder memory. Predictions never authorize execution and adaptive admission is disabled.

## Docker

Docker build, buildx build and recognized Compose builds are treated as external operations even when the CLI runs inside a scope. Puffkip reserves the outer operation but cannot constrain or inspect the separate builder. It does not mutate existing Docker state. A failed external build, lost client or incomplete lifecycle record remains uncertain. Recovery records an operator assertion and requires the tracked process group to be absent. It cannot prove that an external builder or escaped process stopped and it cannot stop processes.

## Identity and host pinning

Daemon replies carry the host ID. Pair each event sequence with that ID. Clients reject a host change during an operation. MCP and read-only queries require the configured host argument and reject mismatches before querying state. A stale host handle is rejected rather than redirected.

Process identity combines boot identity, process start token, PID and process group. Parentage is checked for nested reservations. A binding is accepted only from the authenticated parent of the observed group leader within the grant window. Signal forwarding and recovery recheck process identity to avoid acting on a recycled PID. A boot change clears prior groups. Same-UID processes can still act outside these protocol checks.

## MCP, SSH and agents

MCP exposes four read-only tools over stdio for status, plan, why and events. It has no shell execution, cancellation, drain or recovery tool. Results omit command lines, environment, paths, request names and terminal handles. Event pages are reduced to sequence, ticket and phase. Responses are bounded and validated against the pinned host. A replaced or restarted scheduler with a new host ID requires reconfiguration.

SSH examples run Puffkip or MCP on the destination host. A remote MCP server makes no local reservation. SSH authentication and transport are external controls. A failed SSH command has an unknown outcome until the destination scheduler and request are inspected. The repository documents SSH usage but does not implement an SSH transport.

Herdr, Orca and Git integrations provide attribution hints only. Stale handles can degrade attribution. They never grant launch rights. Text is not injected into terminals. The shared skill documents explicit wrapping of one heavy command. Neither the skill nor MCP intercepts arbitrary commands or guarantees that an agent uses them.

## Shell adapters

Bash and Zsh adapters are opt-in, generate functions for named Rust, JavaScript, TypeScript and Docker forms, leave existing aliases and functions in place and modify no startup files. They resolve the PATH executable and refuse recursive execution through Puffkip. Nested reuse requires a verified member of an active parent group that fits the parent reservation. It rejects external Docker reuse, scope upgrades and incompatible requests.

Coverage is incomplete by design. Absolute paths, `command cargo`, custom aliases, unsupported subcommand forms, scripts and subprocesses can bypass the functions. Shell startup files and PATH are user-controlled. Adapters are convenience wrappers, not a security enforcement layer.

## Failure recovery

A waiter disconnected before a grant is cancelled. A granted command is never blindly replayed. After restart, queued jobs are cancelled. Running jobs become uncertain unless a non-external, non-scoped job recorded a main exit and its verified group is gone. Uncertain jobs retain reservations, make `doctor` report degraded state and appear with diagnostics.

`cancel` applies only to queued work. `drain` pauses new admissions while active work continues. `recover` requires the matching uncertain ID, ticket, an explicit verified-stopped flag and an absent tracked group. It records the recovery and cancels the reservation. Operators still need independent evidence that all descendants and external builder work stopped. Recovered request IDs must not be reused. Failed commits are intended to stop the daemon loop so unacknowledged grants are not reused.

## Verification boundaries and residual risks

Automated tests use temporary isolated state and synthetic readings. Protocol checks cover malformed or oversized frames, peer UID logic, version rejection, host mismatch, redaction and event deduplication. Identity and containment tests cover synthetic PID reuse, boot changes, process groups and Linux scope control-file readback.

The automated suite uses fixtures. Operator QA separately exercised Compose, Herdr Core, Orca and the dashboard in a PTY. Live systemd limits, OOM and remote SSH remain unverified. macOS limits remain advisory. Processes that leave the tracked group can escape containment. Same-UID processes and external services are outside enforcement. Shell adapter tests skip absent interpreters and measure named forms only. These gaps are residual risks to carry into release validation.

## Distribution and setup

Use a trusted checkout, reviewed release installer or authenticated artifact. The one-line installer executes the script supplied by GitHub over HTTPS. Its final grouped invocation prevents a partial function body from installing anything. It cannot authenticate the script itself or detect a compromised publisher. Anonymous archive downloads restrict redirects to HTTPS. Actions packages expire. A release must be an explicit manual publication from the matching tag. A SHA-256 sidecar detects accidental changes but does not authenticate a compromised producer. Review workflow provenance before executing anything. An authenticated download uses the installed GitHub CLI and its credential store. Avoid shell tracing, verbose HTTP logging or copying credentials into arguments.

The installer streams the exact binary member into private staging, checks version and checksum and switches a stable symlink. A modified binary or foreign link blocks activation. Service definitions and shell startup files are powerful user-level configuration. Inspect dry runs before opting in. The setup manifest tracks managed content by digest. Keep that manifest private. A malicious same-user process can still change local tools, configuration or PATH. Unit tests substitute service managers and GitHub CLI commands. They do not prove availability of a live user bus, LaunchAgent domain or release.
