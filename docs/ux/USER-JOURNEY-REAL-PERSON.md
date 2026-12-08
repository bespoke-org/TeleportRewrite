# Can a Mac user connect after downloading the app?

> Author: project lead, with an independent walkthrough in §5. The initial review covers the released **xraytun-next v1.2.0** (tag `xraytun-next-v1.2.0`).
>
> The user knows WeChat, can copy and paste, and recognizes proxy providers and subscriptions. They have no reason to know what a daemon, helper, socket or TUN interface is. They want to reach blocked sites. Their path is simple: import nodes, select one and click Start.

## 0. What I missed before release

**A new user could not connect with v1.2.0.** Two and a half of the three steps were blocked. There was nowhere to import a node, little to select, and no way to install the privileged helper required to start TUN.

I released v1.2.0 after checking the advertised TUN capability, protocol fields, tests and CI. I missed the questions a user would ask: “Where do I paste my subscription link?” and “What happens when I click Start?” This mistake belongs in both this record and the release notes.

An independent agent worked from the source and screenshots in a fresh context and reached the same conclusion. It found two more blockers: the helper would refuse privileged requests (dead end 5), and the daemon never received the path to the bundled `xray` (dead end 6). It also pointed out that fixing import alone would still leave users unable to connect. I checked all three findings against the source.

## 1. A first-time user's walkthrough

> This is the **October 1, 2026 snapshot of v1.2.0**. UI text is translated into English. Sections 4 and 7 track the subsequent fixes.
>
> **October 16 update to step 1:** v1.2.1 dropped the `xattr` instructions from the release notes. The independent reviewer identified this as a regression. v1.2.2 restored them and put the same instructions in the DMG, copying `docs/install/FIRST-LAUNCH.txt` to a text file named “Read this before opening for the first time.” A user blocked by Gatekeeper cannot read help inside the app.

| Step | User action | What appears on screen | Result | Evidence |
| --- | --- | --- | --- | --- |
| 1 | Download the DMG, drag the app into `/Applications`, then double-click it. | Gatekeeper blocks the unnotarized app. The release notes direct the user to run `xattr -dr com.apple.quarantine`. | ⚠️ Requires user intervention | `docs/release-notes/v1.2.0.md` discloses the limitation. S5 in `docs/design/MACOS-APP-PLAN.md` was incomplete. |
| 2 | Open the app and look at the dashboard. | The top bar says “Disconnected.” The main button says **“Add subscription”**, with “The node catalog is empty. Add a subscription before starting.” Traffic shows “Not sampled.” | ✅ The prompt points to the expected next step. | `apps/ui/src/components/startButton.ts` (`nodeCount === 0`) and `apps/ui/src/pages/Dashboard.tsx` |
| 3 | Click “Add subscription.” | The Subscriptions section in Settings shows “No subscriptions” and “The subscription list comes from the daemon's records.” There is no input field, button or plus sign. | ⛔ Dead end | `Settings.tsx:16-17,33-34,167-171` gates Add and Refresh on `capability = subscription_fetch`. The daemon never advertises it in this version (`crates/xt-daemon/src/lib.rs:323-328`). |
| 4 | Try the Nodes page instead. | “No nodes” and “The node catalog is empty. This page does not populate example nodes or offer actions it cannot perform.” There is no import control here either. | ⛔ Dead end | The empty state in `apps/ui/src/pages/Nodes.tsx` offers only probing, switching and selection. |
| 5 | Suppose a developer has already supplied a subscription file. Select a node and click Start. | The daemon accepts `Connect{tun}` and tries the privileged helper socket. It reports **`Failed to connect to helper socket /var/run/xraytun-helper.sock: No such file or directory (os error 2)`**. The dashboard shows “Last run failed” and `helper_unavailable`. | ⛔ Dead end | `Dashboard.tsx` always sends `tun`. Follow `crates/xt-daemon/src/flow.rs::connect_tun_flow` to `crates/xt-daemon/src/helper.rs:87-93`. |
| 6 | Try to install the missing helper. | There is no Install, Authorize or Reinstall Helper action. The repository contains no launchd plist or installer implementation. | ⛔ Dead end | Searching for `launchd`, `plist` and `SMAppService` found the planned S2 in `docs/design/MACOS-APP-PLAN.md`. Its hardware acceptance column was marked ❌. |

