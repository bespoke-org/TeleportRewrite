# Teleport

## Parallel PRs

- Use a separate branch and worktree per concurrent PR. Check issue dependencies and open PRs for overlap. State the merge order when PRs depend on each other.
- Push via SSH and open a focused PR against `main`. Track agreed follow-ups in GitHub issues. Merge only when explicitly asked and CI passes on the latest commit.

## Design choices

- Prefer the smallest idiomatic Rust or Swift change. Justify new state or abstractions with a concrete failure or use case. Keep safeguards for user data and tunnel recovery.
- Preserve per-operation capabilities so independent frontends can use the same daemon. For breaking IPC changes, bump the version in Rust and Swift together. Skip compatibility shims during development. Preserve saved configurations.
- Prefer native macOS controls and materials. For subjective UX choices, show a working Swift prototype early. Check both appearances and rapid interactions in the running app.

## Verification and review

- Worktrees share the installed VPN. Use synthetic data, [isolated daemon state and sockets](docs/ipc.md#standalone-mode), `TP_SOCKET`, and separate app preferences. Get authorization before using real configs, installing builds, or changing services or networking.
- Run the [relevant checks](README.md#development). Distinguish loopback tests from live tunnel verification. Keep provider data out of logs, fixtures, screenshots, and GitHub.
- For nontrivial code changes, ask a fresh subagent for a read-only review of the full diff. Ask what could break and what could be deleted. Verify findings and retest fixes.
- Briefly explain the cause, fix, and verification gaps. Break down large diffs into production code and tests. For UI work, say which build the user can try and whether it's installed.
