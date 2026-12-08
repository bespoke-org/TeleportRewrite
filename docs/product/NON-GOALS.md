# Excluded features and what users give up

> Owner: product. See `SCOPE.md` for the features included and `ACCEPTANCE.md` for their acceptance criteria.
> Each exclusion must document the cost to users, including capabilities they have used or will miss.
> The evidence labels follow `SCOPE.md §1`: `[Evidence]` is independently verifiable, `[Decision]` records a user or lead decision, `[Inference]` draws a conclusion from evidence, and `[Assumption: unverified]` marks a claim without supporting evidence.

## 0. How to read this document

Each exclusion explains the reasoning, the cost to users and the conditions for reconsideration. Section 2 lists legacy code and designs that analysis found unused or too complex for their benefit. Section 3 describes what users give up. Sections 4–6 cover unsupported claims, requirements for reintroducing features, and recorded decisions and open questions.

## 1. Original exclusions

### 1.1 macOS TUN

> **2026-10-01 update (T2).** The user's T2 decision enabled the TUN path. The daemon removed the early `unsupported` return for non-proxy modes, advertises `Capability::TunMode`, and ships the helper as `xt-helperd`. Verification on a physical Mac is still required. Until S6 covers helper installation and rollback, utun, routes and DNS, the release cannot claim working TUN support.

* **Why it was excluded.** TUN requires `RunMode::Tun`, a privileged helper and control of routes and DNS. Frozen contract I5 originally excluded the helper and prohibited claiming working TUN, which §8 explicitly excluded. Only the user had the hardware to test this: the development machine did not run macOS. `HANDOFF.md §4` also records that the machine had no cargo/gcc/docker, and §2.2 states there was no evidence for TUN and switching on hardware.
* **Open legacy incidents.** `xray-tun/docs/incidents/OPEN-FINDINGS.md` records F-1, where loopback `127/8` routed into the tunnel (`route -n get 127.0.0.2 → utun6`) until the user rebooted. In F-4, the old node's bypass `/32` route remained after switching nodes. Starting the rewrite with TUN would replicate risks still open in a shipping release.
* **User impact.** With only a local SOCKS listener, users must configure every app individually. This costs little for browser-only use but removes system-wide routing for users who depend on it. It was the largest feature excluded from the original scope.
* **When to revisit.** With a physical Mac, the helper and reproducible evidence for interface creation, routing, DNS and rollback after a crash.

### 1.2 Privileged helper

> **2026-10-01 update (T2).** Enabling TUN gave the helper a consumer. The release bundle contains `xt-helperd`. S6 still requires on-device verification of helper installation, rollback and network takeover. The rollback requirement below needs a real test.

* **Why it was excluded.** A helper modifies system network state. That requires session snapshots, rollback at startup and recovery after crashes. The legacy audit calls this essential complexity because the network must recover even after a crash, power loss or `kill -9` (`IA-AND-OVERBUILD.md §4.2`). Without TUN, the helper had no consumer.
* **User impact.** Omitting the helper excludes system-wide routing (§1.1) and automatic restoration of the network after a crash. It also removes the risk of the helper breaking the network, since the app makes no system-wide changes.
* **When to revisit.** Alongside TUN, with an actual rollback test. Design documentation alone cannot establish recovery.

### 1.3 Audit uploads

* **Why excluded.** Frozen contract §8 excludes uploads. v0.9.1 implemented them with a live Cloudflare Worker and R2 receiver (`docs/design/AUDIT-SYNC.md`, `docs/verification/AUDIT-SYNC-VERIFY.md`). Uploads were disabled by default and required a token (`HANDOFF.md §1.1`). Porting the end-to-end encrypted client, timer, token and server would add dependencies and verification work outside the proxy's critical path.
* **User impact.** Users cannot automatically send encrypted incident reports to developers. They have to describe the problem and share logs manually. The legacy default suggests uploads were optional, but developers have less information when investigating failures.
* **When to revisit.** When a user asks for a support channel and the privacy model (end-to-end encryption, revocation, default off) has been reverified.

### 1.4 Geographic and topology views

