# Shipping an installable XrayTun.app for macOS

> On September 30, 2026, the user chose to build the complete XrayTun.app. This upstream plan records each phase's deliverables, acceptance criteria, and test environment. The Linux development host could not build and run the macOS app. The plan distinguishes evidence from Linux CI, GitHub's `macos-14` runners, and the user's Mac. An untested step remains unverified.

## 0. Starting point

| Area | Status when this plan was written |
| --- | --- |
| XrayTun Next | Proxy (SOCKS) mode only: connect, disconnect, switch nodes, actual traffic counts, and a headless CLI. |
| macOS-specific code | No utun, launchd integration, helper, SecCode verification, or Tauri host. |
| Published Mac build | Only the original codebase's `XrayTun_0.9.2_x86_64_arm64.dmg/.zip`. Behavior on a physical Mac remained unverified. |
| Local Linux checks | All platform-independent logic, including 128 existing tests and a real-Xray end-to-end test. |
| macOS CI | Build, unit and end-to-end tests, universal binary checks, and CLI smoke tests. |
| User's Mac | Actual TUN traffic takeover, helper installation and rollback, menu bar interaction, and Gatekeeper/notarization behavior. |

## 1. Components required for the app

All four components were missing from the rewrite at the start of this plan:

1. A TUN data plane to create utun, assign addresses, install routes, change DNS, and roll changes back from a snapshot.
2. A privileged helper with launchd installation, peer SecCode verification, and a closed command set. Only the helper may change system networking.
3. TUN support in the control plane. Startup has two phases: `TunUp`, wait for readiness, then `CommitRoutes`. The state machine already reserves `ConnectPhase::CommittingRoutes`.
4. A Tauri 2 host for the existing React UI, packaging as an `.app` and DMG, signing, and notarization.

The first two components adapt the original author's MIT-licensed design to the new architecture. The third wires them together. The fourth produces a distributable app. Packaging alone would produce a shell that could launch without carrying traffic.

## 2. Phases and acceptance criteria

### S0. macOS release pipeline (initial phase)

The `macos-core` job in `.github/workflows/xraytun-next-release.yml` produces a universal command-line package with `xt-daemon` and `xt-cli`. Run the following on `macos-14` and record commands and output in CI:

1. Pass `cargo clippy --all-targets -D warnings`.
2. Pass `cargo test --workspace`, including real bytes through xray and statistics from StatsService.
3. Build each architecture and confirm that `lipo -archs` reports `x86_64 arm64`.
4. Start an actual daemon and smoke-test `hello` and `status`.
5. Produce `xraytun-next-<ver>-macos-universal.tar.gz` and its SHA-256 digest.

The .app, TUN path, and helper belong to later phases. S0 alone cannot establish that the Mac app is ready.

### S1. macOS networking layer (`xt-macos-net` in the initial plan)

The new crate creates and tears down utun, configures addresses, adds and removes routes, and sets and restores DNS. It records a snapshot before changing the network and uses it to recover after a crash. Follow the original project's constraints: invoke external commands by absolute path with an argument vector, keep the privilege boundary closed, and record every system network change needed for recovery.

Compile and run unit tests in macOS CI. A controlled experiment on the runner creates utun, installs a route for a **test prefix**, and removes it. Read DNS without changing it. Leave the default route alone so the runner keeps its own network connection.

### S2. Privileged helper (`xt-helperd`)

Deliver a root daemon, launchd plist, install/uninstall flow with user authorization, peer validation, and a closed command set. macOS CI checks compilation, framing, the permitted commands, and rejection of unknown requests. Installation and rollback need a physical Mac because installing a launchd daemon on a CI runner is unreliable. Providing an installer completes the implementation. A successful installation still requires a recorded test.

### S3. Connect TUN to the control plane

The daemon supports proxy and TUN paths. For `Connect{ mode: tun }`, generate the configuration, call `helper.TunUp`, take the descriptor with `TakeTunFd`, spawn xray with `XRAY_TUN_FD`, wait for readiness, call `helper.CommitRoutes`, and enter `Connected`. Disconnect in reverse order. A failure ends at `Disconnected + last_error` without fallback.

Run state-machine and protocol tests that need no TUN device on macOS CI. Verify actual TUN behavior on the user's Mac. Under this plan, advertise `Capability::TunMode` only after S3 and physical-device acceptance. Until then the UI has no TUN entry.

### S4. Desktop host and UI (Tauri 2 and existing React interface)

Deliver a Tauri 2 menu bar and main window, replace the `apps/ui` transport with Tauri channels, gate the TUN switch on `capabilities`, and produce an `.app` plus DMG/ZIP in CI. On macOS CI, require a successful `tauri build`, both architectures in `lipo -archs`, and a passing `codesign --verify --strict` for the self-signed build. The existing UX tests check that the UI accurately reflects daemon state.

The original repository's `release.yml` already built and verified a universal app and DMG. Its sequence was to install two Rust targets, combine the core binaries with lipo, build with Tauri, check both architectures, then verify the signature.

### S5. Signing and notarization

