# Implementation ledger

Start each round from the previous accepted milestone. Record tests, platform, evidence and unresolved limitations for each. Check off only verified behavior.

- [x] **R0 · Contracts and simulation.** Bootstrap Rust 2024, reproducible toolchain, lockfile, Linux and macOS CI. Define typed policy input, decisions and reasons. Reproduce three competing builds against synthetic traces. Document a repeatable comparison with ATS and aq. No benchmarks on shared hosts.
- [x] **R1 · Local execution on both platforms.** FIFO policy, single host daemon per user, IPC versioning, durable grants, run, doctor, plan, status, why, wait, drain, cancel. Implement native Linux and macOS measurements in separate tasks after agreeing the interface. Check 100 concurrent lightweight requests with zero overlap for exclusive grants. Two isolated daemons must make independent progress.
- [x] **R2 · Failure containment.** Descendants, nested execution, signal handling, stale permissions, recovery and idempotence. Linux systemd user scopes with verified limits, macOS process identity and explicit advisory limits. Docker external reservation. Simulate lost clients and daemon restarts. No OOM tests outside disposable environments.
- [x] **R3 · Agent integrations.** Shared skill, Herdr Core attribution on both machines, optional Herdr TUI adapter when detected, Orca workspace resolution, read-only MCP over stdio including SSH examples. Exercise missing tools, stale handles, host mismatches, redaction and event deduplication.
- [x] **R4 · Calibration.** Per-host profiles, dry-run estimates, bounded history, cold/incremental separation. Compare to fixed FIFO on identical traces and document errors before enabling adaptive admission.
- [x] **R5 · Operator experience.** Ratatui view, diagnostics and opt-in command adapters with nested execution tests. Preserve shell semantics and mise. Measure overhead.
- [x] **R6 · Release readiness.** Linux and macOS end-to-end gates, compatibility matrix, install/uninstall and rollback docs, CLI examples, threat model, packaged artifacts and validation of reproducible checks. Prepare release locally without publishing or deploying.

For each Rust milestone run formatting, Clippy with warnings denied and the workspace tests. Use platform CI for native coverage. Distinguish skipped tests and pending CI from passing results.

## R0 evidence

Rust 1.94.0 on macOS arm64 passed workspace formatting, Clippy on all targets with warnings denied and 12 locked tests. FIFO grants at 0, 100 and 200 ms shifted by 100 ms under temporary unrelated load. No grant at 913 MiB. Replay retains grant evidence but omits wait history. See [comparison protocol](COMPARISON.md) for unmeasured baselines. Hosted CI passed on Ubuntu and macOS for 1bd9bf9.

## R1 evidence

Rust 1.94.0 on macOS arm64 passed formatting, all-target Clippy with warnings denied and 89 workspace tests. Includes 18 Linux fixture tests and 15 macOS sampler tests. Temporary daemons with fake readings handled 100 outstanding sockets in ticket order, with zero overlapping grants in persisted events, and two independent queues held simultaneous grants. CLI tests preserved streams, argument boundaries and exit 23. IPC verified child PID and cancellation. Hosted CI passed on Ubuntu and macOS for d282c72. No live pressure or system limits tested. Snapshot history grows with requests. Uncertain grants block admission pending R2 recovery.

## R2 evidence

Rust 1.94.0 on macOS arm64 passed workspace formatting, strict Clippy and 137 tests. Isolated CLI tests covered signal forwarding, group descendants, nested reuse and upgrade denial, duplicate IDs, daemon restart, disconnected external reservations and audited release. Protocol v2 checks the launch identity and refuses expired registration. Synthetic tests exercised cgroup limits, OOM counters, boot and PID reuse. Real systemd, Docker, OOM and interactive PTY behavior were not exercised. Escaped process groups remain a limitation. Bind failures and uncertain external builds may require operator recovery. Hosted CI passed on Ubuntu and macOS for 520ddd2.

## R3 evidence

Rust 1.94.0 on macOS arm64 passed workspace formatting, strict Clippy and 162 tests. Context fixtures cover Herdr Core and TUI, managed Orca on both systems, Git, stale handles and absent binaries. An isolated MCP subprocess rejected mismatched hosts and mutation, returned consecutive event pages without duplicate sequences, omitted request and terminal IDs, and left daemon state unchanged. Shared skill structure validated. SSH examples only. No live Herdr or remote sessions exercised. Hosted CI passed on Ubuntu and macOS for d457e37.

## R4 evidence

Rust 1.94.0 on macOS arm64 passed workspace formatting, strict Clippy and 179 tests. A synthetic executable verified successful-only observations, mode and host separation, persistence across restart and fixed admission. Calibration retains 32 samples per bucket. The [offline comparison](CALIBRATION.md) found margin breaches of 1904 and 1454 MiB under predicted reservations, so adaptive admission stays disabled. Main-child peak RSS cannot measure simultaneous tree or external builder usage. Hosted CI passed on Ubuntu and macOS for bba20b5.

## R5 evidence

Rust 1.94.0 on macOS arm64 passed workspace formatting, strict Clippy and 198 tests. Both Bash and Zsh passed synthetic shim, nested ownership and cleanup checks. The [adapter measurements](INTEGRATIONS.md#adapter-coverage) include PATH emulation of mise. Shell tests skip absent interpreters. Dashboard tests used an in-memory terminal and checked wrapped scrolling and host pinning. An isolated CLI rejected noninteractive use and recursive shims. Restart tests now wait for a listening socket and passed three repeated runs. Hosted CI passed on Ubuntu and macOS for f1fd6ca.

## R6 evidence

Rust 1.94.0 on macOS arm64 passed workspace formatting, strict Clippy and 198 tests. The native 0.1.0 package passed archive manifest, metadata, byte repeatability, extracted CLI, SHA-256 and temporary-home install and uninstall checks. The [operations guide](OPERATIONS.md) covers compatibility and rollback. The [threat model](THREAT_MODEL.md) records trust and remaining gaps. No live services, cross-version downgrade, signing, publishing or deployment were tested. CI builds disposable native packages after the integration tests on Ubuntu and macOS. Hosted CI passed all checks including native release packaging on Ubuntu and macOS for 7b18039.
