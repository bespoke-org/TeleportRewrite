# Product scope for the end-to-end proxy implementation

> Owner: product (scope and acceptance criteria). Product may edit `docs/product/**` only.
> The sources of truth are `docs/architecture/00-CONTRACT-FREEZE.md` (the frozen contract) and
> `crates/xt-contract/src/{model,protocol,error}.rs`. **The code takes precedence if they disagree.**
> The legacy `xray-tun/` tree (clean v0.9.2 checkout, HEAD `985c193`) was read-only. No changes were made or permitted there.
> This document defines the scope. `ACCEPTANCE.md` gives the acceptance criteria. `NON-GOALS.md` explains the exclusions and their costs.

## 0. Scope at a glance

1. The original commitment was **connecting, disconnecting, switching nodes and measuring traffic in proxy mode, with the UI bound to actual daemon data** (frozen contract §8).
2. Completion requires the headless CLI and the UI to drive the same data path through a real Xray process, transfer bytes and trace every displayed fact to a contract field (frozen contract §7 / I3).
3. The original exclusions were macOS TUN, the privileged helper, audit uploads, geographic and topology views, automatic reconnection, fallback and retry, accounts beyond subscriptions, and **remote subscription fetching over HTTP(S)** (frozen contract §8, I2/I5, lead decision on 2026-09-29). The October updates below amend the TUN, helper and remote-fetch entries.
4. Latency probing is **conditional**. Advertise it in `DaemonHello.capabilities` only when implemented. Otherwise the daemon omits it and the UI hides the control (lead decision, 2026-09-29).
5. Features previously shipped or planned in v0.9.2 can be claimed for this release only if rebuilt here. See `NON-GOALS.md` §4.

> **2026-10-01 update (T2).** The user enabled the TUN path in this release. The daemon removed its early `unsupported` return for all non-proxy modes and advertises `Capability::TunMode`. The release bundle includes `xt-helperd`. S6 acceptance on a physical Mac still has to cover helper installation and rollback, utun, route changes and DNS changes. Until then, actual network takeover remains unverified.
> Only TUN is exposed in the product UI. `RunMode::Proxy` and the proxy path remain available to `xt-cli`, since this is the only real data path CI can exercise. The other exclusions in item 3 still applied on October 1, including remote fetching until the October 16 update.

> **2026-10-16 update (remote subscription fetching).** The daemon now advertises `Capability::SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`). `fetch_body` invokes `/usr/bin/curl` by absolute path with separate arguments and adds no dependencies (`crates/xt-daemon/src/subs.rs:196`). The state file `subscriptions.json` has mode 0600. Logs and errors show only `scheme://host/…` (`subs.rs:109` / `subs.rs:173`). The Settings UI gates Add Subscription and Refresh on `subscription_fetch` (`apps/ui/src/pages/Settings.tsx:171`, input at `:317`, Refresh at `:376`).
> References to the October 16 update below refer to this implementation change. It supplies no new test result and changes no other exclusion.

## 1. Evidence labels

| Label | Meaning |
| --- | --- |
| `[Evidence]` | Independently verifiable. Give the legacy repository path and any necessary line numbers or commands, or cite the relevant lines in this repository's `crates/xt-contract`. |
| `[Decision]` | An explicit user or lead decision recorded in release notes, HANDOFF or a message from this iteration. |
| `[Inference]` | A conclusion drawn from evidence cited alongside it. An inference about usage is not telemetry. |
| `[Assumption: unverified]` | No evidence. I3 requires an explicit label. |

* The legacy repository contains no usage telemetry. Both `IA-AND-OVERBUILD.md §7.1` and the introduction to `0.9-USER-TEST.md` acknowledge the lack of real users, interviews and telemetry in those studies. Frequency estimates such as “daily,” “frequent” and “rare” are inferences.
* The development machine did not run macOS. The legacy release notes explicitly say that TUN and helper behavior on a physical Mac remained unverified (`xray-tun/docs/release-notes/v0.9.2.md §4`). Those conclusions cannot establish behavior in this release.

## 2. User tasks