* **Why excluded.** Frozen contract §8 excludes them. The proxy implementation lacks the sources the old version used: access logs for recent connections, runtime configuration and rule chains for routing decisions, and public IP lookups for location (`xray-tun/docs/release-notes/v0.9.1.md §1`). Its 1890 px topology page spanned 2.97 screens. The decorative flow map occupied 99% of the first screen, with the three blocks of measured data at 1.2, 1.5 and 2.3 screens (`xray-tun/docs/product/PRD.md §2`, `IA-AND-OVERBUILD.md §2.2`).
* **User impact.** Users lose the flow map and globe. The zoom request recorded in PRD §3.3 decision C shows that the feature was used.
* **When to revisit.** After the proxy path passes on-device verification and all three data sources exist. Place the measured data ahead of decorative elements.

### 1.5 Automatic reconnect, fallback and retry

* **Why excluded.** I2 prohibits fallback. The closed `ErrorCode` enum has no `Retry`, `Fallback` or `Degraded` variants (`crates/xt-contract/src/error.rs:8-9`, `:10-33`). `guard.sh` scans for `fallback`, `retry` and `backoff` identifiers. The user said, “Automatic reconnect and the watchdog weren't much use. They don't fix network problems. I connect manually every time.” The v0.9.2 notes give three reasons: a failed probe does not establish that connecting will fail, automatic actions lack the user's consent, and waiting for the decision delays the user's operation. Removing the mechanisms cut a net 5455 lines (`xray-tun/docs/release-notes/v0.9.2.md §1`).
* **User impact.** Moving from a café network to home, waking the laptop or encountering a temporary node failure can require a manual reconnect or node switch. The user keeps control over the exit node at the cost of another click each time the connection drops.
* **When to revisit.** Never by default. A future change requires adding a reviewed `ErrorCode` variant first (`error.rs:8-9`). It must preserve the user's choice of exit node.

### 1.6 Accounts beyond subscriptions

* **Why excluded.** The contract has no account, user or device identity type. `model.rs` uses local identifiers such as `NodeId`, `SubscriptionId` and `DaemonHello.pid`. Demand for multi-device sync is an `[Assumption: unverified]`.
* **User impact.** There is no login, cross-device sync or account-based recovery after losing a device. Users must set up subscriptions and settings on each machine.
* **When to revisit.** When a user explicitly needs multiple devices.

### 1.7 Remote subscription fetching over HTTP(S)

> **2026-10-16 update.** The daemon advertises `Capability::SubscriptionFetch` in `hello()` (`crates/xt-daemon/src/lib.rs:343-355`, specifically `:354`). `fetch_body` calls `/usr/bin/curl` by absolute path with a separate argument list and adds no dependencies (`crates/xt-daemon/src/subs.rs:196`). The production handlers for `AddSubscription` and `RefreshSubscription` (`crates/xt-contract/src/protocol.rs:44/45`, `lib.rs:408` / `:457`) now perform the fetch. E2E tests exist at `crates/xt-daemon/tests/e2e_real_xray.rs:734` / `:834`. The local environment could not compile them and CI had not run. The September decision below records the original scope.

* **Why it was excluded.** On 2026-09-29 the lead judged remote fetching outside the critical path and declined to add a TLS client and its verification burden (team-message-5f45ef69). `xt-subs` parsed the local `--subscription-file`, defaulting to `$state_dir/subscription.txt`.
* **What was included.** The lead separated the capabilities on 2026-09-29. The daemon advertised `Capability::Subscriptions` for local parsing and withheld `Capability::SubscriptionFetch`. The read-only UI listed `id`, `url`, `node_count`, `fetched_at_ms` and `last_error`. It showed no Add Subscription or Refresh control. The daemon returned `Unsupported` for `AddSubscription` / `RefreshSubscription` (`error.rs:33/52/105-106`, frozen contract §3.1). **2026-10-16 update:** It now advertises `SubscriptionFetch` (`lib.rs:354`) and handles both requests (`lib.rs:408` / `:457`). The only remaining production use of `Unsupported` is in `crates/xt-macosnet/src/stub.rs`. The UI gates both controls on `subscription_fetch` (`apps/ui/src/pages/Settings.tsx:174` / `:358` / `:399`). CI status was unverified.
* **User impact.** Originally users saved subscription text to `$state_dir/subscription.txt` themselves. The app could not discover provider changes from a URL. **2026-10-16 update:** Users can now paste a URL and refresh manually (`lib.rs:408` / `:457`). There is still no polling or scheduled refresh (I1), so detecting provider changes requires a click.
* **When to revisit.** The original criteria required a stable proxy path and the ability to support a TLS client, including certificates, timeouts and error classification. **2026-10-16 update:** The implementation met that requirement with the system `/usr/bin/curl` (`subs.rs:39`, `CURL_BIN`; `:196`, `fetch_body`). It introduced no HTTP/TLS client library, and `xt-subs` remains a parser.

