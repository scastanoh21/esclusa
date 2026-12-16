---
name: esclusa
description: Schedule an authorized memory-intensive build through Esclusa, inspect a delayed grant, or reconcile an interrupted request on its execution host. Use for Esclusa-managed work in Herdr, Orca and shells.
---

# Schedule one operation

Identify the execution host first. Check `esclusa status --json` there and retain its host ID. For SSH work, confirm the destination repository and revision inside the destination shell. Run Esclusa there. Leave the local queue untouched.

Wrap the single expensive command, preserving the original working directory, arguments, streams and environment. Keep editing and ordinary shell work outside the reservation. Use `esclusa plan -- cargo build` to check the estimate. For an unrecognized heavy command, give both plan and run the same explicit `--mib N` based on a known profile. Reserve the complete Docker build once.

Choose a fresh opaque request ID for each operation. Use 1–64 ASCII letters, digits, underscores or dashes. Keep it with the host ID until completion. For example, with the chosen ID in `request`, run `esclusa run --id "$request" -- cargo build`. Avoid wrapping an entire agent or long-lived shell.

If delayed, inspect `esclusa why "$request"` and `esclusa doctor` from another shell on that host. Allow a queued operation to progress. For a known active request use `esclusa wait "$request"`. Never resubmit under a fresh ID to bypass the queue. A lost connection leaves the outcome unknown. Recheck host and original ID before any retry. Report uncertainty if the daemon cannot account for the operation. Recovery requires independent evidence that the whole operation has stopped, including external builders.

MCP supports inspection only. Pin the host, use numeric tickets for why, and keep each event cursor with its host. Neither this skill nor MCP intercepts arbitrary commands.