| ID | Task | When | Evidence | Contract field or request |
| --- | --- | --- | --- | --- |
| **T1** | Connect to a node to route local traffic through it | Daily | `[Decision]` In v0.9.2 §1 the user said, “I connect manually every time.” `[Inference]` PRD §1 J3/J4 describes opening the app daily to check status. | `Request::Connect` / `Event::State` |
| **T2** | Disconnect and immediately return to a direct connection | Daily, especially during outages | `[Decision]` The user relies on disconnect or quit for recovery: “The network comes back when I disconnect or quit the app” (`IA-AND-OVERBUILD.md §5.1`). | `Request::Disconnect` / `Event::State` |
| **T3** | Switch to a working node | Frequent, essential during failures | `[Inference]` `0.9-USER-TEST.md` J2 calls it “frequent, also common in emergencies.” `[Decision]` v0.9.2 §2 specifies “use the selected node, with no fallback.” | `Request::SwitchNode` / `Request::ListNodes` |
| **T4** | Confirm that data is flowing | Daily | `[Decision]` The user objected to fictitious traffic in PRD §1 J4: “It says 0 B, but the cars are still moving.” | `ConnectionView.stats` / `StatsView` |
| **T5** | Identify a failure and decide what to do next | On failure | `[Decision]` v0.9.2 §4 promises, “If the connection fails, we tell you why. You decide when to reconnect.” `[Inference]` `0.9-USER-TEST.md` J4. | `ConnectionView.last_error` / `ErrorBody` / `ErrorCode` / `Event::Notice` |
| **T6** | Identify the running instance and its version when reporting a problem | On failure | `[Evidence]` The `DaemonHello` comment says the top bar reads its version and PID from the daemon (`model.rs:293-301`). | `Request::Hello` → `Response::Hello` |
| **T7** | Load a list of nodes from a local subscription file | At setup and occasionally when replacing it | `[Evidence]` PRD §3.1 calls subscriptions the “sole source of credentials.” `[Decision]` On 2026-09-29 the lead specified a local `--subscription-file`. | `Request::ListNodes` / `NodeView.source: NodeSource::Subscription` |
| **T8** | Read the core's logs to troubleshoot a problem | On failure | `[Inference]` `IA-AND-OVERBUILD.md §2.2` calls logs and diagnostics frequent troubleshooting tasks. `[Decision]` v0.9.2 §4 promises to explain connection failures. `[Evidence]` `LogLine.target` names the emitting component, independent of the UI tab (`model.rs:180`). | `Request::TailLogs` / `Event::Log` / `LogLine` |
| **T9** | Set the listening address, selected node and log level | At setup and occasionally afterward | `[Evidence]` `SettingsView.socks_listen` defines the proxy listener (`model.rs:262-269`). PRD §3.3 decision D puts infrequent configuration in Settings. | `Request::{GetSettings,PatchSettings}` / `SettingsView` / `SettingsPatch` |

T1, T2 and T4 are daily tasks. T3 is frequent and most important during outages. T5, T6 and T8 help users recover independently when something fails. `0.9-USER-TEST.md` J4 requires a next action after failure. T9 is infrequent but determines where the proxy listens and which node it uses.

## 3. Features in scope

The contract references are in `crates/xt-contract/src/{model,protocol,error}.rs`. The frozen contract assigns implementation ownership in §9. This table specifies behavior and fields, leaving the internal crate structure to the implementer.