In v0.9.2, the subscription page had an optional name field, a URL field with `https://example.com/api/v1/client/subscribe?token=…` as its example, and an **Add and fetch** button (`../xray-tun/apps/ui/src/pages/Subscriptions.tsx:56-81`). The Nodes page offered “Add manually” and Settings offered “Reinstall helper” (`../xray-tun/apps/ui/src/App.tsx:207`). Losing these entry points broke the path to a working connection.

## 2. Where the user gets stuck

### Dead end 1. No way to import nodes

“Where do I paste my subscription link?” The only messages are “No subscriptions” and “The subscription list comes from the daemon's records.”

The daemon returns `Unsupported` for `AddSubscription` and `RefreshSubscription` (`crates/xt-daemon/src/lib.rs:753-758`). It does not advertise `SubscriptionFetch`, so the UI hides the controls gated by `subscription_fetch`. The only source of nodes is `--subscription-file`, which defaults to `<state-dir>/subscription.txt` (`crates/xt-daemon/src/main.rs:33-34`). A missing file silently yields an empty catalog (`lib.rs:576-586`). The UI explains neither the missing nodes nor where to put the file.

At minimum, let a user paste and fetch a subscription URL or import share links and raw subscription text.

### Dead end 2. Start always fails without an installed helper

“What is a helper socket?” The user sees `helper_unavailable` and “Failed to connect to helper socket /var/run/xraytun-helper.sock: No such file or directory.”

TUN needs `xt-helperd` running as root on `/var/run/xraytun-helper.sock`. The release workflow copies the executable into `.app/Contents/Resources` but includes no installation or startup code. S2 in `docs/design/MACOS-APP-PLAN.md` calls for a root daemon, a launchd plist, installation and removal with administrator authorization, and peer verification. That stage was missing.

The app needs to guide the user through installation and authorization, start the service through launchd and support uninstall or rollback.

### Dead end 3. The error gives the user no next step

“What is `helper_unavailable`? Where is the socket?” `ErrorBox` preserves the daemon's `code` and `message` as required, but offers no way to resolve the problem. The old version had actions for installing the helper, switching nodes and viewing logs (`nextSteps` and `failureActions` in `failure.ts`). In particular, a missing helper needs a visible installation action.

### Dead end 5. A manually started helper still rejects privileged requests

“I got it running. Why won't it do anything?” In `crates/xt-helperd/src/trust.rs:165`, the helper expects the installed daemon at `/Applications/XrayTun.app/Contents/MacOS/xt-daemon`. Its own comment says the path still needs checking against the S3/S4 packaged `.app`. The release actually installs it under `Contents/Resources/`: see `resources` in `apps/desktop/tauri.conf.json` and the signature checks on `Contents/Resources/*` in the release workflow.

The workflow sets `APPLE_TEAM_ID` for notarization (line 348) but does not supply the compile-time `XRAYTUN_TEAM_ID`. With no Team ID and a nonexistent installed path, `TrustPolicy::policy_for` selects `RefuseService` (`trust.rs:186-210`). Match the trusted path to the installed daemon and either pass the Team ID at release time or deliberately use cdhash pinning.

### Dead end 6. The daemon cannot find the bundled Xray

“Didn't Xray come with the app?” The bundle contains `Contents/Resources/xray`. The daemon checks `--xray`, then `XT_XRAY_BIN`, then the `xray` executable in `PATH` (`crates/xt-daemon/src/main.rs:80-85`). The desktop launcher passes only `--socket` and the optional `--state-dir` (`apps/desktop/src/daemon_launch.rs:117-118`). Its comment leaves Xray discovery to the daemon, but a GUI launch does not set the environment variable. Consequently, `validate_config` returns `datapath_unavailable`: “Xray binary does not exist or is not a file: xray” (`crates/xt-datapath/src/lib.rs:217-223`).

