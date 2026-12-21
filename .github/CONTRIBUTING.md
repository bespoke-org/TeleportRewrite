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

### Verify a mixed subscription

The [mixed feed tests](../crates/tp-daemon/tests/mixed_feed/mod.rs) generate 31 single portals and six groups. `just test` checks the catalog, refresh and restart. `just test-xray` validates proxy and TUN configurations, probes all 37 portals and switches between five transports over loopback. The test server redirects requests to a local origin. These checks do not install routes or exercise macOS DNS.

For live verification on a separately authorized test Mac, use a synthetic subscription with controlled upstreams, resolvers and distinct egress addresses. Record the commit, macOS build and Xray version. Keep configuration, proxy and live VPN results separate.

1. Record the direct HTTP and DNS results before connecting. Import the feed, select a group, refresh with the entries reordered and restart the daemon. Confirm the selection and group membership survive.
2. Connect in VPN mode. For each transport, switch portals and verify a fresh request from an app without proxy settings reaches the expected upstream. Check both the destination and physical interface. Test group failover by taking the preferred member offline and bringing it back.
3. Compare fresh A, AAAA and TXT lookups with and without profile DoH. Drop resolver replies and check for fallback to the physical resolver. Follow the [live verification checklist](../docs/macos.md#live-verification-checklist) for recovery and teardown. Confirm the original routes and DNS return on disconnect.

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
- Explain the user-visible effect, checks run, and anything untested. Distinguish loopback tests from a live tunnel. For UI changes, check light and dark appearances and rapid interactions.
- Review the diff and any screenshots for personal or provider data. Use fictional names and reserved domains such as `example.invalid`. Keep real links, configs, logs and credentials out of Git and GitHub.
- Preserve third-party notices and identify any new dependencies or borrowed code and their licenses.

Submit only work you have permission to contribute under [GPL-3.0-or-later](../LICENSE).
