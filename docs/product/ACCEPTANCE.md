# Executable acceptance criteria

> Owner: product. See `SCOPE.md` for included features and `NON-GOALS.md` for exclusions.
> UX uses these criteria to build tests. Each criterion must identify a runnable command or test case.
> Contract references are to `crates/xt-contract/src/{model,protocol,error}.rs`. Invariants I1–I5 are defined in `docs/architecture/00-CONTRACT-FREEZE.md §0`.

## 0. Using the criteria

1. Use three statuses and one conditional delivery flag:
   * **Verified** requires a reproducible command, an output summary and a date (`HANDOFF.md §3`, evidence grading).
   * **Pending verification** means the implementation or its test is still outstanding. It records neither a pass nor a failure.
   * **Skipped this iteration** means the feature is out of scope or the environment cannot test it. Record the reason and the conditions for testing it (§5).
   * **Conditional** applies only if the daemon advertises the corresponding `Capability` (currently probing, §4). Otherwise mark it skipped and verify that its UI control is absent.
2. The implementer writes the code. Another person (UX or lead) independently reruns verification. An implementer's successful self-test alone leaves the item pending verification.
3. Implementers may change test filenames, socket paths and fixture construction. Ask product before changing a threshold, a required field or a forbidden string. Record evidence under the lead's `docs/verification/**` or in the implementer's report.

The overall criterion requires a real Xray process on loopback to connect, serve a SOCKS request, transfer bytes, switch nodes, serve another request and disconnect. Every fact displayed in the UI must be traceable to a contract field (`SCOPE.md §3.1`).

## 1. Static and contract checks

These checks do not require a running daemon.

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **A-01** | Automated checks for I1/I2/I3 pass. | Run `bash xraytun-next/scripts/guard.sh`. Product's 2026-09-29 run ended with `GUARD PASSED`, `crates=26`, `ui=16`, `Violations=0 warnings=0`. The lead fixed 15 earlier `.unwrap()` warnings. The check now skips `crates/*/tests/*` and lines following a trailing `#[cfg(test)]`, and prints exact locations. Passing requires `GUARD PASSED` and `Violations=0`. File counts changed from 25 to 26 during review. Rerun before citing them. | lead / lead | **Verified** for the recorded run. Rerun before each citation. |
| **A-02** | `ErrorCode` is closed, with no `Retry`, `Fallback` or `Degraded` variants. `Unsupported` has a specific meaning. | `sed -n '/pub enum ErrorCode/,/^}/p' crates/xt-contract/src/error.rs \| grep -cE '^ +[A-Z][A-Za-z]+,$'` returned **11**. `grep -nE '^ +(Retry\|Fallback\|Degraded),' crates/xt-contract/src/error.rs` produced no output. An unanchored `grep 'Retry\|Fallback\|Degraded'` would match the comment at `:8`. | lead / product | **Verified**, 2026-09-29 |
| **A-03** | The type distinguishes a missing sample from zero bytes. | `sed -n '110,118p' crates/xt-contract/src/model.rs` showed `StatsView{uplink_bytes,downlink_bytes,sampled_at_ms}`. `grep -n 'pub stats: Option<StatsView>' crates/xt-contract/src/model.rs` matched `:135`. The `Option` has no `#[serde(default)]` that supplies zero. | lead / product | **Verified**, 2026-09-29 |
| **A-04** | Unknown values are `None`, including bytes and latency. | `sed -n '120,139p' crates/xt-contract/src/model.rs \| grep -n 'pub '` showed `stage` as the only nonoptional state field. `phase`, `mode`, `node_id`, `connected_since_ms`, `stats` and `last_error` are `Option`. `datapath` is a struct with three optional fields. See `model.rs:3-5`. | lead / product | **Verified**, 2026-09-29 |
| **A-05** | Capabilities are enumerable and advertised, with separate subscription capabilities. | `sed -n '/pub enum Capability/,/^}/p' crates/xt-contract/src/model.rs` showed **6** members, `{ProxyMode,TunMode,Stats,Probe,Subscriptions,SubscriptionFetch}`. `SubscriptionFetch` was at `:317`. See `DaemonHello.capabilities` (`model.rs:293-301`) and frozen contract §3.1. CAP-01 checks agreement with the UI. | lead / product | **Verified**, 2026-09-29 |
| **A-06** | Workspace dependencies are acyclic and match the layers in frozen contract §2. | Compare `cargo tree --workspace` to the table in §2. | lead / lead | **Pending verification**. Most crates were placeholders. Run when dependencies are in place. |
| **A-07** | The first frame on a connection must be `hello`. A `protocol_version` mismatch returns `invalid_request` and closes the connection. | `cargo test -p xt-ipc` (suggested tests `hello_must_be_first` and `version_mismatch_rejected`). Send `Status` first and check both error and closure. Repeat with `hello{protocol_version: 0}`. | backend-1 / ux | **Pending verification** |
| **A-08** | Event `seq` starts at 1 and increments without gaps. The client reports gaps. | `cargo test -p xt-ipc`: inject `seq = 1,2,4`. Verify that a log or notice identifies the missing frame instead of silently continuing. | backend-1 / frontend | **Pending verification** |