Once the helper works, this is the next startup failure. The app must pass its bundled executable via `--xray` or `XT_XRAY_BIN`.

## 3. Requirements from the user's perspective

### P0. Required to connect

1. **Paste a provider subscription URL and fetch it.** Most users only have a subscription link. Pasting it and clicking Fetch should populate the node list.
2. **Import nodes manually.** Users with a single `vless://`, `vmess://` or `ss://` share link, or with raw subscription text, need an import action. If a fetch fails, they can explicitly choose this path themselves.
3. **Install the privileged helper.** TUN is the only product mode, so the app cannot connect without the helper. Explain why it is needed, how it changes system networking and how to uninstall it.

### P1. Required for everyday use

4. Offer a next step after a failure, such as installing the helper, choosing a different node or viewing the logs.
5. Show when a subscription was fetched, how many nodes it supplied and the reason for its last failure. `SubscriptionView` already has the fields.
6. Let users distinguish measured latency, an unavailable node and a node they have never tested. Obtaining a `ProbeResult` currently requires a click.

### P2. Convenience

7. QR-code import. 8. Subscription groups and custom names. 9. Quick connect from the tray. 10. Update checks.

## 4. Minimum path for v1.2.1 and implementation costs

| Step | Work | Cost and dependencies |
| --- | --- | --- |
| A | Paste share links using the existing `xt-subs::parse_links`. Add an import section, a daemon request for raw text, persistence and a catalog refresh. | A small UI and daemon change with no new dependencies. The estimate was one day. |
| B | Implement `AddSubscription` and `RefreshSubscription` to fetch URLs. Advertise `SubscriptionFetch` so the UI exposes the controls. | The initial plan called for an HTTPS dependency because the workspace lacked a TLS/HTTP client. On October 16 we chose `/usr/bin/curl` with an argument array, as in v0.9.2, with no new dependencies. |
| C | Copy `xt-helperd` to a fixed location, install its launchd plist with user authorization, support removal and rollback, and guide the user through setup. | The largest change, S2 in `MACOS-APP-PLAN`. The design calls for a hardware test because installing launchd services in CI is unreliable. |

### Round 1 · October 1, 2026 · `4951a2e` and `ea45303` · CI passed

| Item | Status | Evidence |
| --- | --- | --- |
| A. Import | ✅ Implemented | The Nodes page accepts raw subscription text and share links when `capability = node_import`. `ImportNodes` detects four formats using `xt-subs`, merges and deduplicates by node ID, writes `<state-dir>/imported-nodes.json` atomically and reloads it on startup. Rust E2E §4.5 ran in Linux CI with real Xray: two subscription nodes plus one imported node gave three, with source `Manual` on the imported node. CI also passed the merge/deduplication and persistence round-trip unit tests. Seven UI acceptance assertions were added. Locally, `vitest` passed 79 tests, `tsc` reported zero errors, `vite build` succeeded and `guard.sh` passed. |
| D6. Bundled Xray | ✅ Fixed | `apps/desktop` added `resolve_xray()` and passes `--xray <bundle>/Resources/xray` to the daemon. The GUI process's PATH previously left a packaged install with `datapath_unavailable`. |
| D5. Helper trust | ✅ Path fixed | `INSTALLED_APP_BINARY` in `trust.rs` now points to `Contents/Resources/xt-daemon`, matching the `tauri.conf.json` resource layout and the release signature-check path. Team ID injection still requires Developer ID in S5. |
| C. Helper installation | ⛔ Pending | Without installation TUN still cannot connect. A real Mac is needed to verify it. |
| B. Subscription URL fetching | ⛔ Pending | An HTTP/TLS implementation had yet to be chosen. |
| D4. Next steps after failure | ⛔ Pending | Only “View logs” and “Reconnect” were available. |

