# xraytun-next

A parallel rewrite of xraytun. The released v0.9.2 tree (`../xray-tun`) is frozen. This directory implements v1.

## Installing on macOS

Download a prerelease tagged `xraytun-next-v*` from [Releases](https://github.com/harodggg/xrayTun/releases).

These builds lack Apple Developer ID signing and notarization. On first launch, Gatekeeper may say Apple cannot check the application for malicious software. This is expected for an unnotarized app. To open it:

1. Control-click or right-click XrayTun.app in Applications, choose Open, then confirm Open.
2. Or go to System Settings > Privacy & Security, find XrayTun, and choose Open Anyway.
3. Or run `xattr -dr com.apple.quarantine /Applications/XrayTun.app`.

On Nodes, paste a subscription body or share link, or enter a URL in Settings > Subscriptions. Select the current node and click Start on the Dashboard. The first launch asks for administrator approval to install the helper. The DMG also contains a first-launch text file. See the full instructions in
[`docs/install/FIRST-LAUNCH.txt`](docs/install/FIRST-LAUNCH.txt).

> **TUN is the sole product mode** as of the October 16, 2026 decision to drop SOCKS proxy support. The UI has no mode selector. Settings shows the local Xray API address. The CLI sends `tun` for `connect`. The daemon retains the internal SOCKS datapath for end-to-end tests because CI cannot run the privileged TUN setup.
>
> Hardware acceptance is still pending for TUN authorization, utun, routes and DNS. The status section records demonstrated results only.

## Suggested reading order

1. [Contract freeze](docs/architecture/00-CONTRACT-FREEZE.md): contract, five invariants and file ownership. Read before editing.
2. [Architecture](docs/architecture/ARCHITECTURE.md): design rationale and diagrams.
3. [`crates/xt-contract/`](crates/xt-contract): authoritative types for communication between components.
4. [Verification](docs/verification): evidence behind the status section.

## Layout

```
crates/
  xt-contract   Types, errors, events and frames (no I/O or unsafe)
  xt-state      Connection lifecycle state machine (pure functions)
  xt-bus        In-process event bus
  xt-settings   Settings file with atomic replacement
  xt-subs       Subscription parsing (pure functions)
  xt-xrayconf   Xray configuration generation (pure functions)
  xt-ipc        AF_UNIX transport for length-prefixed JSON frames
  xt-nodes      Node catalog and selection without fallback
  xt-stats      Measured byte counts from StatsService
  xt-probe      Measured time to first byte
  xt-datapath   Xray child lifecycle and event-driven readiness
  xt-daemon     Control daemon that assembles the services
  xt-cli        Headless client using the same contract as the UI
apps/ui         React UI for rendering and input
scripts/guard.sh Automated invariant checks
```

## Environment

```bash
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export PATH="$CARGO_HOME/bin:$PATH"
```

End-to-end tests require a real Xray executable, supplied separately:

```bash
export XT_XRAY_BIN=/path/to/xray      # Or put xray on PATH
```

Tested with `Xray 26.3.27 linux/amd64`. Scripts and tests look up `XT_XRAY_BIN` (formerly `XRAY_BIN`), then `xray` on `PATH`. A missing executable fails the test because a skipped run cannot establish end-to-end success.

## Status at the September 29, 2026 freeze

Run the acceptance checks:

```bash
bash scripts/verify.sh          # All checks including real Xray end-to-end and UI tests
bash scripts/verify.sh --fast   # Guard, clippy and unit tests
```

Latest recorded result: **7/7 passed**. Guard, clippy, cargo test (128 passed), real Xray end-to-end (three rounds, measured bytes and stats), UI tsc, UI vitest (29 passed) and UI build.

**Verified:** proxy connect, disconnect, switch and measured traffic statistics using real processes, bytes and events. The UI binds contract fields and distinguishes missing samples from zero. Automated checks cover the five invariants.
**Unverified at the freeze:** macOS TUN and its helper, hardware acceptance, production Tauri transport, remote subscription fetches, external probe targets and UI appearance. The complete list is in
[`docs/verification/FINAL-VERIFY.md`](docs/verification/FINAL-VERIFY.md) §5.

## Verification

```bash
bash scripts/guard.sh                                   # Check the five invariants
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p xt-daemon --test e2e_real_xray -- --nocapture   # Real processes and byte transfers

cd apps/ui && npm test && npx tsc --noEmit && npm run build
```

> See `docs/verification/FINAL-VERIFY.md` for the record of verified and outstanding items.