## 2. Feature acceptance criteria

The checks specify contract fields and user-visible results. In commands, `<node>` is a real node ID and `$S` is the daemon socket path chosen by the implementer (typically `/run/xraytun/daemon.sock`).

### 2.1 Connect (D1)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **CONN-01** | `connect` acknowledges the request and eventually reports the outcome. | `timeout 10 cargo run -p xt-cli -- --socket $S connect <node>` must print `accepted`. Before the timeout, stdout or the event stream must show `event state` with `connected` on success or `disconnected` on failure. A timeout fails the test. | backend-3 / lead | **Pending verification** |
| **CONN-02** | Stages and phases occur in order: `Disconnected → Connecting{preparing_config → starting_core → awaiting_ready} → Connected`. | Add `--print-events` to the command. Verify that each `phase` occurs once in the `Event::State` sequence and that `stage` never goes backward. | backend-1 + backend-3 / ux | **Pending verification** |
| **CONN-03** | The UI can show Connected only when the data path accepts a connection. | Immediately after `stage == Connected`, a nonblocking TCP connection to `SettingsView.socks_listen` (default `127.0.0.1:1080`) must succeed. A check before the `Connected` event must fail. | backend-3 / lead | **Pending verification** |
| **CONN-04** | `connected_since_ms` is a wall-clock timestamp. | Record daemon startup and `now_ms` before requesting a connection. Assert that `connected_since_ms` falls between daemon startup and the current time, and that its age is less than the 10 s test timeout. | backend-3 / ux | **Pending verification** |
| **CONN-05** | `datapath` identifies the running process. | Check that `datapath.pid` exists (`/proc/<pid>` or `kill -0 <pid>`), its executable is xray, and `datapath.version` matches `/Users/xbtg-/deepseek-harness/.scratch/bin/xray version`. `ready_at_ms` must be populated, close to and no later than `connected_since_ms`. | backend-3 / lead | **Pending verification** |
| **CONN-06** | An early core exit is a terminal failure. | Use a fake xray explicitly labeled as test data that exits immediately. Before the timeout, expect `stage=disconnected` and `last_error.code = core_exited_early`. | backend-3 / ux | **Pending verification** |

### 2.2 Disconnect (D2)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **DISC-01** | Disconnection ends the process and closes its port. | While connected, send `Request::Disconnect`. Expect `Accepted`, then `stage=disconnected`, `datapath.pid=None`. Check the process is gone using `kill -0` and verify the SOCKS port refuses connections. | backend-3 / lead | **Pending verification** |
| **DISC-02** | Repeating disconnect has no side effects or `internal` errors. | Send `Disconnect` twice. Both leave `disconnected` and `datapath.pid=None`, with `last_error.code != internal`. Explicit `conflict` or `Accepted` responses are allowed. Neither operation may silently report a successful connection. | backend-1 + backend-3 / lead | **Pending verification** |