### Round 2 · October 1, 2026 · `fce5b94` · CI run `38881300652` passed

| Item | Status | Evidence |
| --- | --- | --- |
| C. Helper installation | ✅ Implemented, hardware test pending | `apps/desktop/src/helper_install.rs` added a launchd plist and scripts for installation, removal and restart. Method B uses `/Library/PrivilegedHelperTools`, `/Library/LaunchDaemons` and one administrator authorization. Four commands expose the operations: `helper_status`, `install_helper`, `uninstall_helper` and `restart_helper`. The first Settings card, “Privileged helper (required for TUN),” explains why it is needed, its fixed command set and what uninstall removes. |
| D4. Next step after failure | ✅ One error covered | The dashboard offers “Install the privileged helper” for `code = helper_unavailable` and opens its Settings card. Other errors still offered only “View logs,” with no file path. The reviewer identified this on October 16 (see the `paths` finding in §7). |
| Desktop CI coverage | ✅ Added | The macos-app job now runs `cargo test -p xraytun-desktop --lib`. CI had never exercised the pure functions that produce the two scripts run as root. Five tests passed (`5 passed; 0 failed`): the plist's socket, RunAtLoad and KeepAlive settings, five installation requirements, the three uninstall targets, unexpanded placeholders and AppleScript escaping. |
| B. Subscription URL fetching | ⛔ Pending | No HTTPS/TLS client had yet been selected. |
| S6. Hardware acceptance | ⏳ User test needed | Only a real Mac could confirm the authorization prompt, `launchctl bootstrap` and whether the installed helper could take over networking. CI installation was unreliable. |

By round 2, the code supported import → select → Start, including an installation prompt for a missing helper. On a fresh machine Start would still encounter an uninstalled helper. Verifying actual connectivity required someone to install it on a Mac, approve the prompt, connect and uninstall. Adding an import control alone could only get the user as far as selection.

The independent review recommended this implementation order: **A → D6 → D5 → C → D4 → B**. A could populate the screen immediately and be checked locally. D6 and D5 were small changes to an argument, a path constant and a build setting, but leaving either unresolved would prevent connection after C. C needed a hardware test and could not be postponed indefinitely because of CI limitations. B served the most common use case but at the time was expected to require a new HTTPS dependency.

### Round 3 · October 16, 2026 · `be0beb6` · CI run `38885737929` passed

| Item | Status | Evidence |
| --- | --- | --- |
| B. Subscription URL fetching | ✅ Implemented with no new dependency | In `crates/xt-daemon/src/subs.rs`, `fetch_body` runs `/usr/bin/curl` by absolute path with an argument array and no shell. It follows redirects with `--location`, limits protocols with `--proto-redir =https,http`, requests compression with `--compressed`, uses `--max-time 20` and limits bodies to 5 MiB. `validate_url` requires `http(s)` and a hostname. `redact_url` and `redact_text` leave only `scheme://host/…` in logs and errors. Only the state file, `<state-dir>/subscriptions.json`, stores full URLs on disk, using mode 0600 and atomic temp-file rename. `lib.rs` added `add_subscription`, `refresh_subscription`, `record_subscription_error` and the advertised `Capability::SubscriptionFetch`. |
| Subscription failures | ✅ Reported to the user | A failed add returns the original error (`invalid_request` or `io`) and saves no empty record. A failed refresh returns the error immediately and records it in the subscription's `last_error` for later visits. `refresh_subscription("local")` returns `invalid_request`: the local subscription is reread via `--subscription-file` at startup. |
| Add and Refresh controls | ✅ Implemented | When the daemon advertises `subscription_fetch`, Settings shows an Add Subscription field and Refresh on each subscription. Without it, those controls stay hidden (`Settings.tsx:317` and `:376`). |
| Equivalent CLI actions | ✅ Implemented | `xt-cli add-subscription <url>` and `refresh-subscription <id>` now send requests to the daemon. Previously they exited 2 as unsupported. `import-nodes <text>` accepts `-` to read stdin. Omitting `--socket` is a usage error (exit 2). A failed connection is an I/O error (exit 1). |
| CI, the only Rust build environment for this round | ✅ Passed | Commit `be0beb6` on `xraytun-next-v1` triggered run `38885737929`. All four jobs passed: `workflow-lint`, `linux-core`, `macos-core` and `macos-app`. They included `cargo clippy -D warnings`, `cargo test --workspace` and three new subscription E2E tests on Linux and macOS. |
| Local checks | ✅ Passed | Four new assertions in `apps/ui/tests/acceptance/subscription.test.tsx` covered capability gating, passing the full URL unchanged, refreshing the correct ID, and keeping the input and error visible after failure. `npx vitest run` reported **92 passed, 1 skipped**, `npx tsc --noEmit` reported no errors and `bash scripts/guard.sh` passed. This machine did not permit Cargo, so Rust compilation and daemon E2E results came from CI. |