### 1.8 Conditional latency probing

* **Decision (lead, 2026-09-29).** Only show the probe control when the daemon advertises `Capability::Probe` in `DaemonHello.capabilities`. Until implemented, the control is absent, including disabled and “coming soon” variants.
* **Reason.** Frozen contract §7 prohibits controls without an implementation. I3 requires every capability shown to users to be real. The same standard applies to feature claims in product documentation.
* **User impact.** Without probing, people switching nodes (T3) cannot compare latency beforehand. They have to connect to find out how a node performs.

## 2. Legacy code and features excluded from the rewrite

The legacy optimization reviews identified the following unused code, costly designs and unsupported measurements. The sources are `xray-tun/docs/optimization/IA-AND-OVERBUILD.md` (IA), `COMPLEXITY-AND-PERF.md` (CP), `xray-tun/docs/product/0.9-PLAN.md` and `xray-tun/docs/release-notes/v0.9.2.md`. An exclusion carries no commitment to implement the feature later.

| # | Legacy item | Evidence | Decision | Reason |
| --- | --- | --- | --- | --- |
| O1 | `probe_helper` command, registration and frontend wrapper | IA §1.1 C1 `[E1]`: `grep -rn "probeHelper" apps/ui/src` finds only the definition. There are 0 frontend call sites. | Omit | The UI reads helper status from its snapshot. |
| O2 | `nearestLength()` | IA §1.1 C2 `[E1]`: only the definition exists, without tests. | Omit | The function has no consumer. |
| O3 | `.stat` / `.stat__label` / `.stat__value` / `.stat__sub` | IA §1.1 C3 `[E1]`: `grep -rn "stat__" apps/ui/src` finds only `styles.css`. | Omit | These unused styles date to the 0.8.0 dashboard redesign and were never rendered. |
| O4 | 189 duplicate lines at the end of `styles.css` | IA §1.1 C6 `[E1]`: a `diff` of two 230-line sections found 189 identical lines. | Omit | Identical selectors have the same specificity, so the latter copy overrides the former without changing the result. |
| O5 | 3 unreferenced screenshots | IA §1.1 C5 `[E1]`: searching the repository for their filenames found 0 references. | Omit | They document history and have no bearing on product capabilities. |
| O6 | `restore_system_proxy_on_exit` | IA §1.2 C7 `[E1][E3]`: the UI had a checkbox, but the Rust field had only a declaration and default, with 0 logic references. The repository had no `networksetup -setwebproxy` call. `0.9-PLAN.md §2` decision 1 hid the switch. | Omit both field and switch | A control needs an implementation before it can be shown. |
| O7 | `auto_reconnect` and its toggle | IA §1.2 C8 / §5: the logic ran by default but had 0 UI references. v0.9.2 §1 removed `AppSettings.auto_reconnect` and `was_connected`. | Omit | The user rejected hidden automatic actions (§1.5). |
| O8 | Watchdog, network monitor, startup reconnection, `RecoveryState`, `MonitorGuard`, `slept_for` | v0.9.2 lists the deleted functions and constants. `HANDOFF.md §1.3` records about 55 deleted tests. | Omit | The 10 s probe, rebuild after 2 consecutive failures and PID deduplication existed to automate recovery (§1.5). |
| O9 | `switch_plan`, `SwitchEnd::FellBackUp` and the fallback exit path | `HANDOFF.md §1.2`, v0.9.2 §2 | Omit | Falling back to the previous working node obscures which exit the user is using (I2). |
| O10 | Direct TCP check, including retries, before taking over the default route | v0.9.2 §2: TCP reachability does not establish proxy availability, and all waiting happened after the user clicked Switch. | Omit | The check blocked the action without establishing its success. |
| O11 | Topology overhaul (deduplicate return paths, change line styles, vehicle direction and legend segments) | PRD §4 P2-1 required the changes to ship together because individual changes made the display worse. | Omit | The topology view is outside scope (§1.4). |
| O12 | Canvas globe, fixed-step animation and `getPointAtLength` sampling | PRD §4 excludes it. CP §3 item 2 keeps the existing sampling method. | Omit | Outside scope under §1.4. CP measured 3.6% of one CPU core, too little to justify the risk of rewriting it for simplicity. |
| O13 | Development preview bridge and mock runtime data (`installPreviewBridge`, `installTopologyProbe`) | CP §1 item 5: 260 / 206 lines and 35/39 branches, active only with `?preview=1`. Frozen contract §7 prohibits runtime mocks. | Omit. Tests may use labeled fixtures built from contract types. | The preview bridge masked a real timing problem (`0.9-USER-TEST.md §5.1`). |
| O14 | Visual rule editor | PRD §4 and `07-roadmap §R6` specify “use JSON first.” An editor that misrepresents precedence introduces errors. | Omit | The rule system itself is out of scope. |
| O15 | Per-connection bytes, duration and active connection counts | PRD §4: upstream `StatsService` exposes aggregate counters. Logs record `accepted` but no end event. Disappearing from a list cannot establish closure. | Omit from the UI entirely | `StatsView` only has uplink/downlink/sampled_at. Do not create contract fields for measurements the source cannot supply. |
| O16 | Weight individual branches by outbound bytes | PRD §4: assigning an outbound total to a specific inbound-to-outbound edge implies an attribution the data cannot support. | Omit | Violates I3 even when the total is accurate. |
| O17 | Search all historical connections for a domain | PRD §7.2: the ring buffer holds 1000 entries. A replay reported `dropped=7455`. | Omit | A partial search would look complete. Persistent history, with its storage and privacy implications, is a prerequisite. |
| O18 | Light theme, internationalization and traffic graphs | PRD §4 and `docs/05 §9` list these as unimplemented. They address none of J1–J4. | Omit | They consume development time without addressing a reported issue. |
| O19 | Microservices and services split across TCP | Frozen contract §1 found no need for independent scaling or deployment. TCP adds port conflicts, latency and packaging work. | Omit | The single UI ↔ daemon process boundary isolates the tunnel from UI crashes, enables testing without a WebView, gives the CLI and UI the same contract, and identifies which component failed. |

