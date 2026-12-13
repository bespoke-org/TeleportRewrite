# Working on Teleport

When asked for an opinion, give a recommendation and explain the tradeoff. For implementation work, handle routine decisions yourself. Bring consequential product choices to the user early with a concrete example or a small Swift prototype.

## Parallel work and PRs

- Read the issue, comments, and any parent tracker. Check open PRs for overlap. Respect prerequisites, link dependent PRs, and state the merge order.
- Use one worktree and branch per concurrent PR. Check `git status -sb` first. Start independent work from freshly fetched `origin/main` unless given another base. Never switch branches under another agent, stash their work, or stage unrelated files.
- Aim for one reviewable outcome, including affected clients and tests. Leave unrelated cleanup out. Track agreed follow-ups in GitHub issues with concrete acceptance criteria. Check for duplicates first.
- Push your branch via SSH and open a PR against `main` by default. Respect requests to stop at a sketch, review, or uncommitted diff. **Merge only when explicitly asked.**

## Keep the design small

Start with the [architecture map](docs/architecture.md) and nearby tests. Name the concrete problem each new layer, flag, or retry solves. Measure before optimizing. Try a 1,000-node fixture before complicating an API to save bytes.

### Rust

- Make call sites explain themselves, as in `list()` and `list_from(&source)`. Use typed enum variants for distinct outcomes. Avoid cloning whole catalogs or tying a returned borrow to a temporary lookup key. Comment on non-obvious invariants.
- Keep transitions in `tp-state`. One `tp-daemon` session task owns Xray and teardown. Slow work must leave disconnect and shutdown responsive. Only the privileged helper changes system networking.
- Never silently switch servers or fall back from TUN to a proxy. Preserve recovery records until cleanup succeeds. Distinguish an empty catalog from a failed read so an import cannot overwrite saved portals.

### Shared protocol

- Preserve per-operation capabilities so different frontends can use the same daemon. Update `tp-contract`, the daemon, affected clients, wire tests, and [IPC docs](docs/ipc.md) together. Check CLI text, `--json`, and exit codes.
- For breaking wire changes, bump the protocol version in Rust and Swift together. Skip compatibility shims during development unless requested. Preserve saved configurations.
- An accepted command can still fail. Confirm the intended node and TUN state from the daemon. After a lost reply, refresh the snapshot without replaying the mutation.

### Swift and macOS

- Keep views small, observable UI state on `MainActor`, and socket work in `DaemonClient`. Respect Swift 6 isolation and task cancellation. Prevent stale replies from replacing newer state. Guard APIs newer than the [deployment target](macos/Package.swift).
- Prefer native controls, system colors, and native materials like Liquid Glass. Use AppKit for interactions SwiftUI cannot express well. Keep the menu fast and compact. Choose portals in the menu and manage them in Settings.
- Keep connection recovery in the menu. Report failed Settings actions where the user initiated them. Avoid redundant hints, stacked dialogs, and internal IDs in labels.
- Exercise UI changes in the running app. Check light and dark mode, long names and lists, keyboard and pointer input, and rapid transitions. Look for flicker, layout shifts, and conflicts with system preferences.

## Verify safely

Reproduce bugs first. Add focused regression tests for observable behavior and meaningful failure paths. For visual or timing bugs, give repeatable steps and evidence.

- Worktrees share the installed VPN. Use synthetic fixtures, a [private state directory and socket](docs/ipc.md#standalone-mode), `TP_SOCKET` for each client, and isolated app preferences. By default `just cli` targets the user's daemon and `just run` can register services. Clean up only your own test processes.
- Use live configs, change the [installation or services](docs/macos.md), or alter system networking only with user authorization. Keep the original `Teleport.app` untouched. Exclude real provider URLs, endpoints, credentials, and messages from logs, fixtures, screenshots, and GitHub.
- For code changes on macOS, run `just lint` and the [affected suites](README.md#development) (`just test-rust`, `just test-swift`, `just test-integration`). Use `just test` across layers, `just test-xray` for Xray changes, and `just build` for packaging. Loopback success does not prove live TUN, DNS, or rollback.
- Keep shared Rust building on Linux with the [minimum Rust version](Cargo.toml). Run `cargo test --workspace --locked` there.

## Review and hand off

1. Read the full diff against the PR base. Ask what can be deleted. Keep safeguards that prevent data loss, leaks, and incorrect connection state.
2. For nontrivial code changes, ask a fresh subagent to review the full diff for correctness, idiomatic code, and unnecessary complexity. Reviewers work read-only, cite evidence, and do not delegate further. If delegation is unavailable, do a separate review pass and say so. Verify findings, fix material issues, and rerun affected checks.
3. Keep the PR and handoff short. Explain the problem, cause, fix, and how to verify it. Break down large diffs by area, separating tests from production code. Report checks, remaining gaps, and whether the app was installed. Use `Fixes #N` only for fully addressed issues.
4. Before an authorized merge, resolve review findings, recheck overlap with `main`, and require green [CI](.github/workflows/ci.yml) on the latest head. Prefer a rebase merge. Verify the merge and linked issues.