The walkthrough exposed three cases in which the screen showed a problem but gave no direction. All three changed in this round.

1. With nodes available but none selected, the disabled Start button only said “No node selected.” It now offers **Choose a node**, opens the Nodes page and tells the user to click “Set as current node” on a row.
2. Subscription errors used to appear at the top of Settings, several cards away from the subscription form at the bottom. They now appear once, with the same test ID, inside the subscription card.
3. When `subscription_fetch` is available, the import section on the Nodes page says, “Only have a subscription link? Enter the URL in Settings → Subscriptions.” The user can now find both raw-text import and URL fetching.

These runs establish subscription behavior in the code and local UI, with Rust results from CI. They do not establish that the authorization prompt, `utun` takeover, or helper installation and removal work on a user's Mac.

## 5. Independent first-time user review · October 1, 2026

An agent in a fresh context reviewed v1.2.0 from a new Mac user's perspective. It read the source and release workflow, screenshots and OCR in `../xraytun-next-real-machine/`, and v0.9.2 source. It did not install or run the app or change files.

* The reviewer also found no import control, no working Start path and no installation mechanism for the helper. It identified dead ends 5 and 6 and the risk of shipping an import fix while connection remained blocked (§§2 and 4).
* In v0.9.2, Subscriptions was a top-level destination with “Add and fetch” and an “Install helper” action was available. In the TUN-only product the helper became mandatory for the entire app, but the installer it depended on was missing.
* The only real screenshot showed **v1.1.3**, whose capability row lacked `tun_mode`. The reviewer inferred the v1.2.0 first screen from the source. The exact Gatekeeper prompt, actual trust-policy branch for the packaged helper and presence of `xray` in the GUI's PATH required a Mac.
* Given one change, the reviewer preferred import so the screen could show nodes. Helper installation was still the engineering dependency that determined whether they could connect.
* **October 16 update:** from v1.2.1 the daemon advertised `subscription_fetch`, the subscription section exposed Add and Refresh and the empty-state text changed. The v1.2.0 findings explain the original problems and should be read as a snapshot of that release.

## 6. Decisions requested at the time

1. Which should come first: A (manual import with no dependencies), B (fetching URLs, then expected to need a TLS choice), or C (helper installation, verifiable only on hardware)?
2. ~~For B, should we use `reqwest(rustls)`, `ureq(rustls)` or hyper+rustls?~~ **Decided October 16:** use the system's `/usr/bin/curl` with an absolute path and argument array. This matches v0.9.2 and adds no dependencies. The cost of losing connection reuse is small for a few subscription fetches per day.
3. Both notarization (S5) and helper installation need user participation on an actual Mac. Is local hardware verification sufficient for helper installation without a CI installer test?

## 7. Round 3 independent walkthrough and response · October 16, 2026