### 2.1 Correctness constraints to retain

The legacy audit identified ten items in CP §3 and seven in IA §4 whose complexity served correctness. The following constraints carry into the contract and state machine:

* Prevent a traffic black hole between default-route takeover and data-path readiness. Frozen contract §4 allows `stage == Connected` only when the data path can accept connections (in proxy mode, the SOCKS listener).
* Preserve a failure instead of reporting success after it. I3 requires that a subsequent success must not overwrite `last_error`.
* Restore system networking after quit or crash. The original scope made no network changes. Adding a helper requires recovery such as `restore_stale` (IA §4.2, CP §3 item 9). **2026-10-01 update (T2):** The release now includes a helper and enables the TUN path. S6 must verify restoration on a physical Mac. There was no on-device evidence for `restore_stale`.
* UX/design owns the old five-state color scheme, including the rule reserving green for “on.” New interfaces must convey state through more than color alone.

## 3. Cost to users

| # | Capability given up | Effect on users | Alternative | Impact |
| --- | --- | --- | --- | --- |
| R1 | System-wide proxying with TUN | Opening the app does not route every app through the selected node. | Configure SOCKS per app or independently arrange system-wide forwarding, outside the product's commitments. | **High.** System-wide routing is a primary use of a proxy client. |
| R2 | Restoring network state after a crash using a helper snapshot | Users lose automatic network recovery after a crash or power loss. | None. The original scope made no system-wide network changes. | Medium. The original exclusion of TUN and the helper limited the immediate impact. |
| R3 | Automatic audit upload | Reporting an incident requires a written description and pasted logs. | Export or copy logs manually if a log page ships. | Medium. Troubleshooting takes longer. |
| R4 | Flow map and globe | Users lose a view of traffic destinations that they demonstrably used (PRD §3.3, decision C). | None. | Medium. A visible feature disappears. |
| R5 | Latency probing if it does not ship | Users must connect before comparing nodes. | None. If the capability is unadvertised, the UI omits probing. | Medium. Directly affects T3. |
| R6 | Automatic reconnection and recovery | Users must reconnect after a network change, laptop wake or node instability. | Click Connect or choose another node. | **High.** Each outage requires action, a cost the user explicitly accepted. |
| R7 | Node fallback on failure | Users must find a working node themselves. | Select one from the list, if nodes are available. | Medium. The exit stays under the user's control. |
| R8 | Automatic subscription URL updates | Initially users could not add a URL and the app did not discover route changes. **2026-10-16 update:** Users can now add a URL and refresh manually (`lib.rs:408` / `:457`). There is no scheduled refresh. | Save the subscription to `$state_dir/subscription.txt`, or, since October 16, paste a URL and click Refresh. | **High.** The original exclusion affected daily use. Manual fetching restores part of the functionality. |
| R9 | Cross-device sync through an account | Changing machines or reinstalling requires setting up subscriptions and preferences again. | Local files can be copied manually. | Low to medium, depending on device count (`[Assumption: unverified]`). |
| R10 | All legacy capabilities have to be rebuilt | The rewrite starts over on TUN, helper, audit, location, split routing, topology, log and subscription pages, launch at startup, auto-update, tray and more. Users see fewer features than in the old app. | Restore features over subsequent releases. | **High.** This is an inherent cost of the rewrite. |
| R11 | Light theme, internationalization and traffic graphs | Some visual and language preferences go unmet. | None. | Low. These did not address the problems users reported (PRD §4). |

