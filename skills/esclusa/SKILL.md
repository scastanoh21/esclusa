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

## Build adapters

Use `esclusa plan -- pnpm exec tsc -b` before a TypeScript build. Recognized work includes pnpm typecheck, build and run build, known Node compiler entries, tsc, vite build, vitest run and Docker Compose build or up --build. Leave watchers and servers outside the queue. Treat Compose builds as external. Do not start them inside another grant.

For explicitly requested session adapters on macOS Bash 3.2, source a private file and verify the function.

```bash
if esclusa_tmp=$(mktemp "${TMPDIR:-/tmp}/esclusa.XXXXXXXX"); then
  if esclusa adapters bash > "$esclusa_tmp" && source "$esclusa_tmp"; then
    declare -F pnpm
  fi
  rm -f -- "$esclusa_tmp"
  unset esclusa_tmp
fi
```

Zsh supports `source <(esclusa adapters zsh)`. Use `esclusa_adapters_cleanup` afterwards. For a known small test project only, `export ESCLUSA_ADAPTER_MIB=512` changes every heavy adapter reservation in that environment. Restore defaults with `unset ESCLUSA_ADAPTER_MIB`. Prefer `esclusa run --mib 512 -- pnpm run build` for a single measured test. Never lower a host margin to bypass pressure.
