# Agent integrations

Run one daemon per execution user on each host. Keep each state directory private and local. The random host ID identifies that scheduler's persisted state, so never copy its state to another host. Use `esclusa status --json` on each machine to obtain the corresponding host value. Record request IDs only in the calling session.

## Attribution

The client checks Herdr Core's HC_TERMINAL_ID and attempts a matching local `hc get --json` lookup. The optional Herdr TUI adapter reads the current pane only with HERDR_ENV=1 and a safe pane ID. Managed Orca clients use `worktree current --json` and check host and directory membership. Git common directory and worktree or generic shell metadata provide fallbacks. A stale handle can leave degraded attribution. These hints never grant launch rights. The local snapshot contains truncated digests for context, including available parent information. Treat these as linkable metadata.

The [shared skill](../skills/esclusa/SKILL.md) is supplied in the repository. Enable it in the agent of your choice. It covers explicitly wrapped commands only.

## Read-only MCP

Configure a local stdio server with executable `esclusa` and arguments `mcp --host HOST`, replacing HOST with the 32 hexadecimal characters from that scheduler. For a selected SSH destination, use executable `ssh` and arguments as shown below. The destination must already have Esclusa available and the intended daemon running. Keep stdout reserved for newline-delimited JSON-RPC.

```sh
ssh -T build-example 'esclusa status --json'
ssh -T build-example 'esclusa mcp --host 0123456789abcdef0123456789abcdef'
```

Replace the example alias and synthetic host ID. A remote MCP connection makes no local reservation. All four tools require a matching host argument. Status returns active and queued tickets, plan accepts cargo, rustc or docker, and why accepts a positive ticket. Events accepts after (default 0) and limit (1–100). Save the returned host and next sequence together. Advance only after consuming the page and deduplicate by host and sequence. A replaced database requires reselecting the host. Results omit command lines, environment, paths, request names and terminal handles.

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"events","arguments":{"host":"0123456789abcdef0123456789abcdef","after":0,"limit":20}}}
```

## Remote commands

Use a separate authorized SSH shell for execution. Select the destination checkout explicitly. In that shell, with an absolute destination path, a full expected commit and a unique request ID supplied separately, verify the revision before scheduling.

```sh
cd -- "${destination:?}" &&
  test "$(git rev-parse --verify HEAD)" = "${revision:?}" &&
  esclusa run --id "${request:?}" -- cargo build
```

Check for local modifications in that checkout when the build requires a clean revision. On transport failure, inspect the same scheduler and request before deciding how to proceed. MCP cannot execute a command, cancel a job or confirm that an external builder has stopped.

## Adapter coverage

Run `cargo test --locked --test local shell_adapters -- --nocapture`. The fixture selects temporary shims from a PATH entry containing spaces and uses an isolated daemon with synthetic memory. It tests each available shell separately. An absent shell prints a skip message. The fixture emulates an activated mise PATH without modifying a real installation.

On macOS arm64 both Bash and Zsh scheduled two of two heavy outer calls (Cargo build and Docker with a global debug flag). Each nested rustc invocation reused its parent grant. Version and metadata calls generated zero reservations. Empty arguments, spaces, a literal wildcard, a trailing flag, stderr, exit 27, existing aliases and functions, and cleanup were checked. This covers the named cases only.

| Shell | Direct version | Wrapped version | Added time | Scheduled build with nested call |
| --- | ---: | ---: | ---: | ---: |
| Bash | 6.14 ms | 8.69 ms | 2.55 ms | 604 ms |
| Zsh | 6.36 ms | 9.94 ms | 3.58 ms | 550 ms |

These are individual wall-clock observations from the debug integration test. The version paths each had one warm-up. Timings include shell startup, function loading where applicable and synthetic executable startup. The scheduled path also includes context discovery, durable writes and a second invocation. No real compilation or Docker workload ran in the fixture. The timings are unsuitable as production latency targets.