A new agent reviewed the source and release notes from the same first-time user's perspective. It could not run the app, did not run Cargo and changed no files. The ten findings below are code-based predictions, ordered by how likely each was to block the user.

| # | Finding | Response on October 16 |
| --- | --- | --- |
| 1 | Gatekeeper was the first likely blocker. The app had no guidance, and the v1.2.1 notes only asked users to check on their own Macs. The `xattr` command present in v1.2.0 and v1.1.5 had been dropped. | ✅ v1.2.2 restored three ways to open the app and added a workflow step to copy `docs/install/FIRST-LAUNCH.txt` into the DMG as “Read this before opening for the first time.” The README added macOS installation guidance. S5 notarization still requires an Apple Developer ID. |
| 2 | “Go install the privileged helper” opened Settings, where the user still had to find the button. If the desktop launcher could not read helper status, the entire card disappeared. | ⚠️ The helper card comes first in Settings and contains the Install button. This round added the uninstall details in item 6. Deep-link highlighting was deferred because it would require a protocol between the launcher and UI to identify the target card. |
| 3 | The most serious finding: switching nodes during a TUN connection silently took the proxy path (`tun_fd: None`), while the state machine kept `mode: Tun`. | ✅ In `crates/xt-daemon/src/flow.rs`, the pure function `switch_needs_tun_flow` selects the TUN path. Stop the old core and call `helper.tun_down` to restore routes and DNS, exactly as on Stop, then start the new TUN connection. The UI shows disconnection followed by connection. On review I found that the old flow actually stayed in `Connecting{CommittingRoutes, mode: Tun}`: the proxy path never emits `RoutesCommitted` and could never reach `Connected{Tun}`. The UI showed “Committing routes” while SOCKS ran, and the old utun or default route could still drop traffic. A unit test covers `switch_needs_tun_flow`. |
| 4 | Only the Nodes page told users what to do with a subscription URL. The dashboard button mentioned raw text and share links. | ⚠️ The Nodes import section now points to Settings → Subscriptions. The dashboard copy stayed as it was: v12 had already removed duplicate instructions about the same action on one screen (task-72 in `components/notices.ts`). |
| 5 | Failure offered “View logs” without a path. The button in the transport error could not relaunch the daemon. | ✅ The Tauri command `daemon_launch_report` exposes the desktop launcher's `LaunchReport` (`apps/desktop/src/daemon_launch.rs`). When startup fails, the UI shows “The launcher could not start the daemon: <reason>” and the log path. `components/DaemonLogHint.tsx` also displays the path below every dashboard failure. Error-specific actions such as reinstalling the helper or switching nodes still need hardware evidence. |
| 6 | Uninstall copy listed only two removed items. The script also removes the socket and leaves the state directory behind. | ✅ `Settings.tsx` now lists the launchd configuration, helper executable and `/var/run/xraytun-helper.sock`. It explains that `/Library/Application Support/XrayTun` remains for route/DNS snapshots. An acceptance test checks the text against the script. |
| 7 | If the daemon failed to start, the UI only said it could not connect. “Reconnect” repeated the same connection attempt. | ✅ The launch report in item 5 explains the failure. Reconnect remains an explicit user request. The desktop launcher starts the daemon at app startup. Explaining in the UI that Reconnect does not relaunch it would require another piece of launcher state, deferred in this round. |
| 8 | A 404, an offline network and a timeout all showed raw curl errors. It was hard to tell whether to check the network or the URL. | ✅ curl now uses `--fail`, so 4xx and 5xx responses produce HTTP errors and their bodies never reach the subscription parser. For curl exits 6, 7 or 28, the UI suggests checking the network and then the address, explicitly labels that hint as an inference, and shows only the redacted `scheme://host/…`. A unit test ensures exit 22 is never labeled a network problem. |
| 9 | “Test latency” returned a list of TTFB failures offline because the default target needs internet access. | ⏸ Measuring TTFB requires a reachable destination. `PROBE_URL` can point elsewhere. v1.2.2 lists this behavior under known limitations. |
| 10 | The reviewer checked every button and found no nonfunctional controls. Two behaviors needed explanation: tray Quit leaves the daemon running, and the default probe needs network access. | ✅ Section 4 of the v1.2.2 release notes explains that quitting the tray closes the UI while the tunnel keeps running. |