### 2.3 Switch nodes (D3)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **SW-01** | Switching to an available node selects it. | Start connected to A. Send `SwitchNode(B)` with a working B. Expect `Connected` and `ConnectionView.node_id == B`. | backend-2 + backend-3 / lead | **Pending verification** |
| **SW-02** | Switching to an unavailable node fails and preserves that selection. No fallback (I2). | Start connected to A. Send `SwitchNode(B)` with unreachable B. Expect `stage=disconnected`, `node_id == B` and a populated `last_error`. No `Connected` event with `node_id == A` may follow the switch request. | backend-2 + backend-3 / **lead personally** | **Pending verification** |
| **SW-03** | The node list contains only parseable nodes. | Call `ListNodes`. Each `NodeView.endpoint` parses as `host:port` and reports its actual `source` (`subscription{sub id}` or `manual`). Omit unparseable nodes (`model.rs:194-195`). | backend-2 / ux | **Pending verification** |

### 2.4 Traffic measurements (D4)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **STAT-01** | Distinguish an unavailable sample from a measured zero. | Set `stats == None` (disconnected or StatsService unavailable). The UI must say “not sampled” or equivalent and omit `0 B`. Conversely, `stats = Some(uplink=0,downlink=0)` is a valid measurement and may display 0. | frontend + ui / ux | **Pending verification** |
| **STAT-02** | Byte counts agree with bytes sent by the origin. | In E2E, record the local HTTP origin's response body size `N`. After downloading via SOCKS, assert that the increase in `downlink_bytes` is ≥ `N` and ≤ `N + 64 KiB`, and `sampled_at_ms` increases. The lower bound is mandatory. Any adjustment to the upper bound, which excludes unrelated traffic, requires a reason in the report. | backend-3 / lead | **Pending verification** |
| **STAT-03** | Samples have real timestamps and a reconnect starts a fresh series. | Assert `sampled_at_ms > 0` (enforced during construction) and `sampled_at_ms >= connected_since_ms`. Disconnect and reconnect. The new `StatsView.sampled_at_ms` must exceed the previous disconnect time. | backend-3 / ux | **Pending verification** |
| **STAT-04** | Traffic statistics have one source. | Run `grep -rn "stats\|traffic" crates/ apps/ui/src/`. Production paths should reference only `xt-stats` (StatsService samples) and process events. `grep -rn "mock\|preview\|fixture" crates/ apps/ui/src/` must have 0 production matches. Test directories may use labeled fixtures built from contract types. | lead / product | **Pending verification** |