Sign with Developer ID, submit with `notarytool`, and staple the ticket so Gatekeeper permits the downloaded app to open normally. This needs an Apple Developer account, a certificate, and an app-specific password or API key. The development host has no such credentials. The user would provide them in `.secrets/`, outside version control.

Without credentials, distribute the build as explicitly **unnotarized**. The instructions should describe removing the quarantine attribute with `xattr -dr com.apple.quarantine`. Do not claim that Gatekeeper will open it without prompting.

### S6. Acceptance on the user's Mac

1. Replace the app with the new build. Connect, switch nodes, and disconnect.
2. Compare the IP address before and after connecting to confirm TUN actually takes over traffic.
3. Trigger a failure and confirm that the app reports the cause and does not reconnect automatically.
4. Disconnect or quit and confirm that DNS and routes return to their original state.
5. Install and uninstall the helper once. Check for leftover installation artifacts.

## 3. Where to verify each phase

| Phase | Linux CI | macOS CI | User's Mac |
| --- | --- | --- | --- |
| S0 CLI core | — | Build, tests, smoke test, universal binary | Optional CLI run |
| S1 networking layer | Cannot build the macOS implementation | Compile and run the controlled route experiment | Real TUN behavior |
| S2 helper | — | Compile and test the protocol | Install, roll back, uninstall |
| S3 TUN integration | — | State-machine and protocol tests | End-to-end takeover |
| S4 host and packaging | — | Tauri build and artifact checks | Interaction |
| S5 signing and notarization | — | With credentials | Install and open by double-clicking |
| S6 acceptance | — | — | All acceptance steps |

## 4. Inputs from the user

1. **Apple Developer credentials**, needed only for S5: a Developer ID Application certificate and notarytool credentials (app-specific password or API key) in `.secrets/`.
2. **A physical Mac** for S6 and any claim about actual device behavior.
3. **A decision on reusing the original macOS design.** The author recommends reusing the design. It captures lessons about descriptor handoff, two-phase startup, and snapshot rollback. Both codebases have the same author and license.

## 5. Frozen interfaces for S1, S2, and S3

`xt-macosnet` handles utun, addresses, routes, DNS, and snapshot rollback. On other platforms it compiles a stub whose operations return `Unsupported`, keeping `cargo test --workspace` available on Linux for fast feedback.

```rust
// Only the helper calls xt-macosnet. See docs/architecture/ARCHITECTURE.md §1.2.
pub struct TunRequest {
    pub addresses: Vec<String>,      // For example, "198.18.0.1/15".
    pub mtu: u16,
    pub bypass_routes: Vec<String>,  // Direct LAN and gateway host routes, installed during setup.
    pub default_routes: Vec<String>, // 0.0.0.0/1 and 128.0.0.0/1, installed at commit.
    pub dns_servers: Vec<String>,
}
pub struct TunSession { pub id: String, pub interface: String }

/// Create the interface, configure addresses and bypass routes, and save a snapshot.
/// Leave default routes and DNS untouched during this phase.
pub fn tun_up(req: &TunRequest) -> Result<TunSession, ErrorBody>;
/// Return the utun descriptor for the helper to send to the daemon via SCM_RIGHTS.
pub fn take_fd(session: &TunSession) -> Result<std::os::fd::RawFd, ErrorBody>;
/// Install default routes and change DNS. A failure must support full rollback.
pub fn commit_routes(session: &TunSession) -> Result<(), ErrorBody>;
/// Restore the snapshot in reverse order: DNS, routes, then interface.
pub fn tun_down(session: &TunSession) -> Result<(), ErrorBody>;
/// Recover incomplete state from a previous crash, including nonempty pending_routes.
pub fn restore_stale(state_dir: &std::path::Path) -> Result<Option<String>, ErrorBody>;
```

`xt-helperproto` reuses `xt-ipc` framing. Its frozen P2 command set is `Status`, `TunUp`, `TakeTunFd`, `CommitRoutes`, `TunDown`, `RestoreStale`, and `DiscoverPhysical`. Added on October 1, 2026, `DiscoverPhysical` reads the default route's physical interface before the daemon generates its xray configuration. This raised `HELPER_PROTOCOL_VERSION` from 1 to 2. The protocol accepts no arbitrary commands, paths, or file writes. A data-plane executable must reside in an allowlisted directory.

The daemon exposes one switch, `Capability::TunMode`. This plan requires completed S3 implementation and hardware acceptance before advertising it.

## 6. Verification times and coverage

| Method | What it checks | Cost |
| --- | --- | --- |
| Local `cargo check --target aarch64-apple-darwin` | Type, borrow, and API errors, including macOS-only code | 1m44s cold, seconds incrementally |
| Local `cargo check --target x86_64-apple-darwin` | Same checks for the other architecture | Same |
| macOS CI (`macos-14`) | Native compilation, unit tests, end-to-end with real xray, universal binary, CLI smoke | About 8–12 minutes per run |
| User's Mac | Actual TUN takeover, helper installation/uninstallation and rollback, Gatekeeper | Requires the user’s Mac |