| ID | User-visible action | Contract | What the user sees | Cost of omission |
| --- | --- | --- | --- | --- |
| **D1** | Connect in proxy mode | `Request::Connect{node_id, mode}`, with `mode = RunMode::Proxy` (`model.rs:50-57`), returns `Response::Accepted` on acceptance. `Event::State` carries the final `ConnectionView`. The `Connecting` phases are `ConnectPhase::{PreparingConfig,StartingCore,AwaitingReady}` (`model.rs:74-94`). | The status text follows `stage` and identifies the step that is taking time. | Users cannot tell whether they are connected and click repeatedly (PRD S1). |
| **D2** | Disconnect | `Request::Disconnect` → `Accepted` → `Event::State`, with `stage: Disconnecting → Disconnected` and `datapath.pid → None`. | The UI stops reporting a connection as soon as disconnection completes. | Users lose their recovery action (T2). |
| **D3** | Switch nodes | `Request::SwitchNode{node_id}`. `Request::ListNodes` → `Response::Nodes(Vec<NodeView>)`, with `NodeView{id,name,protocol,endpoint,source}` (`model.rs:195-205`). | Users can select a real node and see how the switch ends. | They cannot replace an unavailable node. |
| **D4** | Read measured traffic | `ConnectionView.stats: Option<StatsView>`, with `StatsView{uplink_bytes,downlink_bytes,sampled_at_ms}` (`model.rs:110-118`, `120-154`). `None` means no sample has succeeded. | A successful sample shows actual bytes. An unavailable sample reads “not sampled.” | The UI risks repeating the “0 B, but the cars are still moving” failure (PRD J4). |
| **D5** | Drive the UI from daemon state | `Request::{Hello,Subscribe,Status}`, `Response::{Hello(DaemonHello),Subscribed,Status}`, `Event::{State,Log,Probe,Notice}`, `Topic` (`model.rs:313-323`), `Frame{kind,id,seq}` (`protocol.rs:106-127`). | Each fact has a source. Runtime data must come from the daemon. Mock and preview data are excluded (frozen contract §7). | The UI could contradict the daemon and mislead the user. |
| **D6** | Perform the same actions headlessly with `xt-cli` | The UI and CLI share `Request`, `Response`, `Event` and `Outcome`. | All UI operations also work headlessly (frozen contract §1, reason 3). E2E uses `cargo run -p xt-cli` (§8). | Verification would require clicking the UI, preventing real checks in CI. |
| **D7** | See the cause of a failure | Closed `ErrorCode` enum (`error.rs:10-33`), `ErrorBody{code,message,detail}` (`error.rs:61-67`), `Event::Notice` and `NoticeSeverity`. | Failure is reported as the final state. The app never silently changes routes (I2). | Users cannot tell what happened (v0.9.2 §1 lists three reasons). |
| **D8** | Read nodes from a local subscription file | `xt-subs` parses the contents of `--subscription-file` (default `$state_dir/subscription.txt`, lead decision on 2026-09-29). Produces `NodeView.source: NodeSource::Subscription{id}` (`model.rs:185-205`) and `SubscriptionView{id,url,node_count,fetched_at_ms,last_error}` (`model.rs:250-260`). | Users see their nodes and subscription status. The original view was read-only. **2026-10-16 update:** Add Subscription and Refresh now appear when the daemon advertises `SubscriptionFetch` (§0, §4 and §5.1 N1). | Node switching requires a source of nodes. |
| **D9** | Discover daemon capabilities | `DaemonHello.capabilities: Vec<Capability>` (`model.rs:293-311`). `Capability::{Subscriptions,SubscriptionFetch}` are separate capabilities (`model.rs:317` explains why). Under frozen contract §3.1, `capabilities` is authoritative. Requests for unadvertised capabilities return `ErrorCode::Unsupported`, reserved for features this version does not provide. Actual failures require a specific error. | Show controls only for advertised capabilities. The read-only subscription list contains `id`, `url`, `node_count`, `fetched_at_ms` and `last_error`. **2026-10-16 update:** Advertising `SubscriptionFetch` adds Add Subscription and Refresh (`apps/ui/src/pages/Settings.tsx:317` / `:376`). Otherwise those controls are absent. | Users would see controls that do nothing, a recurring legacy defect (`NON-GOALS.md` §2). |
| **D10** | Read the core's actual log output | `Request::TailLogs{lines}` → `Response::Logs(Vec<LogLine>)`, `Event::Log{line}`, `LogLine{ts_ms,level,target,message}` (`model.rs:176-183`), `LogLevel` (`model.rs:156-174`). | Troubleshooting shows Xray's own stdout/stderr lines. | A generic conclusion leaves users unable to diagnose the failure (T5, v0.9.2 §4). |
| **D11** | Read and apply settings | `Request::GetSettings` → `Response::Settings(SettingsView{socks_listen,selected_node,log_level})`. `Request::PatchSettings{patch}` → `Response::Ok`. A `None` field in `SettingsPatch` leaves that setting unchanged (`model.rs:262-291`). | Changing the listener, selected node or log level changes behavior, or explicitly says a reconnect is required. | Users cannot resolve port conflicts. v0.9.0 fixed instances of settings appearing to change without taking effect (`release-notes/v0.9.0.md §1`). |