This release delivers a working proxy path with traceable UI data but fewer features overall (R10). R1, R6 and R8 affect daily use. **2026-10-16 update:** R8 is partially addressed by URL entry and manual refresh (`crates/xt-daemon/src/lib.rs:408` / `:457`). Scheduled refresh is absent. R1 and R6 still apply. The lead must communicate those limits externally. The version number v1.0.0 does not establish feature completeness.

## 4. Claims that require evidence from this repository

Documentation, UI and commit messages must describe features on the basis of implementation and evidence in this repository.

| Claim | What the evidence supports | Evidence |
| --- | --- | --- |
| “TUN works” or “TUN is supported” | **2026-10-01 update (T2):** The path exists and the daemon advertises `Capability::TunMode`. S6 has yet to verify helper installation and rollback, utun, routes or DNS on hardware. | Frozen contract I5 / §8 and §3.1, capability comments in `crates/xt-daemon/src/lib.rs` |
| “Automatic reconnection and recovery are implemented” | v0.9.2 removed them at the user's request. | `release-notes/v0.9.2.md §1`, `HANDOFF.md §1.3` |
| “Audit sync is available” | v0.9.1 had an implementation disabled by default. The rewrite has none. | `release-notes/v0.9.1.md §3`, current `crates/` tree |
| “Location or geographic visualization is available” | v0.9.1 had it. The rewrite has no implementation. | `release-notes/v0.9.1.md §1` |
| “`restore_system_proxy_on_exit` works” | The old switch never had an implementation. Decision 1 in `0.9-PLAN.md §2` hid it. | IA §1.2 C7 |
| “A visual rule editor is coming” | The legacy roadmap considered it in phase 4. PRD §4 excluded it. | PRD §4, `07-roadmap §R6` |
| “Per-connection bytes, duration or active connection counts are available” | `StatsService` has no per-connection counter. The contract exposes no corresponding fields. | PRD §4, `model.rs:110-118` |
| “Pasting a subscription URL enables automatic updates” | Originally remote fetching was excluded (§1.7). **2026-10-16 update:** URL entry and manual refresh are implemented (`SubscriptionFetch`, `lib.rs:354` / `:408` / `:457`). Automatic scheduled updates are still absent. | Lead decision on 2026-09-29, `SCOPE.md §4`, `crates/xt-daemon/src/lib.rs:354` |
| “Latency probing is available” | Conditional on the daemon advertising `Capability::Probe`. | `SCOPE.md §5.1 N2`, `ACCEPTANCE.md` COND-PROBE-01 |
| “Subscriptions can be added and refreshed” | Originally only local parsing was advertised (`Capability::Subscriptions`), with a read-only UI and no `Capability::SubscriptionFetch`. **2026-10-16 update:** Add and Refresh are implemented (`lib.rs:354`, `:408` / `:457`) and gated in the UI (`apps/ui/src/pages/Settings.tsx:174`). E2E tests exist at `crates/xt-daemon/tests/e2e_real_xray.rs:734` / `:834`, but CI had not run. | Lead decision on 2026-09-29, `SCOPE.md §3 D8/D9`, `§5.1 N1` |
| “Logs and settings are out of scope” | Both were included: actual `TailLogs` / `Event::Log` and `GetSettings` / `PatchSettings` implementations with the UI bound to real data. | Lead decision on 2026-09-29, `SCOPE.md §5.1 N3/N4`, `ACCEPTANCE.md §2.8/§2.9` |

