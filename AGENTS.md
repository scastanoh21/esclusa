# Puffkip engineering

The coordinator owns integration, acceptance and pushes. The requested coordinator is Codex gpt-6.3-astra. Use Orca orchestration with OpenCode nan/deepseek-v4-flash for all worker tasks. Keep the requested models. No silent fallback.

Read docs/ROADMAP.md and docs/DESIGN.md. Work in phase order. Assign one bounded task per worker, with explicit file ownership and evidence. Parallelize only independent changes with agreed interfaces. Share the existing project workspace when compatible. OpenCode model selection in Orca requires an existing workspace. Serialize Cargo manifests, lockfile, heavy builds and integration. Workers never stage unrelated edits or push. Use the Orca reporting protocol.

The coordinator reviews diffs, runs integration checks, records evidence and blockers in the ledger, commits and pushes accepted increments to origin/main. Verify remote HEAD. Continue automatically through all phases. Keep fixes in the same round until its gate passes. Report real gaps.

Implement original Rust code. Use synthetic fixtures. Keep operational data, credentials, local paths, private repositories, actual session IDs and logs outside Git. No deployment, package publication, changes to global hooks, other workspaces or live infrastructure. Tests must run within temporary, isolated state. Do not stress the development machine. Never kill unrelated processes or start workers from a worker.