### 2.5 UI and advertised capabilities (D5 / D9)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **UI-01** | Production builds have no mock or preview data source. | Search the `apps/ui` build output and packaged artifacts for `preview`, `mock` and `fixture`. Expect 0 matches. Runtime data must enter through `xt-ipc` contract types (frozen contract §7). | frontend / lead | **Pending verification** |
| **UI-02** | Show Connected only for `stage == Connected`. Show the current phase while `Connecting`. | Drive the UI with 6 contract-built `Event::State` frames: `Disconnected`, the three `Connecting` phases, `Connected`, and `Disconnecting`. Only the `Connected` frame should show “Connected.” Each `Connecting` frame must show its own phase. | ui / ux | **Pending verification** |
| **UI-03** | Unknown values remain visibly unknown. | `stats=None` displays “not sampled.” `datapath.pid=None` omits PID text. `selected_node=None` omits node names. | ui / ux | **Pending verification** |
| **UI-04** | The daemon supplies its identity. | Drive the UI with contract-built `Response::Hello{daemon_version:"9.9.9-test"}` and check that exact string appears. Search production source for hardcoded version constants. | frontend + ui / ux | **Pending verification** |
| **UI-05** | Sequence gaps are visible. | Inject `seq = 5` followed by `seq = 7`. The CLI/UI must report the gap in a log or notice (`protocol.rs:11-12`). | backend-1 + frontend / ux | **Pending verification** |
| **CAP-01** | Render controls only for features advertised in `capabilities`. Omit disabled substitutes. | Use three contract-built `DaemonHello` fixtures. With `Capability::{Subscriptions,Probe}`, show the subscription section and probe control. With only `Subscriptions`, the probe control's `querySelector` returns `null`. Originally the default omitted `SubscriptionFetch` and none of the three fixtures could show Add Subscription or Refresh. **2026-10-16 update:** The daemon now advertises `SubscriptionFetch` by default (`crates/xt-daemon/src/lib.rs:354`). A fixture with `subscription_fetch` must show both controls (`apps/ui/src/pages/Settings.tsx:317` / `:376`). No fixture should substitute a `disabled` control. | frontend + ui / ux | **Pending verification** |
| **CAP-02** | There is no second feature switch that bypasses `capabilities`. | Run `grep -rn "capabilities" apps/ui/src/` and check that only the advertised capability determines control visibility. No separate feature flag, environment variable or version comparison may decide it. | frontend / lead | **Pending verification** |
| **CAP-03** | `Unsupported` means this version does not provide a capability. | Review every daemon use of `ErrorCode::Unsupported` / `unsupported(` (`error.rs:33/52/105-106`). Each must correspond to an unadvertised capability (original examples: `AddSubscription`, `RefreshSubscription`, TunMode). **2026-10-16 update:** The daemon now fetches for both subscription requests (`crates/xt-daemon/src/lib.rs:1071-1072`). Production calls to `Unsupported` remain only in the non-macOS TUN path (`crates/xt-macosnet/src/stub.rs:14-36`). Trigger a core exit, invalid configuration and I/O failure separately. Expect `core_exited_early`, `config_invalid` and `io`, respectively. None may return `unsupported` (frozen contract §3.1). | backend-3 / lead | **Pending verification** |

### 2.6 Local subscriptions (D8)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **SUB-01** | A local subscription yields parseable nodes with the correct source. | Save a test subscription to `$state_dir/subscription.txt` or pass `--subscription-file`. After startup, call `ListNodes`. Assert there is at least one node, each `endpoint` parses and `source == subscription{id}`. Cover the four existing `xt-subs` formats. | backend-2 / ux | **Pending verification** |
| **SUB-02** | Remote subscription operations follow the daemon's advertised support. | Originally the UI and CLI omitted URL entry and Refresh. `Request::AddSubscription{url}` / `RefreshSubscription{id}` had to return `Outcome::Error{code: Unsupported}`, never an `Accepted` without a final state. The prerequisites `ErrorCode::Unsupported` (`error.rs:33/52/105-106`) and `Capability::SubscriptionFetch` (`model.rs:317`) were implemented (§7). **2026-10-16 update:** The daemon advertises the capability (`crates/xt-daemon/src/lib.rs:354`) and performs the fetch (`lib.rs:1071-1072`). Settings shows a URL field and Refresh (`apps/ui/src/pages/Settings.tsx:317` / `:376`). `xt-cli add-subscription` / `refresh-subscription` contact the daemon (`crates/xt-cli/src/lib.rs:184` / `:192`). Missing `--socket` exits 2, connection failure exits 1. The original behavior above describes 2026-09-29. | backend-2 + frontend / ux | **Pending verification** under the updated criteria. |

