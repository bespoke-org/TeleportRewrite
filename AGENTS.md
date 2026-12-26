# Teleport

## PRs

- Check PR overlap and dependencies. Give concurrent PRs separate branches and worktrees. State any merge order.
- Push via SSH. Target `main` with focused PRs. File agreed follow-ups as issues. Merge only when explicitly asked and CI passes on the latest commit.

## Versioning

- Every PR into `main` must include exactly one version bump, even for docs, tests or CI. Use `workspace.package.version` in the root `Cargo.toml` as the source of truth. Commit both `Cargo.toml` and `Cargo.lock` in the PR.
- For a normal PR, increment patch by one relative to the latest `origin/main` (`0.7.12` → `0.7.13`). Do not bump again for review fixes or additional commits.
- For an explicitly requested release PR, increment minor and reset patch **instead** (`0.7.12` → `0.8.0`). Keep major at `0` until the user explicitly approves `1.0.0`.
- After each version edit, refresh `Cargo.lock` with `cargo metadata --format-version 1 > /dev/null`. Check the diff for unrelated dependency changes.
- Fetch `origin/main` before opening the PR and again before merging. If another PR landed first, rebase onto the new `origin/main` and recompute the version from that base, even if Git reports no conflict. Rerun checks, push the rebased branch with `--force-with-lease` and wait for CI on the new head.

## Design

- Start simple with idiomatic Rust and Swift. Justify abstractions, dependencies, persistence, scheduling, prioritization, live updates and new IPC operations with current user needs.
- When scope grows or changes, cut unnecessary mechanisms before polishing details. Protect user data, saved configs and tunnel recovery.
- Prefer native APIs and libraries over parsing command output. Reserve comments for rationale, surprises, constraints and safety.
- Keep per-operation capabilities for independent frontends. Bump Rust and Swift IPC versions together for breaking changes. Skip compatibility shims during development.
- Prefer native macOS controls and materials. Show working Swift prototypes early for subjective choices. Test both appearances and rapid interactions in-app.

## Verification

- Worktrees share the VPN. Use synthetic data, [isolated state and sockets](docs/ipc.md#standalone-mode), `TP_SOCKET` and separate app preferences. Require authorization for real configs, installs and service or network changes.
- Run [checks](README.md#development). Test realistic states as authorized. Distinguish loopback from live tunnels. Keep provider data out of logs, fixtures, screenshots and GitHub.
- Review the full diff before opening a PR. Ask “What could break? What would you omit if starting fresh?” For nontrivial PRs, have a fresh subagent repeat this review read-only. Verify findings, fix material issues and retest.
- Complete authorized install requests and verify the installed build. Report UI build and installation status.
- Hand off merge-ready PRs after CI passes on the latest commit. Summarize cause, fix and gaps, including untested states. Separate production and test counts for large diffs.