### 3.1 Facts the UI must show

UX/design owns page count, navigation, copy and visuals. The fields below are required so UX can turn `ACCEPTANCE.md` into tests.

| Fact | Contract field | When to show it |
| --- | --- | --- |
| Current stage and phase | `ConnectionView.stage` / `phase` | At all times |
| Selected connection target | `ConnectionView.node_id` | `Connecting` / `Connected` |
| Connection start time | `ConnectionView.connected_since_ms` | `Connected` |
| Running process | `ConnectionView.datapath.pid` / `version` / `ready_at_ms` | `Connected`. Omit `None` fields rather than displaying 0. |
| Measured bytes | `ConnectionView.stats.uplink_bytes` / `downlink_bytes` / `sampled_at_ms` | After a successful sample |
| “Not sampled” | `ConnectionView.stats == None` | When sampling fails. Never render 0 for a missing sample. |
| Most recent failure | `ConnectionView.last_error{code,message}` | After a failure |
| Daemon identity | `DaemonHello.daemon_version` / `pid` / `protocol_version` | When the connection is established |
| Capabilities | `DaemonHello.capabilities` | When the connection is established. These determine which controls appear. |
| Nodes | `Response::Nodes(Vec<NodeView>)` | When viewing nodes |
| Subscription status (read-only) | `SubscriptionView{id,url,node_count,fetched_at_ms,last_error}` | When viewing subscriptions. **2026-10-16 update:** If `subscription_fetch` is advertised, also show the Add input and Refresh button (`Settings.tsx:317` / `:376`). |
| Log lines | `LogLine{ts_ms,level,target,message}`, `Event::Log` | During troubleshooting. `TailLogs{lines}` returns the N most recent lines. |
| Settings | `SettingsView{socks_listen,selected_node,log_level}` | When viewing or editing settings |

## 4. Original exclusions and subsequent changes

See `NON-GOALS.md` for the reasoning and the cost to users.

> **2026-10-01 update (T2).** The user's T2 decision enabled the TUN path and helper. The daemon advertises `Capability::TunMode` and the release bundle includes `xt-helperd`. S6 still requires evidence from a physical Mac for helper installation and rollback, utun, routes and DNS. Working network takeover cannot yet be claimed. Audit uploads, geography/topology, automatic reconnect/fallback/retry, accounts and remote fetching were still excluded as of this date.
>
> **2026-10-16 update.** Remote fetching is implemented and the daemon advertises `Capability::SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`). See §0 and the table entry below. The other exclusions still apply.

