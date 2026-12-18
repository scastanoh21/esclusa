---
name: puffkip
description: Schedule an authorized memory-intensive build through Puffkip, inspect a delayed grant, or reconcile an interrupted request on its execution host. Use for Puffkip-managed work in Herdr, Orca and shells.
---

# Schedule one operation

Identify the execution host first. Check `puffkip status --json` there and retain its host ID. For SSH work, confirm the destination repository and revision inside the destination shell. Run Puffkip there. Leave the local queue untouched.

Wrap the single expensive command, preserving the original working directory, arguments, streams and environment. Keep editing and ordinary shell work outside the reservation. Use `puffkip plan -- cargo build` to check the estimate. For an unrecognized heavy command, give both plan and run the same explicit `--mib N` based on a known profile. Reserve the complete Docker build once.

Choose a fresh opaque request ID for each operation. Use 1–64 ASCII letters, digits, underscores or dashes. Keep it with the host ID until completion. For example, with the chosen ID in `request`, run `puffkip run --id "$request" -- cargo build`. Avoid wrapping an entire agent or long-lived shell.

If delayed, inspect `puffkip why "$request"` and `puffkip doctor` from another shell on that host. Allow a queued operation to progress. For a known active request use `puffkip wait "$request"`. Never resubmit under a fresh ID to bypass the queue. A lost connection leaves the outcome unknown. Recheck host and original ID before any retry. Report uncertainty if the daemon cannot account for the operation. Recovery requires independent evidence that the whole operation has stopped, including external builders.

MCP supports inspection only. Pin the host, use numeric tickets for why, and keep each event cursor with its host. Neither this skill nor MCP intercepts arbitrary commands.

For a new local Herdr Core agent with Standard shims already enabled, use `puffkip herdr check -- claude` and `puffkip herdr run -- claude`. A template can invoke the absolute Puffkip executable with `herdr exec -- opencode`. Check pnpm resolution in the child shell. Inspect external builds in `puffkip doctor` or the dashboard's `e` view. Treat unknown coverage as unverified.

For Antigravity CLI with Standard shims, launch a new agent using `puffkip agent -- agy`. Inspect the child shell's PATH if doctor reports `child_path_lost`. Use plan and why to compare requested bytes with the remaining budget and review pressure evidence. Unknown CPU or RSS is unavailable data.

## Build adapters

When Playwright builds Vite in its web server command, budget the outer run for the whole tree. Check the Vite plan first. If a nested request exceeds its parent, prebuild separately and serve that output, or size the next outer run from measured combined usage. Extra slots cannot resolve a parent waiting for its own child.

Use `puffkip plan -- pnpm exec tsc -b` before a TypeScript build. Recognized work includes pnpm typecheck, build and run build, known Node compiler entries, tsc, vite build, vitest run and Docker Compose build or up --build. Leave watchers and servers outside the queue. Treat Compose builds as external. Do not start them inside another grant.

For explicitly requested session adapters on macOS Bash 3.2, source a private file and verify the function.

```bash
if puffkip_tmp=$(mktemp "${TMPDIR:-/tmp}/puffkip.XXXXXXXX"); then
  if puffkip adapters bash > "$puffkip_tmp" && source "$puffkip_tmp"; then
    declare -F pnpm
  fi
  rm -f -- "$puffkip_tmp"
  unset puffkip_tmp
fi
```

Zsh supports `source <(puffkip adapters zsh)`. Use `puffkip_adapters_cleanup` afterwards. For a known small test project only, `export PUFFKIP_ADAPTER_MIB=512` changes every heavy adapter reservation in that environment. Restore defaults with `unset PUFFKIP_ADAPTER_MIB`. Prefer `puffkip run --mib 512 -- pnpm run build` for a single measured test. Never lower a host margin to bypass pressure.

Check the pinned MCP status coverage and prevention fields when available. If an external build is active, let it finish and check the child PATH. Inspect an existing ticket with why during cooldown. Never resubmit the same job, change guard settings or reduce a reservation just to bypass a wait. The empirical estimate from `puffkip learning show` is informational.
