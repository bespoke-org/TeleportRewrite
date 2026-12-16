# Contributing to Teleport

For a bug, include the commit, macOS and Xray versions, steps to reproduce, and what you expected and observed. For a larger change, open an issue first so we can discuss the user need and check for overlapping work. [Report vulnerabilities privately](SECURITY.md).

## Develop without touching your VPN

Start with the [build requirements](../README.md#quick-start) and [architecture](../docs/architecture.md). Run these commands from the repository root on macOS.

```sh
just lint
just test
just test-bundled-xray
```

`just test-bundled-xray` builds and signs the app, then tests its Xray executable over loopback without opening the app. Use `just test-xray` to test a standalone Xray instead. On Linux, run `cargo test --workspace --locked` for the Rust workspace.

For manual testing, use [standalone mode](../docs/ipc.md#standalone-mode) with temporary state, a private socket and synthetic portals. Set `TP_SOCKET` before using `just cli`. The app still uses your macOS preferences, so use a separate test account for UI work. A standalone daemon does not isolate system routes or DNS. Leave Connect off unless you intend to change the machine’s network.

## Send a pull request

- Branch from `main` and target `main`. Keep the change focused and include a regression test for bug fixes.
- Explain the user-visible effect, checks run, and anything untested. Distinguish loopback tests from a live tunnel. For UI changes, check light and dark appearances and rapid interactions.
- Review the diff and any screenshots for personal or provider data. Use fictional names and reserved domains such as `example.invalid`. Keep real links, configs, logs and credentials out of Git and GitHub.
- Preserve third-party notices and identify any new dependencies or borrowed code and their licenses.

Submit only work you have permission to contribute under [GPL-3.0-or-later](../LICENSE).