| Originally excluded | Reason | Cost to the user | When to revisit |
| --- | --- | --- | --- |
| **macOS TUN** (T2 enabled the path on 2026-10-01) | Requires the privileged helper. The development machine did not run macOS. The path is implemented, but network takeover on hardware remains unverified (frozen contract I5). | Without verified system-wide proxying, users must configure SOCKS per app. | Reproducible S6 acceptance with a physical Mac and helper. |
| **Privileged helper** (included as of T2 on 2026-10-01) | System network changes require snapshots and rollback, the most complex layer in the legacy app (`IA-AND-OVERBUILD.md §4.2`), with open field reports (`OPEN-FINDINGS.md` F-1/F-4). | Omitting the helper prevents crash recovery for system network changes, and also removes the risk of those changes breaking the network. | Verify installation and rollback on hardware alongside TUN in S6. |
| **Audit uploads** | Frozen contract §8 excludes them. An encrypted client, server and token expand the verification work. | Users must share logs manually to report a problem. | A user requests a support channel and the privacy model has been reverified. |
| **Geographic and topology views** | Frozen contract §8 excludes them. The proxy implementation lacks access logs, routing rule chains and location lookups. | Users lose the flow map and globe. The zoom request in PRD §3.3 decision C shows that someone used the feature. | Verify the proxy path on hardware and supply the required log and rule data. |
| **Automatic reconnect, fallback and retry** | I2 and the v0.9.2 §1 user decision: “Automatic reconnect and the watchdog weren't much use … I connect manually every time.” `ErrorCode` has no corresponding variant (`error.rs:8-9`). | Users must reconnect after a network change or wake. Failure never silently selects a different node. | Never the default. Any implementation requires a reviewed `ErrorCode` addition. |
| **Accounts beyond subscriptions** | `model.rs` contains no account/user type. There is no evidence of demand for device sync. | Each device needs its own subscriptions and settings. | A user with multiple devices explicitly requests it. |
| **Remote subscription fetching over HTTP(S)** (**2026-10-16 update:** now implemented and advertised) | On 2026-09-29 the lead excluded it from the critical path to avoid adding and verifying a TLS client. `xt-subs` only parsed subscription contents. `fetch_body` now invokes `/usr/bin/curl` by absolute path and argument list with no new dependencies (`crates/xt-daemon/src/subs.rs:196`). | Originally users could not paste a URL to update a subscription. They can now enter the URL in Settings, and `xt-cli add-subscription` / `refresh-subscription` send real requests. The list still displays only `id`, `url`, `node_count`, `fetched_at_ms` and `last_error`. | The original prerequisites were a stable proxy path and willingness to take on TLS client dependencies. The October 16 implementation met the dependency requirement using `/usr/bin/curl`. |

## 5. Scope decisions and boundaries

A decision here defines scope. The status column in `ACCEPTANCE.md` records implementation and verification. Product updates this document after the lead decides.

### 5.1 Decisions (lead, 2026-09-29, team-message-5f45ef69 / -9eb398cd)

| ID | Subject | Decision | Contract and UI requirements |
| --- | --- | --- | --- |
| **N1** | Remote subscription operations | Originally, `AddSubscription` / `RefreshSubscription` returned `Unsupported` (`error.rs:33/52/105-106`), since `Capability::SubscriptionFetch` (`model.rs:317`) was unadvertised. **2026-10-16 update:** The daemon now advertises it (`crates/xt-daemon/src/lib.rs:354`) and dispatches these requests to `add_subscription` / `refresh_subscription` (`lib.rs:1071-1072`). | The read-only list shows `id`, `url`, `node_count`, `fetched_at_ms` and `last_error` (`model.rs:250-260`). Originally it had no Add or Refresh controls. **2026-10-16 update:** Settings now includes an input and Refresh button (`Settings.tsx:317` / `:376`). |
| **N2** | Latency probes | **Conditional.** Advertise `Capability::Probe` once implemented. Frozen contract §3.1 records proxy, stats and Subscriptions. It added **TunMode** under the **2026-10-01 T2 decision**. It originally omitted SubscriptionFetch. **2026-10-16 update:** The daemon now advertises `SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`). Probe remains conditional. | Hide controls for unadvertised capabilities (`ACCEPTANCE.md` COND-PROBE-01/-02). |
| **N3** | Logs (`TailLogs` / `Event::Log`) | In scope under this decision, although omitted from frozen contract §8. | Display actual core output. `LogLine.target` identifies the emitting component (`model.rs:180`), independently of the UI tab. |
| **N4** | Settings (`GetSettings` / `PatchSettings`) | In scope. | Changes must take effect or state that a reconnect is required. |
| **N6** | Advertising `Capability::Subscriptions` | The contract distinguishes `Subscriptions` (parsing local files, advertised) from `SubscriptionFetch` (HTTP(S) retrieval, originally unadvertised), as documented in `model.rs:317`. **2026-10-16 update:** Retrieval is now advertised (`crates/xt-daemon/src/lib.rs:354`). | `capabilities` determines the controls shown. Omit controls for unadvertised features. |

### 5.2 Design ownership

**N5 (pages, navigation, copy and visuals)** belongs to UX/design under frozen contract §9. The required facts in §3.1 still apply.

### 5.3 Implemented contract changes

Two lead decisions required changes to the frozen `xt-contract`, whose write ownership is exclusive (frozen contract §9). Product inspected both changes on 2026-09-29.