### 2.7 Failure reporting (D7)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **ERR-01** | Failures end in `Disconnected` or `Disconnecting` with `last_error`. | Trigger a failure for connect, switch and disconnect. In each case expect `stage ∈ {disconnected, disconnecting}` and a populated `last_error` (frozen contract §4). | backend-1 + backend-3 / lead | **Pending verification** |
| **ERR-02** | A later success cannot rewrite a previous failure event. | Connect successfully after a failure. The failure event retains its original `last_error`. The subsequent snapshot shows a new `Connected` state. The UI must not dismiss the failure with text such as “it failed earlier but everything is fine.” | backend-1 + backend-3 / ux | **Pending verification** |
| **ERR-03** | No retries, fallback or backoff anywhere in the path. | Run `bash scripts/guard.sh` and search the E2E event log with `grep -Ei 'retry\|fallback\|backoff'`. Expect a passing guard and 0 matches. | lead / lead | **Pending verification**. The guard passed. E2E behavior still needs checking. |
| **ERR-04** | `last_error.message` is suitable for users and `code` is stable for localization. | For each triggerable `ErrorCode`, assert a nonempty `message` without internal paths or stack traces. Localize using the stable `as_str()` code (`error.rs:35-51`) instead of matching Chinese message text. | backend-* + frontend / ux | **Pending verification** |

### 2.8 Logs (D10, included by the lead on 2026-09-29)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **LOG-01** | Logs contain the core's own output. | Start Xray and call `Request::TailLogs{lines:200}`. Match a stable fragment such as the version or inbound listener line in `LogLine.message`. Check that `target` identifies the emitting component, independent of the UI tab (`model.rs:180`). | backend-2 + backend-3 / ux | **Pending verification** |
| **LOG-02** | Timestamps and levels reflect observed log lines. | Assert `LogLine.ts_ms > 0` and increasing timestamps, without many fabricated repeats of the same `ts_ms`. The `level ∈ {error,warn,info,debug}` must reflect the source line (`model.rs:156-174`). Do not force every line to `info`. | backend-2 / ux | **Pending verification** |
| **LOG-03** | Subscribers receive only requested topics. TailLogs respects the limit. | Without `Subscribe{Topic::Log}`, no `Event::Log` should arrive (`model.rs:313-314`). `TailLogs{lines:N}` returns the most recent lines, at most `N`. | backend-1 + backend-2 / ux | **Pending verification** |

### 2.9 Settings (D11, included by the lead on 2026-09-29)

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **SET-01** | A `None` patch field leaves the setting unchanged. | Use `GetSettings` to record `selected_node` and `log_level`. Send `PatchSettings{patch:{socks_listen:"127.0.0.1:11080", others: None}}`, then `GetSettings`. Verify the listener changed and the other two fields are byte-for-byte identical (`model.rs:281-291`). | backend-2 / ux | **Pending verification** |
| **SET-02** | A change takes effect or states when it will. | Change `socks_listen`. Connect successfully to the new port and verify the old one refuses connections. Alternatively, require an explicit reconnect notice and verify the change after reconnecting. Set `log_level=debug` and check for actual `debug` log lines. The behavior must be visible. | backend-2 + backend-3 / lead | **Pending verification** |
| **SET-03** | Settings persist without triggering automatic connections (I2). | Patch settings, restart the daemon and verify `GetSettings` returns the new values (`xt-settings` atomically replaces one file). Neither `selected_node` nor the previous connection state may trigger `Connected` after restart. Connecting requires `Request::Connect{node_id}`. | backend-2 + backend-3 / lead | **Pending verification** |

## 3. End-to-end checks

Frozen contract §8 specifies real Xray at `/Users/xbtg-/deepseek-harness/.scratch/bin/xray` (Xray 26.3.27 linux/amd64), a local HTTP origin serving actual bytes over a socket, and AF_UNIX transport. The server may run on loopback to avoid external network access. No mocks are allowed on the path under test.

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **E2E-01** | Connect, make a SOCKS request, transfer bytes, switch nodes, request again and disconnect. | Run `cargo test -p xt-daemon --test e2e_proxy -- --nocapture`. Backend-3 may choose the test name. Require this sequence: `Connected(A)` with SOCKS accepting connections → fetch `N` bytes via SOCKS → `downlink_bytes` increases by ≥ `N` → `SwitchNode(B)` → `Connected(B)` → fetch again → byte counts increase → `Disconnect` → `Disconnected` and process gone. | backend-3 / **lead personally** | **Pending verification** |
| **E2E-02** | E2E works offline. | Run without an external network (or isolate with `iptables` / a network namespace). Require all tests to pass and assert there are no public-network connections. | backend-3 / lead | **Pending verification** |
| **E2E-03** | E2E has no sleeps or polling. | `grep -nE 'sleep\|setInterval\|loop \{' crates/xt-daemon/tests/` should return no matches. Readiness is determined by an event and one nonblocking attempt (I1). | backend-3 / lead | **Pending verification** |
| **E2E-04** | The headless CLI and UI share a contract. | Cover connect, switch, disconnect and stats with `xt-cli` in E2E. Reuse the same contract fixtures in UI tests. | backend-2 + ux / lead | **Pending verification** |

