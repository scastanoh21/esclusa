# Esclusa

A Rust scheduler for memory-intensive commands launched by coding agents.

Each execution host owns its queue. A Mac running Herdr schedules its own builds. A Linux VPS schedules its own builds. An SSH client can inspect the remote queue without reserving local RAM. Editing and ordinary shell work stay independent.

## Planned workflow

```sh
esclusa plan -- cargo build
esclusa run -- cargo build
esclusa status --json
esclusa why E43
```

These examples describe the target interface. See the [implementation ledger](docs/ROADMAP.md) for verified functionality and the [design](docs/DESIGN.md) for execution guarantees.