| # | Change | Location checked | Affected criteria |
| --- | --- | --- | --- |
| P1 | Added `Capability::SubscriptionFetch` alongside `Subscriptions`. Originally unadvertised. **2026-10-16 update:** Now advertised by the daemon (`crates/xt-daemon/src/lib.rs:354`). | `model.rs:317` explains the split. A single capability would force the UI to show a Refresh control that could not work. | CAP-01, SUB-02 |
| P2 | Added `ErrorCode::Unsupported`, its `as_str` value and a convenience constructor. | Variant at `error.rs:33`, `as_str` returning `"unsupported"` at `error.rs:52`, and `unsupported(msg)` at `error.rs:105-106`. The enum has **11** members. | SUB-02, CAP-03 |
| P3 | Documented the capability rules. | Frozen contract **§3.1** makes `capabilities` authoritative. Requests for unadvertised features return `Unsupported`, reserved for features this version does not provide. Attempted operations that fail need their own error code. | CAP-01, CAP-03, ERR-03 |

The lead reviewed the enum additions and recorded the decision in frozen contract §3.1. This removed the prerequisite for `SUB-02` and `CAP-01`, both of which can proceed to verification. Product did not have write access to the contract.

## 6. Where this release departs from the old PRD

The old PRD's first priority was to make automatic recovery visible. J1 called for connecting automatically on boot, and J2 called for recovery after changing networks or waking. v0.9.2 removed automatic recovery, its watchdog and the recovery state at the user's direction. See `xray-tun/docs/release-notes/v0.9.2.md §1` and `HANDOFF.md §1.3` (about 55 tests removed).

The v0.9.2 decision supersedes old PRD §4 P0-1. J1/J2 still show the importance of accurate status. Reintroducing recovery or the watchdog from that document is out of scope (I2 and frozen contract §6).

## 7. Assumptions and limits of the evidence

1. Frequency estimates in §2 come from inferences and decisions. The legacy repository had no usage telemetry (`IA-AND-OVERBUILD.md §7.1` and the introduction to `0.9-USER-TEST.md`).
2. PRD §0.3 describes a single-node user based on the task brief. The repository does not establish how often real users switch nodes: `[Assumption: unverified]`.
3. Only one recorded statement in v0.9.2 supports the user's willingness to reconnect manually. There is no usage data.
4. v0.9.1 and v0.9.2 both document that the development machine did not run macOS. The legacy TUN and helper behavior on hardware was never verified.
5. All evidence for user tasks comes from legacy documents and past user decisions. There were no new interviews.
6. `[Assumption: unverified]` We have not shown that users misdiagnose network failures when traffic statistics are missing. The quote supporting T4 (PRD J4) is a single complaint.

## 8. Definition of done

1. `bash xraytun-next/scripts/guard.sh` prints `GUARD PASSED`.
   * Product reran it on 2026-09-29: `crates=26`, `ui=16`, `Violations=0 warnings=0`, `GUARD PASSED`. The lead fixed the previous `.unwrap()` warning. The check now skips `crates/*/tests/*` and lines after a trailing `#[cfg(test)]`, and reports specific locations.
   * Passing requires `GUARD PASSED` and `Violations=0`. File counts change during development (25 to 26 during this review). Rerun before citing the result and record the new output in `ACCEPTANCE.md` A-01.
2. `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass.
3. E2E uses real Xray (`/Users/xbtg-/deepseek-harness/.scratch/bin/xray`, Xray 26.3.27 linux/amd64) on loopback: connect → SOCKS request → transfer bytes → switch node → request again → disconnect (frozen contract §8). No mocks on the path under test.
4. Every pending entry in `ACCEPTANCE.md` becomes “verified” with its command and output, or “skipped this iteration” with its reason.
5. Both §5.3 changes, `Capability::SubscriptionFetch` and `ErrorCode::Unsupported`, have been implemented and reviewed (`model.rs:317`, `error.rs:33/52/105-106`, frozen contract §3.1).
6. Mark an item implemented only on implementation evidence. Neither a scope decision nor an unresolved question establishes implementation. Legacy features and verification results cannot establish what this release provides.