An excluded feature cannot be described as implemented but temporarily disabled. A control without an implementation repeats the legacy defect in §2 O6.

## 5. Requirements for reintroducing features

1. **Automatic changes of route** (retry, fallback, degradation, recovery) require a reviewed `ErrorCode` addition (`error.rs:8-9`). `guard.sh` checks `fallback`, `retry` and `backoff` identifiers. Change the contract first, then the code and then this document.
2. **New process boundaries and microservices** require evidence that the benefit outweighs the cost. Frozen contract §1 gives four reasons for the current boundary. A proposal for a TCP service must explain why an in-process module is insufficient.
3. **Protocol compatibility.** A `PROTOCOL_VERSION` mismatch returns `invalid_request` and closes the connection (`lib.rs:23-25`, frozen contract §3). Do not introduce compatibility branches or best-effort behavior.
4. **New UI capabilities** must be represented in `DaemonHello.capabilities`. Display controls only for advertised features. The original example advertised local parsing (`Subscriptions`) while hiding Add and Refresh because remote fetching (`SubscriptionFetch`) was unadvertised. **2026-10-16 update:** Both are now advertised (`lib.rs:348`, `lib.rs:354`). Settings checks each capability independently and shows both controls (`apps/ui/src/pages/Settings.tsx:174`).
5. **Unknown values** are `None` (`model.rs:3-5`). Never display a fabricated zero or empty value.

## 6. Decisions and open questions

**Lead decisions on 2026-09-29.** N1 originally specified `AddSubscription` / `RefreshSubscription` → `Unsupported`. N2 made probing conditional. N3 and N4 included logs and settings. N6 split `Capability` into `Subscriptions` (advertised) and `SubscriptionFetch` (unadvertised). See `SCOPE.md §5.1`. **2026-10-16 update:** The daemon now advertises `SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`) and performs both requests (`lib.rs:408` / `:457`). The original N1/N6 decisions are retained as history.

**Ownership.** N5 assigns pages, navigation, copy and visuals to UX/design.

**Contract changes.** On 2026-09-29 product confirmed `Capability::SubscriptionFetch` (`model.rs:317`) and `ErrorCode::Unsupported` (`error.rs:33` / `:52` / `:105-106`) were implemented. Frozen contract §3.1 reserves `Unsupported` for a feature absent from this version. Actual failures require their specific error. Implementers cannot invent capability strings or error codes outside the contract. See `SCOPE.md §5.3` and `ACCEPTANCE.md §7`. **2026-10-16 update:** The daemon advertises `SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`). The remaining production use of `ErrorCode::Unsupported` is the non-macOS TUN stub in `crates/xt-macosnet/src/stub.rs`.

Use the `ACCEPTANCE.md` status column for implementation and verification. A decision alone does not establish that a feature exists. An open question establishes neither completion nor exclusion. Product records later lead decisions in `SCOPE.md`.
