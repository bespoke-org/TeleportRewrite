# Teleport

## PRs

- Check PR overlap and dependencies. Give concurrent PRs separate branches and worktrees. State any merge order.
- Push via SSH. Target `main` with focused PRs. File agreed follow-ups as issues. Merge only when explicitly asked and CI passes on the latest commit.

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