## 4. Conditional latency probing

> Lead decision, 2026-09-29: advertise probing only once implemented. If the daemon omits the capability, mark the positive criterion skipped this iteration.

| ID | Criterion | Verification | Implementer / verifier | Status |
| --- | --- | --- | --- | --- |
| **COND-PROBE-01** | If `DaemonHello.capabilities` contains `Capability::Probe`, each `ProbeNodes` result has exactly one `Some` field, either `ttfb_ms` or `error`. Successful timings measure actual time to first byte. | Assert `ProbeResult::is_consistent()` is `true` (`model.rs:229-231`). The `Event::Probe` count must match the requested `node_ids` count. Record `ttfb_ms` and an independent local measurement against the loopback origin. They should have the same order of magnitude. | backend-3 / ux | **Conditional**. If the daemon omits `Capability::Probe`, mark skipped and run the CAP-01 check for an absent control. |
| **COND-PROBE-02** | If probing is unadvertised, `ProbeNodes` returns an explicit `ErrorBody`. | Send `ProbeNodes` to a daemon without the capability. Expect an immediate `Outcome::Error` (examples given here were `not_found`, `conflict`, `invalid_request`). There must be no dangling `Accepted` or `Event::Probe`. | backend-3 / lead | **Conditional** |

## 5. Skipped this iteration

A skipped item requires a reason. The feature is out of scope, its environment is unavailable, or the data source required for the check does not exist.

| ID | Unverified item | Reason | Conditions for verification |
| --- | --- | --- | --- |
| **NV-01** | macOS TUN interface creation, route takeover, DNS and rollback after a crash | Originally out of scope (`SCOPE.md §4`). The development machine did not run macOS (`HANDOFF.md §4`), and similar legacy incidents remained open (`OPEN-FINDINGS.md` F-1 / F-4). | A helper and a physical Mac. |
| **NV-02** | Privileged helper installation, authorization and removal | Originally out of scope. | Alongside NV-01. |
| **NV-03** | Encrypted, scheduled and revocable audit uploads | Out of scope (frozen contract §8). | A user requests a support channel. |
| **NV-04** | Geographic and topology views (flow map, globe and rule chains) | Out of scope. Access logs, rule chains and location lookups are unavailable. | Implement the data sources. |
| **NV-05** | Automatic reconnection, fallback, retry and watchdog | Excluded by I2 and the user's v0.9.2 decision. `ErrorCode` has no corresponding member. | Any future implementation first needs an approved `ErrorCode` addition. |
| **NV-06** | On-device macOS interactions: `⌘,`, tray, Esc, helper prompt and measured switching time | No macOS machine. See the manual checklist in `0.9-USER-TEST.md §3.2` and hardware access in `HANDOFF.md §2.2`. | The user performs the checks on a Mac and records the results. |
| **NV-07** | Remote subscription fetching over HTTP(S), split routing, launch at startup, self-update and tray integration | Originally excluded (`NON-GOALS.md §1.7`), with a read-only subscription view. **2026-10-16 update:** The daemon now advertises `Capability::SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`), uses `/usr/bin/curl` (`crates/xt-daemon/src/subs.rs:196`) and exposes Add and Refresh (`Settings.tsx:317` / `:376`). The other items still lack verification. | See the October 16 update to SUB-02 for fetching. The other items require a lead decision explicitly including them in scope. |
| **NV-08** | Full latency probe acceptance | Conditional (§4). | The daemon advertises `Capability::Probe`. |
| **NV-09** | Pixel-level layout assertions such as the legacy PRD's `top < 636` | The rewrite has no `?preview=1` (frozen contract §7 prohibits runtime mocks). jsdom does not implement layout (`0.9-USER-TEST.md §5.2`). | A UI test environment with a real renderer. Until then check DOM order, text and fields. |
| **NV-10** | Behavioral parity with all of legacy v0.9.2 | The rewrite uses the old repository as a read-only reference. Full parity is outside the iteration. | Define criteria individually as each feature is restored. |

