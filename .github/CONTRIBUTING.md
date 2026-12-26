# Contributing to Teleport

For a bug, include the commit, macOS and Xray versions, steps to reproduce, and what you expected and observed. For a larger change, open an issue first so we can discuss the user need and check for overlapping work. [Report vulnerabilities privately](SECURITY.md).

## Develop without touching your VPN

Start with the [build requirements](../README.md#quick-start) and [architecture](../docs/architecture.md). Run these commands from the repository root on macOS.

```sh
just lint
just test
just test-xray
```

On macOS, `just test-xray` builds and signs the app, checks the packaged LaunchAgent and tests the bundled Xray over loopback without opening the app. Set `TP_XRAY_BIN` to an absolute executable path to test a standalone Xray and skip the app build.

On Linux, run `cargo test --workspace --locked` for the Rust workspace. `just test-xray` uses `xray` on PATH unless you set `TP_XRAY_BIN`.

For manual testing, use [standalone mode](../docs/ipc.md#standalone-mode) with temporary state, a private socket and synthetic portals. Set `TP_SOCKET` before using `just cli`. The app still uses your macOS preferences, so use a separate test account for UI work. A standalone daemon does not isolate system routes or DNS. Leave Connect off unless you intend to change the machine’s network.

## Inspect Rust coverage locally

Install the optional tools once, then run `just coverage` whenever you want to find untested code.

```sh
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --locked
just coverage
```

The command runs the Rust workspace tests and opens an HTML report in your browser. It skips Swift and the tests that require Xray or the packaged LaunchAgent. Inline test modules count toward the totals, so check the highlighted lines in each file.

## Send a pull request

- Branch from `main` and target `main`. Keep the change focused and include a regression test for bug fixes.
- Bump `workspace.package.version` in `Cargo.toml` once per PR, including docs and tests. Increment patch by one from the latest `origin/main`. Only a release PR increments minor and resets patch to zero. If another PR lands first, rebase and recalculate even when Git reports no conflict.
- Run `cargo metadata --format-version 1 > /dev/null` to refresh `Cargo.lock`, check the diff and commit both files. Run `just version` to check the result.
- Explain the user-visible effect, checks run, and anything untested. Distinguish loopback tests from a live tunnel. For UI changes, check light and dark appearances and rapid interactions.
- Review the diff and any screenshots for personal or provider data. Use fictional names and reserved domains such as `example.invalid`. Keep real links, configs, logs and credentials out of Git and GitHub.
- Preserve third-party notices and identify any new dependencies or borrowed code and their licenses.

Submit only work you have permission to contribute under [GPL-3.0-or-later](../LICENSE).