This review did not install the app, authorize the helper or take over networking. The exact Gatekeeper wording, what happens if a user cancels administrator authorization, and whether utun starts still require hardware. The team fixed items 1, 3, 5, 6 and 8 in code or documentation. Deep-link highlighting (2), per-error actions (5) and more precise reconnect behavior (7) remain open. v1.2.2 shipped as `xraytun-next-v1.2.2`. A user still needed to test actual connectivity on their Mac.

## 8. Round 5. TUN is the only product connection mode · October 16, 2026

The user's direction was “Drop the socket proxy and use only TUN.” This round aligned the existing entry points. The previous round's node-switch bug had shown the cost of the UI saying TUN while the process actually ran SOCKS.

| Where | Before | After |
| --- | --- | --- |
| Settings card | “Proxy entry” heading and “SOCKS listen address” field | “Local API” and “Local API listen address.” The card explains that the product uses TUN and the daemon does not expose a SOCKS listener for a product connection. |
| Settings capability row | The daemon's list, including `proxy_mode` and `tun_mode`, could make a TUN-only product look inconsistent. | Keep the wire values intact. Explain beside the row that `proxy_mode` supports CI end-to-end verification and TUN is the product's only connection mode. |
| Headless `xt-cli connect` | Always sent `proxy`, although the UI only used TUN. | Always sends `tun` and reports a missing helper just as the app does. |

The daemon keeps its internal SOCKS datapath. The CI end-to-end test runs real Xray, retrieves bytes with SOCKS5 and asserts that data crossed the connection. CI cannot install the root helper needed for TUN. The contract also requires unadvertised capabilities to return `Unsupported`. Removing the internal route would have removed this test evidence. The user chose TUN-only product connections with SOCKS retained for CI. Comments in `xt-contract` and `xt-daemon/flow.rs` document that distinction.

“Test latency” uses local SOCKS for a separate purpose. It launches temporary Xray instances and measures TTFB through one loopback SOCKS port per node (`xt-xrayconf::generate_probe`, `listen: 127.0.0.1`). These ports exist only during a probe and are not exposed as a connection option. Removing them would require another way to measure TTFB.

Four checks in `apps/ui/tests/acceptance/tun-only.test.tsx` cover the removal of “Proxy entry” and “SOCKS listen address,” the field's actual purpose, preservation and explanation of the wire capability list, and continued use of the field. An `xt-cli` unit test checks `CONNECT_MODE == RunMode::Tun`. This round supplied no hardware evidence for helper authorization, utun, routes or DNS.

## 9. First report from a Mac. Start in v1.2.3 · October 16, 2026

The user's screenshot showed the same error in the dashboard's “Last run failed” section and in ErrorBox. The Chinese introduction is translated here.

```text
config_invalid
Xray rejected the configuration: Xray 26.3.27 (Xray, Penetrates Everything.) d2758a0 (go1.26.1 darwin/arm64)
… [Info] infra/conf/serial: Reading config: &{Name=/Users/…/.local/share/xraytun/xray.json Format=json}
Failed to start: main: failed to create server > interface name must be utunN,
where N is a number, e.g. utun9, utun11 and so on
```

The failure came from running the preflight without the resources needed to create a TUN interface on macOS. Investigation found two issues, both fixed in v1.2.4.