The lead included logs and settings on 2026-09-29, moving them from this table to §2.8 and §2.9. Items removed from this table move to pending verification and eventually require evidence.

## 6. Status counts

| Status | Count | Details |
| --- | --- | --- |
| Verified | 5 | A-01 `guard.sh` (2026-09-29: `crates=26`, `ui=16`, `Violations=0 warnings=0`), plus A-02 through A-05 from commands run against contract code. |
| Pending verification | 42 | A-06/A-07/A-08 in §1 (3), feature checks in §2.1–§2.9 (35), E2E checks in §3 (4). |
| Conditional | 2 | COND-PROBE-01 / -02, subject to `Capability::Probe`. |
| Skipped this iteration | 10 | Each item in §5 has a reason and conditions for verification. |

The 35 items in §2 comprise CONN 6 / DISC 2 / SW 3 / STAT 4 / UI 5 + CAP 3 / SUB 2 / ERR 4 / LOG 3 / SET 3.

**Verification review, 2026-09-29.** At the lead's request, product reran the A-01 through A-05 commands in this repository and recorded the output. References to `xray-tun/` explain past decisions only. The review corrected an invalid A-02 check: `grep -nE 'Retry|Fallback|Degraded' error.rs` matched the comment at `error.rs:8`, although the criterion had predicted no output. Product anchored the pattern to enum variants and reran it. Reclassify any verification claim based on an unexecuted command as pending.

To move an item from pending to verified, a verifier other than the implementer (UX or lead) must rerun it and record the command, output and date. See `HANDOFF.md §3` for evidence grading.

## 7. Implemented contract changes

The lead's decisions on 2026-09-29 required changes to the frozen contract. Only the lead may edit `crates/xt-contract/**` (frozen contract §9). Product reviewed the resulting files on 2026-09-29.

| # | Change | Location checked | Affected criteria |
| --- | --- | --- | --- |
| P1 | Added `Capability::SubscriptionFetch`. It was originally unadvertised. **2026-10-16 update:** The daemon now advertises it (`crates/xt-daemon/src/lib.rs:354`). | `model.rs:317`, alongside `Subscriptions`. The variant comment explains why the two are separate: a single capability would force a Refresh control that could not function. | CAP-01, SUB-02 |
| P2 | Added `ErrorCode::Unsupported`, its `as_str` value and a convenience constructor. | Variant at `error.rs:33`, `as_str` returning `"unsupported"` at `error.rs:52`, and `unsupported(msg)` at `error.rs:105-106`. The enum has **11** members. | SUB-02, CAP-03 |
| P3 | Documented rules for advertising capabilities and using `Unsupported`. | Frozen contract §3.1 makes `capabilities` authoritative. Requests for unadvertised capabilities return `Unsupported`, reserved for features absent from this version. Attempted operations that fail require their own error code. | CAP-01, CAP-02, CAP-03, ERR-03 |

These changes resolved the dependencies for `SUB-02` and `CAP-01`. Both can proceed through normal verification. Implementers cannot invent error codes or capability strings outside the contract.

Frozen contract §3.1 introduced one rule spanning both layers: the daemon's decision to return `Unsupported` and the UI's decision to show a control depend on the same `capabilities`. Separate criteria would restore the old problems of controls without implementations and implementations without controls (`NON-GOALS.md §2`, O6/O7).