| # | Cause | Evidence | Fix |
| --- | --- | --- | --- |
| 1 | `xray run -test` creates the TUN inbound while testing. Creating utun on macOS requires root or `XRAY_TUN_FD`. The descriptor becomes available only after the helper's `TunUp`. Preflight tried to create an unnamed interface, received `interface name must be utunN` and reported invalid configuration. | In Xray's `main/run.go`, `server, err := startXray()` precedes `if *test`. In `proxy/tun/tun_darwin.go`, `NewTun` checks `XRAY_TUN_FD`, otherwise calls `open(options.Name)`, and `open` validates with `Sscanf(name,"utun%d")`. Our `flow.rs` called `validate_config` before obtaining the descriptor from the helper. | Skip `run -test` in TUN mode and let Xray report configuration errors when it actually starts. |
| 2 | The daemon sets `FD_CLOEXEC` on the descriptor it receives. That normally prevents accidental inheritance, but the core must inherit this particular descriptor across exec. | See `set_cloexec` in `crates/xt-daemon/src/helper.rs`. The previous repository's `docs/02-tun-and-privileges.md` explicitly required the supervisor to clear the flag before spawning Xray. | `xt-datapath` clears `FD_CLOEXEC` before spawn and reports failure if clearing it fails. After spawn, close the parent's descriptor. The core owns its own copy, and retaining the parent's copy would leak one descriptor per connection. |

The screenshot also narrowed the failure. From the order in `connect_tun_flow`, reaching preflight implies that importing and selecting a node, clicking Start, launching the daemon, connecting to the privileged root helper and discovering the physical uplink with `DiscoverPhysical` had succeeded. This is an **inference from code order**. I did not have the user's logs. The screenshot did show the v1.2.2 log hint, `/Users/xbtg-/Library/Logs/XrayTun/xt-daemon.log`.

The screenshot did not establish that Xray received the utun interface, routes and DNS took effect, the core became ready or traffic passed. Those checks needed another run on a Mac. A preflight can catch configuration errors before spawn only when it can reproduce the required conditions. If the descriptor, device or privileges arrive later, let the executing component report the error.

## 10. Second report from a Mac. Start in v1.2.4 · October 18, 2026

The screenshot showed two log entries, with the second in red. The messages are translated here.

```text
2026-10-18 02:19:57 INFO xt-daemon Connecting to node … (tun)
2026-10-18 02:19:57 ERROR xt-daemon Peer is not an installed XrayTun component (cdhash pinning, uid=501 pid=61700):
permission_denied: SecCodeCopyGuestWithAttributes failed (OSStatus -67049)
```

After the v1.2.4 preflight fix, the next failure occurred in the helper's verification of the daemon. OSStatus `-67049` means `errSecCSBadObjectFormat`. Looking up the peer's SecCode with the audit token failed before the cdhash comparison. The three changes below shipped in v1.2.5.

| # | Cause | Evidence and fix |
| --- | --- | --- |
| 1 | The helper used only `SecCodeCopyGuestWithAttributes`. The previous test asserted only `Unauthorized`, without checking which part failed or covering a successful lookup. | First try `SecCodeCreateWithAuditToken`, the entry point used by securityd. If it fails, try the earlier lookup and then the PID compatibility path. Retain the actual OSStatus from every attempt. |
| 2 | Even after obtaining SecCode, the old comparison used only `kSecCodeInfoUnique`. A universal binary on disk and its running process can select different architecture slices. | Read each architecture's cdhash via `kSecCodeInfoCdHashes` and require an intersection of the sets. A macOS CI test connects through a real socket using an ad-hoc-signed copy of a test binary and asserts successful authorization. |
| 3 | The helper runs as a separate launchd service. Upgrading the app did not replace the installed helper, and the UI gave no indication that the versions differed. | `HelperStatus.update_available` compares the installed and bundled binaries byte for byte. Settings offers “Update helper,” covered by acceptance tests. |

The screenshot establishes that the daemon attempted a TUN connection and reached the helper. The v1.2.4 preflight fix let the connection advance to identity verification. This round addressed that check. There was still no hardware confirmation of utun use, route and DNS changes, core readiness or real traffic to a blocked destination.
