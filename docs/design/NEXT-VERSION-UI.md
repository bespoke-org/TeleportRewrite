# XrayTun Next v1 dashboard redesign based on XrayTun v0.9.2

> **User decision, 2026-10-01 (translated):**
> 1. **Copy** the dashboard and its UI logic from xraytun (XrayTun v0.9.2).
> 2. **Remove** the intent and topology features.
> 3. **Keep** logs, nodes, subscriptions, the start panel and network speed.
> 4. **Leave xraytun v3 alone** (branch `xraytun3` and directory `xraytun3/**`). That is the third version; leave its design document blank.
> 5. **Leave the backend logic alone.**
>
> **This release redesigns the UI and enables one backend path.** Recreate the older dashboard layout and behavior using fields **present in the v1 contract**. Omit any old element that has no backing field; I3 prohibits invented controls. Enable the daemon's TUN path as described in §3.3 (T2). **Keep all types in `crates/xt-contract` unchanged.**

File location: `xraytun-next/docs/design/NEXT-VERSION-UI.md` in the authoritative xraytun-next tree. The repository snapshot is synchronized to branch `xraytun-next-v1`.
Use `apps/**` from v0.9.2 on main as a **read-only** reference. Leave its intent and topology pages out of v1 (§5).

---

## 0. Scope and automated checks

| Item | Value |
| --- | --- |
| Target version | **xraytun-next v1.2.0**, as agreed with the user on 2026-10-01. Baseline: v1.1.5 on branch `xraytun-next-v1`. |
| Permitted changes | `xraytun-next/apps/ui/**`, the single I1 exception in `xraytun-next/scripts/guard.sh` (§4.1), and relevant documentation. Changes in **`crates/xt-daemon/**`** are limited to §3.3: remove the early rejection, advertise `TunMode`, and update assertions for the former behavior. Use `crates/xt-helperproto/**`, `crates/xt-helperd/**` and `crates/xt-macosnet/**` only as needed for physical uplink discovery (option A in §3.3, gap 1). |
| Must remain unchanged | `crates/xt-contract/**` (the existing types already include `RunMode::Tun` and `Capability::TunMode`); the `xt-ipc` frame format, protocol and events; the **proxy data path** (the only live data-plane evidence in CI); branch `xraytun3` and path `xraytun3/**` |
| Explicitly excluded | Branch `xraytun3` and path `xraytun3/**` (decision 4) |
| Legacy Reference | `apps/ui/src/**` (v0.9.2, read-only; includes `pages/Dashboard.tsx`, etc.) |

**Criteria**

1. `git diff --name-only <base>..HEAD -- xraytun-next/crates/xt-contract xraytun-next/crates/xt-ipc` **must produce no output**. In `crates/**`, §3.3 permits only removing the early rejection, advertising `TunMode`, updating assertions for the former behavior and returning the interface name as needed. The only change permitted in `scripts/guard.sh` is §4.1. The script must print the exempt line.
2. `bash xraytun-next/scripts/guard.sh` passes its checks for all five invariants.
3. `cd xraytun-next/apps/ui && npm test && npx tsc --noEmit && npm run build` succeeds.
4. `apps/ui/src/transport/contract.guard.test.ts` passes. The UI must use the contract rather than reaching into internal Rust types.
5. **New UI criteria in this version**: Elements present in the old version but absent in the contract **must not exist** on the interface (see the assertion list in §2.2 item by item).

**Inherited constraints** (`docs/architecture/00-CONTRACT-FREEZE.md` §0, §9): I1, no waits (**`scripts/guard.sh:96-97` checks the UI for forbidden `setInterval`/`setTimeout`/`sleep`**); I2, no fallback (failure is terminal; no “retry” or “switch nodes automatically”); I3, report measured facts (`None` means “Not sampled”, never zero); I4, one-way dependencies; I5, least privilege. Ownership follows §9: **ui** owns `apps/ui/src/pages/**` and `App.tsx`; **design** owns `styles.css` and `docs/design/**`; **ux** owns `apps/ui/tests/**` and `docs/ux/**`.

---

## 1. Differences between the legacy dashboard and v1.1.5

| Dimension | Old XrayTun v0.9.2 (`apps/**`) | v1.1.5 (`xraytun-next/**`) |
| --- | --- | --- |
| Navigation | Listed as 8 items: Dashboard / Node / Subscription / Routes / Intent Filtering / Topology / Location / Logs / Settings (`apps/ui/src/App.tsx:42-56`) | 4 items: **Status / Node / Logs / Settings** (`xraytun-next/apps/ui/src/App.tsx:13-20`) |
| Dashboard | Status, metadata, update notification, shortcuts, traffic, prioritized notices and collapsible diagnostics (`apps/ui/src/pages/Dashboard.tsx`, 699 lines) | Four cards: Connection, Measured traffic, Data plane and Last failure (`xraytun-next/apps/ui/src/pages/Dashboard.tsx`, 259 lines) |
| Top bar | Status line, dot, badge and the only primary action (`apps/ui/src/App.tsx:386-614`, button at `595-611`) | **No top bar**. Connect and Disconnect belong to the dashboard card (`xraytun-next/.../Dashboard.tsx:122-162`), although `docs/ux/IA.md:57-71` specifies a persistent top bar. |
| Network Speed | **Yes**: Backend 1s sampling timer calculates rate (`apps/desktop/src/traffic.rs:30,58-98`), frontend `formatRate(rx_rate/tx_rate)` (`apps/ui/src/pages/Dashboard.tsx:415-426`) | **No**: Contract has only cumulative bytes, no rate field (`crates/xt-contract/src/model.rs:112-118`) |
| Notification | No event channel; assembled from snapshot fields | Has `Event::Notice` (`model.rs:242-248`), but **no page renders it** (`apps/ui/src/store/daemon.ts:49-53`) |
| Intent / Topology | Implemented: `pages/Intent.tsx`, `pages/Topology.tsx`, `pages/Globe.tsx`, `pages/Routing.tsx`, `apps/ui/src/topology/**`, `crates/xt-intent/**` | **No implementation**: no types or fields. Documentation mentions these only to exclude them. |
| Backend | Tauri commands and the `AppSnapshot` structure (`apps/ui/src/types.ts:901-934`) | Daemon and frozen `xt-contract`. The original decision barred backend changes, superseded only by T2 (§3.3). |

Restore the legacy dashboard layout, behavior and top bar inside v1’s four-page app. Omit any old element whose only data source was `core/helper/update/routing` in `AppSnapshot`.

---

## 2. Dashboard layout and behavior

### 2.1 Sections to reproduce and their corresponding v1 bindings

| # | Section | Legacy source | Legacy behavior to reproduce | v1 binding |
| --- | --- | --- | --- | --- |
| 1 | Status dot, label, node name and latency badge | `apps/ui/src/pages/Dashboard.tsx:253-295`; status logic in `apps/ui/src/topbarStatus.ts:133-244` | Five tones: on, partial, off, busy and failed. **Use the same state for the top bar’s line and dot and the dashboard label.** | `ConnectionView.stage/phase`, `node_id` and `NodeView.probe` (`ProbeResult` has exactly one of `ttfb_ms` and `error` set to `Some`, `model.rs:207-231`) |
| 2 | meta row: mode · split preset · NIC name · running | `Dashboard.tsx:297-313` | One line strings together multiple facts, separated by `·` | `ConnectionView.mode` + `connected_since_ms`; **v1 has no preset or interface name** (§2.2) |
| 3 | Update hint chip (four states: available/latest/failed/unknown) | `Dashboard.tsx:325-372`, `updateNotice()`, `:155-182` | "**Client check failed**" must **never** be written as "Already latest" | **No update check in v1** → Not displayed in this version (§2.2) |
| 4 | Select/switch node and test latency | `Dashboard.tsx:389-404` | With no nodes the main action becomes “Add subscription”. The large Start button handles this in v1; the shortcuts must not repeat it. `probing` gates the latency button. | `ListNodes`, `ProbeNodes` and existing navigation (`Request::ProbeNodes`, `protocol.rs:40`) |
| 5 | Direct Connection Mode Prompt | `Dashboard.tsx:407-411` | Indicates that "the core of direct connection mode does not take over traffic" | v1 has no direct tier → this prompt is not displayed (§2.2) |
| 6 | Traffic zone: ↓ rate + cumulative / ↑ rate + cumulative | `Dashboard.tsx:415-426`; format `apps/ui/src/types.ts:1047-1060` | Two metrics: rate + "cumulative X" | `StatsView.uplink_bytes/downlink_bytes/sampled_at_ms`; **rate is derived in the UI** (§4), **never substitute zero for a missing sample** (§2.2) |
| 7 | Alert banner: sorted by severity, showing only the most urgent one plus "N more alerts" | `Dashboard.tsx:429-445` + `collectNotices()` `:536-680` | Lower `rank` means higher urgency; `error` → `role="alert"`, others `role="status"`; destructive actions require secondary confirmation | Copy the skeleton; re-list items per v1 contract (§2.3) |
| 8 | Collapsed "Environment Self-Check and Diagnosis" | `Dashboard.tsx:448-521` | Core / helper / process / config path + 4 action buttons | Keep only what the contract has: `DatapathView.pid/version/ready_at_ms` + actions (update all subscriptions / open data directory / view logs / all settings) |
| 9 | Initial state page | `apps/ui/src/SnapshotState.tsx:24-47`, exact text `Reading status…` / `Could not read status: {reason}` | Distinguish an unread state from a confirmed empty one | When `stage`/`connection` is `null`, display “Reading status…”. **Never** render “Disconnected”. |
| 10 | **One primary action per screen** | `apps/ui/src/App.tsx:595-611`; `runButtonDisabled()` in `topbarStatus.ts:283` | Legacy task-72 removed the duplicate dashboard button. | Move the primary action to the **large Start button at the top of the dashboard** (§3.2). Keep the top bar for status only. |
| 11 | Styles and Colors | Old version `apps/ui/src/styles.css` (`dash__*` / `banner--{error,warn,info}` / `badge--{fast,ok,slow,unknown}` / `dot--*` / `topbar--*`) | Lines, points, and status words share the same color | Move into `xraytun-next/apps/ui/src/styles.css` (owned by design) |
| 12 | First navigation tab | Legacy: `Dashboard` (`App.tsx:43`) | — | Rename v1’s “Status” (`App.tsx:16`) to **Dashboard**, matching `docs/ux/IA.md:166`. |

### 2.2 Legacy elements to omit or change in v1

| Legacy Field / Behavior | v1 Contract | This Version Handling |
| --- | --- | --- |
| `settings.routing_preset` (routing preset) | `SettingsView` has only `socks_listen`, `selected_node` and `log_level` (`model.rs:262-269`) | Omit |
| `settings.mode = direct` (Direct) + Direct hint | No direct; only `RunMode::{Proxy,Tun}` + Disconnected | **Not displayed**; this mode and that hint are not shown; the empty state is expressed by `stage=disconnected` |
| **SOCKS proxy mode** and the inbound mode selector | Existing `RunMode::{Proxy,Tun}` types stay unchanged (§3.3); v1’s `run-mode-select` exposed the choice. | **Remove the selector.** On 2026-10-01 the user retained only TUN. `Connect` sends only `tun` (§§3.2–3.3). |
| `core.path / version / supports_native_tun / min_native_tun_version` | Only `DatapathView.version` (actual `xray version` output) | The diagnostic area displays only pid/version/ready_at; **core path and "native TUN support" are not shown** |
| `helper.*` (reachable/version/protocol/tun_active/socket_present/stale_session) | The contract **does not** include a helper view (I5: helper not implemented in this round) | Not displayed (along with the deletion of the old rank 1/2/3 banners) |
| `update.*` (app/core/geo three-way check) | None | Not displayed |
| `runtime.tun_interface` / `runtime.config_path` | No | Hidden |
| `node_health` (Most recent failure category per node) | None | Do not show |
| `login_item` / `dns` / `app_version` | None (only `DaemonHello.daemon_version`) | Not displayed |
| `latency[].server_rtt_ms` + `available` | `ProbeResult.ttfb_ms` + `error` (semantically equivalent, terminology changed from "RTT" to "TTFB") | Use v1 semantics. A nonempty `error` means unavailable. A latency measurement alone **cannot establish availability** |
| **Fallback hint**: `You selected {name} (not used this time)` and the `topbar__in-use` badge (`Dashboard.tsx:264-268`, `nodeInUse.ts`) | v1 **has no fallback** (I2). The distinction between `SettingsView.selected_node` and `ConnectionView.node_id` still applies. | **Omit the fallback wording**. Distinguish the selected and active nodes without saying “fallback”, “not used” or “switched for you”. |
| Traffic zone **unconditionally renders** `0 B/s` (not sampled: `Dashboard.tsx:415-426`; Rust rate for the first sample hard-coded to 0, `apps/desktop/src/traffic.rs:83-89`) | v1: `stats: Option<StatsView>`, `None` = **never sampled successfully** | **Do not copy**: `stats == null` ⇒ display "Not sampled", and **do not show** `0 B/s` / `Cumulative 0 B` (I3) |

> Each row above is an acceptance criterion. Assert in the UI tests that the unsupported element is absent. `apps/ui/tests/acceptance/truthfulness.test.tsx` already uses this technique for the topology, globe and location navigation items.

### 2.3 Notices and their display priority

| rank | condition | copy | action |
| --- | --- | --- | --- |
| 0 | `ConnectionView.last_error` Non-empty and currently disconnected | Rendered as-is by `ErrorBox` (**including code**), not a banner | "View Logs" |
| 1 | `Event::Notice` (`severity = error`) | original text from daemon, **do not rewrite** | jump to `code` or none |
| 2 | `Event::Notice` (`warning` / `info`) | original text from daemon | none |

**An empty node list needs no separate banner.** The main button reads “Add subscription”, with “Node list is empty — add a subscription before starting” underneath. A banner with the same action would duplicate it, the problem fixed in legacy task-72. The Select/Switch node shortcuts only navigate.

Follow the legacy ranking: lower numbers are more urgent. Display the first notice and collapse the rest behind “N more notices”. Use `role="alert"` for `error` and `role="status"` otherwise. **Do not** rewrite notices as “automatically handled”, “retrying” or “switched for you” (I2, I3).
Implementation on 2026-10-01: the app previously buffered `notices` without displaying them. The new UI shows at most the latest `error` and the latest `warning/info`. The store retains the full history.
**Rank 0 gets no banner.** The dashboard’s `ErrorBox` already displays the complete failure, including its `code`. Duplicating it was the issue fixed in legacy task-23 D1.

### 2.4 Mapping v1 stages to legacy status text and colors

Retain all five tones from the legacy `topbarStatus.appStatus`. Reserve `partial` for `connecting + phase = committing_routes`, corresponding to the old “Tunnel established, default route not yet taken over” state.

| v1 input | tone | status word |
| --- | --- | --- |
| Snapshot/Event not yet arrived | `off` | "Reading status..." (**not** "Disconnected", nor green; taken from legacy `SnapshotState.tsx:47`) |
| `stage = disconnected` + `last_error` not empty | `failed` | "Last run failed" + Next step |
| `stage = disconnected` + no error | `off` | “Disconnected” |
| `stage = connecting` (`preparing_config`/`starting_core`/`awaiting_ready`) | `busy` | "Connecting" + stage description (reusing v1 `PHASE_TEXT`, to identify the current step) |
| `stage = connecting` + `phase = committing_routes` | `partial` | "Tunnel established, default route not yet taken over" |
| `stage = connected` | `on` | "Connected" + node name + TTFB badge |
| `stage = disconnecting` | `busy` | "Disconnecting" |

When `mode` is `None`, show “Unknown”. Never default to proxy.

---

## 3. The start panel and top bar

The user’s term **“start panel”** had no named component in the repository: the source, docs and Git history had zero matches for `Start Panel|StartPanel|start-panel`. Its closest legacy equivalents were the top bar at `apps/ui/src/App.tsx:386-614` and the dashboard status and actions at `apps/ui/src/pages/Dashboard.tsx:253-404`. v1.1.5 had never implemented the global top bar specified in `docs/ux/IA.md:57-71`. This design restores that bar as part of the start panel.

Use the following legacy controls wherever v1 has the corresponding data:

1. Status line + dot (same source and color as §2.4);
2. Current node badge (`node_id`; displays "Unselected" when not selected);
3. Failure or pending badge: show the error’s original summary if `last_error` exists. During an operation use v1’s “Request accepted. Waiting for the final state event.” (`Dashboard.tsx:53-63`).
4. **Start/Stop** belongs to the large dashboard button (§3.2). Avoid a duplicate control in the top bar, as required by legacy task-72.
5. Use the `title` or note to explain why the button is disabled in each case: `requestPending`, `stage ∈ {connecting, disconnecting}` and `node_id == null` (“No node selected”).
6. ~~Inbound mode selector~~ **Removed** when TUN became the only product mode. Neither the top bar nor the dashboard needs a selector, and `Connect` sends only `tun` (§3.3).
7. **Retain** v1’s transport error box (`App.tsx:61-70`) below the top bar. Its “Reconnect” action is the only way the UI offers recovery from transport failure. The legacy version had no equivalent.

Keep the rules for disabling the action in one place. The legacy app used `topbarStatus.runButtonDisabled()`. Use a pure function in v1 so the rules can be unit tested.
Omit the legacy three-way mode selector, system proxy badge and fallback badge. v1 has no data source for them. Also omit network speed in the top bar: the old UI relied on `show_speed_in_title`, which is absent from `SettingsView`.

### 3.1 The window’s top bar and the macOS menu bar (2026-10-01 decision)

**Decision: Both the top bar connection panel and the macOS menu bar (tray) panel will be retained.**

- The v1 tray already exists in `xraytun-next/apps/desktop/src/tray.rs` (65 lines). It offers “Show main window” and “Quit XrayTun Next”. The file’s header deliberately leaves connect, disconnect and switch-node actions to the daemon.
- This version **retains the tray status quo**: it continues to provide only "Show Main Window / Quit", **without adding** connection/rate/status items.
- Putting connection controls, status or speed in the tray would require shell work in `apps/desktop/**`, outside this release’s `apps/ui/**` scope. The old tray used `format_rate_compact` (`apps/desktop/src/traffic.rs:132-135,166-175`) and the one-second backend timer discussed in §4. Defer this decision to §8.

### 3.2 The main Start button (2026-10-01 decision)

**Location**: center the large button in the start panel at the top of the dashboard. Keep the line, dot, node and error indicators in the top bar. Legacy task-72 established that one start/stop control per screen is enough.

**Specifications**
- Size: width `min(520px, 100% - 48px)`, height ≥ `96px`; primary/danger color switches with status; **no percentage progress bar or fake animation** (no progress data in the contract ⇒ do not invent).
- Copy (verbatim; status taken from `ConnectionView.stage`):

| Status | Button Text | Clickable | Description Below Button (verbatim) |
| --- | --- | --- | --- |
| `disconnected` + no nodes | **Add subscription** | ✅ Opens the subscription section | Node list is empty — add a subscription before starting |
| `disconnected` + has node + node not selected | **Start** | ❌ | Node not selected |
| `disconnected` + Selected Node | **Start** | ✅ | — |
| `connecting` | **Starting…** (with `PHASE_TEXT` phase) | ❌ | Connecting: <phase> |
| `connected` | **Stop** | ✅ | Connected · <Node Name> · Running for <Duration> |
| `disconnecting` | **Stopping…** | ❌ | Disconnecting |
| Request Accepted, Final State Not Reached | **Starting… / Stopping…** | ❌ | Request Accepted, Waiting for Event to Reach Final State |
| `disconnected` + `last_error` not empty | **Start** | ✅ | Last run error: <original> |
| `capabilities` Does not contain `tun_mode` | **Start** | ❌ | The current daemon does not provide TUN mode (capability `tun_mode` is not declared) |

- Accessibility: set `aria-busy`, announce state changes through a `role="status"` live region and expose `data-testid="start-button"`. Enter and Space activate the button. It is the only start/stop control on the screen.
- **Capability check**: if the daemon has not advertised `tun_mode`, keep the button visible but disabled and explain why.

### 3.3 Enabling the daemon’s TUN path (decision T2)

**Decision on 2026-10-01**: remove direct and SOCKS proxy modes from the product UI. The user allowed the backend change needed to enable TUN in this release.

**The backend already implemented TUN. Two checks prevented callers from reaching it.**
- `crates/xt-daemon/src/flow.rs:325` implements `connect_tun_flow`: call the helper’s `TunUp`, obtain the utun descriptor via `TakeTunFd` and SCM_RIGHTS, launch Xray with `XRAY_TUN_FD`, wait for readiness, then call `CommitRoutes`. Disconnection calls `tun_down` (`flow.rs:63-66`, `helper.rs:122-185`). The old comment at `flow.rs:327` said `begin_connect_intent` rejected TUN before S6 acceptance. The updated comment records that the code is **reachable**, while actual traffic takeover still requires S6.
- The early return at `lib.rs:352-357` rejected every mode except proxy. The capability list at `lib.rs:323-328` omitted `Capability::TunMode`.
- **No contract type changes**: `RunMode::Tun` and `Capability::TunMode` already exist in `model.rs:50-57,303-318`. Keep the contract frozen (I4).

**Required changes and how to verify them**

| # | File:Line | What to change | Criteria |
| --- | --- | --- | --- |
| 1 | `crates/xt-daemon/src/lib.rs:352-357` | Remove early exit of `mode != RunMode::Proxy → unsupported` | `Connect{mode: Tun}` returns `Accepted`, final state via `Event::State` |
| 2 | `crates/xt-daemon/src/lib.rs:323-328` | Advertise `Capability::TunMode`. | This enables the main button when its other conditions hold. The advertised capability is the authority for mode availability. |
| 3 | `crates/xt-daemon/tests/e2e_real_xray.rs:375` | Old assertion `assert!(!hello.capabilities.contains(&TunMode))` enforces the former rule against advertising TUN before S6 | New assertion: announce `TunMode`; **proxy route assertion remains unchanged** |
| 4 | `apps/ui/tests/acceptance/truthfulness.test.tsx:456-475` | Replace the old test that showed a selector when TUN was advertised. | Assert that the mode selector is absent and that missing `tun_mode` disables the **main button with an explanation**. |
| 5 | `apps/ui/tests/acceptance/live-daemon.test.ts:349,406` | Now click `connect-button`/`disconnect-button` (proxy); after the update, click `start-button` (tun) | See "Evidence Boundary" |
| 6 | `docs/architecture/00-CONTRACT-FREEZE.md` (§8, I5), `docs/product/NON-GOALS.md`, `docs/product/SCOPE.md`, `docs/ux/IA.md` | Update the former “no TUN or helper in this round” decision to state that the release enables the TUN path. | The lead, product and UX owners update their respective files. |

**What the daemon can advertise**
- The former rule at `lib.rs:355` required S6 acceptance on a physical Mac before advertising `TunMode`. T2 changed the rule. The code now provides a TUN connection path. Successful traffic takeover still needs evidence from a physical Mac, as recorded in `docs/release-notes/v1.1.5.md`.
- Report the actual reason for each failure: a missing helper, an unreachable socket or a failed route commit. The UI and release notes can describe what the daemon advertises. Only S6 can establish that TUN successfully took over traffic.

**Known gaps when enabling TUN**
1. ~~`TUN_PHYSICAL_IFACE = "en0"` Placeholder~~ **Done per ruling A (2026-10-01)**:
   The helper protocol adds a read-only `Request::DiscoverPhysical` command (`xt-helperproto`, `HELPER_PROTOCOL_VERSION` 1→2).
   helperd returns `Response::PhysicalUplink { interface, gateway }` by calling
   `xt_macosnet::discover_physical()` → `route -n get default`. The daemon’s `connect_tun_flow` now
   calls `HelperClient::connect` **before generating the Xray configuration**. It writes the physical interface name to
   `settings.autoOutboundsInterface` and the direct outbound’s `sockopt.interface`. The later duplicate connection was removed.
   **Fail if there is no default route** (`fail_connect`). Falling back to `en0` could bind the wrong interface and show a connection with the wrong egress,
   which is harder to diagnose. The protocol version change allows the `Status` handshake to report an explicit version mismatch
   if an old helperd does not recognize the command, before it tries to decode an invalid frame.
2. A physical Mac is still required to verify helper installation and rollback, utun takeover and DNS and route changes. macOS CI (`ci.yml` on `macos-14`) covers the build, lint, unit tests and UI tests.

**What the tests cover after the redesign**
- `crates/xt-daemon/tests/e2e_real_xray.rs` still tests the data plane with real processes and bytes over the **proxy** path. **Keep `RunMode::Proxy` and its data path**: this is the only real data plane runnable in CI and `xt-cli` still uses it at this stage. **The product UI removes its entry point**.
- The `live-daemon.test.ts` UI side can only connect in TUN-capable environments (macOS + installed helper + appropriate permissions); otherwise, check only that the UI renders and reports the actual failure. **CI must identify the reduced coverage** and label skipped tests accurately.

---

## 4. Calculating transfer rates from byte counts

**Contract**: `StatsView { uplink_bytes, downlink_bytes, sampled_at_ms }` (`model.rs:112-118`). A `None` value in `ConnectionView.stats` means no sample has succeeded.
**Existing definition**: `docs/design/TRUE-INFORMATION.md:63,235`, `docs/design/DESIGN-SYSTEM.md:251-252` and `docs/ux/INTERACTION.md:144` define the rate as `Δbytes / Δsampled_at_ms`. It requires **two samples with different `sampled_at_ms` values**. With one sample or equal `sampled_at_ms` values, omit the rate. Do not substitute `0 B/s`.

**Rules for deriving the display (UI only)**
- Keep only the previous sample `(bytes, sampled_at_ms)`; output the rate only if both `now_ms > prev_ms` and `now_bytes >= prev_bytes` are present;
- If the counter decreases, time fails to advance, or the connection is re-established, clear the baseline and show “Not sampled”.
- Display the required sampling timestamp (e.g., "Last sample 12:03:41"); **do not** label a single sample as a real-time rate;
- Format follows legacy semantics: `formatBytes` (base 1024, B/KiB/MiB/GiB/TiB, non-B retains 2 decimals) + `/s`.

### ⚠️ Conflict: Who generates the second sample?

- The legacy version measured transfer rates with a **one-second backend timer** (`apps/desktop/src/traffic.rs:30` `SAMPLE_INTERVAL = 1s`, the `sleep` loop at `:58-98` and differences from `previous`).
- The v1 daemon samples only on `Request::Status` (`crates/xt-daemon/src/lib.rs:52`, `STATS_GATE = 100ms`, `:287-315`). It emits `Event::State` only when the state changes (`:235`, `:340`).
- `scripts/guard.sh:96-97` **forbids `setInterval` / `setTimeout` / `sleep` in the UI** (I1).
- The original decision 5 ruled out backend changes. T2 later allowed the TUN changes; see the note in §4.1.
The old app’s rate updated continuously. To reproduce it, something needs to request or produce fresh samples. Four options were considered.

| Solution | Approach | What you actually get | Cost / Constraints |
| --- | --- | --- | --- |
| **A** | Request `Status` when any state, log, probe or notice event arrives. Compare timestamps and sample only when ≥ N ms have passed. No timer. | **The number changes only when an event arrives**. The v1 Xray configuration disables access logging (`crates/xt-xrayconf/src/*.rs:200,440` both set `"access": ""`), so **traffic generates no log events**. After connecting there are usually no further events, and the displayed rate stays flat. | Meets the rules, but provides little usable speed information |
| **B** | Refresh cumulative bytes when the user clicks “Test speed”. | Each click yields one sample. Rate requires **two samples at different times** (`Δbytes/Δms`). A single result can show cumulative bytes and time only. | Simplest option, but it would drop network speed from decision 3. |
| **C (recommended)** | Make one **display-only exception** to I1. Request `Status` from the UI about once per second. Exempt only this timer at `scripts/guard.sh:96-97`. | A continuously updated, measured rate like the legacy display. **No backend change**: the contract already provides `Status`. | The lead owns `scripts/guard.sh`. The commit must document why this particular display timer is permitted and keep the exemption narrow. |
| **D** | Have the daemon send periodic stats events, as the legacy backend did at `apps/desktop/src/traffic.rs:30,58-98`. | Continuously updated rates; the daemon owns the timer. Closest to the legacy architecture. | Originally barred by decision 5. **T2 removed that constraint** (see §4.1). |

**Decision on 2026-10-01: option C.** A single documented exception to I1 lets the UI show a continuously updated rate without changing the backend.

### 4.1 Implementing option C (approved)

- **One sampling timer.** Allow one `setInterval(..., ~1000ms)` in the store layer (`store/daemon.ts` or a sibling module). Its only job is to send `Request::Status`. The exception covers no other timers.
- **Sample only while connected.** Stop sampling whenever `stage !== connected`. On disconnect, clear the baseline to avoid comparing two sessions (§4).
- **Use the rate calculation in §4.** Keep only the last sample. Show a rate when `sampled_at_ms` advances and the byte counts have not decreased. When `stats == null`, show “Not sampled”. Include the sample timestamp.
- **Exempt exactly one marked line.** In the I1 UI scan (`scripts/guard.sh`, `:96-97`), mark the display timer, e.g. `// GUARD-I1-EXEMPT: Display sampling only, never used for synchronization (§4 C)`. The guard must skip **and print** that line. Keep scanning the rest of the file and UI directory, as explained at `guard.sh:26-29`.
- **Do not hide a timer behind a different API.** `requestAnimationFrame` can also schedule recurring callbacks. Use the documented exception and record the reason.
- **This sampling approach changes neither contract nor daemon.** `Status` already exists (`protocol.rs:32`); the daemon still calls `sample_stats()` (`xt-daemon/src/lib.rs:287-315`).
- **Record the cost in the release notes.** I1 bans polling or fixed delays **for synchronization**. The exception only refreshes a display sample and never advances state. Verify that the guard prints exactly one exemption and changes in `crates/**` stay within §3.3.
- **Follow-up after T2 (2026-10-01).** T2 now permits changes to `xt-daemon` (§3.3), so option **D** could move sampling into the daemon and eliminate the UI timer and I1 exception. The user had already chosen C under the original constraint. The author recommends D if the user wants to include that backend change; the pending decision is in §8.2.

---

## 5. Excluding intent filtering and topology

**v1 has no implementation of either feature.**
- Searching v1 for `intent` and its Chinese equivalent yields over 60 matches, **all for connection intent**: the `xt-state` state machine and `enum Intent { Connect(RunMode), Switch }` at `xt-daemon/src/flow.rs:32`. There is no legacy filter page named `Intent.tsx` (`find -iname '*intent*'` returned zero files). **Do not use the search results as a deletion list.** Removing `flow.rs::Intent` or `xt-state` would break connections and exceed the I4 backend boundary.
- Matches for `topology` and `globe` and the Chinese terms for topology and geography are documentation or prohibitions: `docs/product/NON-GOALS.md:39-41`, `docs/product/SCOPE.md:13`, `docs/ux/IA.md:142,166`, a comment in `apps/ui/src/App.tsx:11`, the navigation exclusions in `apps/ui/tests/acceptance/truthfulness.test.tsx:518` (topology, globe and location), and the I3 ban on `previewTopology` in `scripts/guard.sh:114`. The contract has **no** connection list or geographic data.
- The old version indeed had (this is the "do not copy" list): UI side `pages/Intent.tsx`, `pages/Topology.tsx`, `pages/Globe.tsx`, `pages/Routing.tsx`, `apps/ui/src/topology/**`, `previewTopology.ts`, `previewConnections.ts`, `landmask.ts`, `AuditSyncCard.tsx`, `auditSync.ts`, relevant `types.ts` sections and tests; Rust side `crates/xt-intent/**`, `apps/desktop/src/{intent,mitm,observe,audit_sync}.rs`, `commands/{intent,mitm,audit,topology,globe}.rs`, `crates/xt-core/src/{geo_lookup,store}.rs`, `xray/{access_log,routing/explain,routing/geo}.rs`. Implement by excluding each item according to this list.

**Actions in this version**
1. Do not add these two pages/navigation items (navigation has **exactly 4 items**: Dashboard, Node, Logs, Settings);
2. When copying from the old version, **exclude** the above list (the routing page also lacks contract field support, so it is excluded as well);
3. Add a source-level assertion in `apps/ui/tests/acceptance/` that neither `apps/ui/src/**` nor the navigation list contains `Intent|Topology|Globe|intent filtering|topology|Earth|location`. The existing `truthfulness.test.tsx:518` checks navigation only.
4. Retain the exclusions in `docs/product/NON-GOALS.md §1.4` and `docs/ux/IA.md:166`. The product and UX owners should note that the next release also excludes these features from its dashboard.

---

## 6. Keeping the existing logs, nodes and subscriptions

Decision 1 called for copying the dashboard, while decision 3 called for keeping these pages. On 2026-10-01 the user clarified that **no extra features were needed**. Keep the existing v1 implementation. Recreating the legacy Logs, Nodes and Subscriptions pages (391, 633 and 281 lines respectively) would be a separate project.

| Feature | v1 Status (Evidence) | Action in This Release |
| --- | --- | --- |
| Logs | `apps/ui/src/pages/Logs.tsx` (45 lines) displays the latest 500 streamed lines. Each line includes a `LogLevel` label (error, warn, info or debug). Color is supplementary. Empty state: “No logs. The daemon has not sent any log lines.” | **Keep two features:** stream the daemon’s lines in arrival order, verbatim and without backfill, and label each line with its `LogLevel`. Keep the v1 page as is. Omit the legacy 391-line implementation with search, keyword and level filters, copy, clear, diagnostic reports, issue reporting and history. The page never calls `TailLogs`, so only lines emitted after subscription appear; history is outside the agreed scope. |
| Node | `apps/ui/src/pages/Nodes.tsx` (175 lines): Probe (`ProbeNodes`, capability gating) / "Switch and use immediately" / "Set as current node"; `probe == null` → "Not probed", inconsistent → "Unknown", **never displays 0 ms** | No action; the dashboard's "Select/Switch Node" button jumps to this page |
| Subscriptions | The “Subscriptions” section in `apps/ui/src/pages/Settings.tsx:167-246` needs the `subscriptions` capability. Adding or refreshing a subscription also needs `subscription_fetch`, which v1.1.5 **does not advertise**, so its list is read-only. Empty state: “No subscriptions. The list comes from the daemon’s records.” | Keep the section in Settings. Remote fetching requires a backend capability. Leave the contract unchanged. |
| Start Dashboard | See §3 (v1 no longer has a top bar; this version restores it) | New |
| Network speed | §4: v1 reports cumulative bytes only | New. The UI derives the rate. With option D the daemon would supply the sampling interval. |

---

## 7. Acceptance and Evidence

**Local and CI checks that require no Cargo build**
```bash
cd xraytun-next/apps/ui && npm test && npx tsc --noEmit && npm run build
bash xraytun-next/scripts/guard.sh
git diff --name-only <base>..HEAD -- xraytun-next/crates xraytun-next/scripts   # Must produce no output
```

**New and extended assertions**
1. The **large Start button** at the top of the dashboard is the only start/stop control on the screen.
2. The top bar dot and dashboard status use the same tone class for the same `stage/phase`.
3. When `stats == null`, the traffic area shows “Not sampled” and neither `0 B/s` nor `0 B cumulative`.
4. Omit the rate after one sample. After two samples with distinct `sampled_at_ms`, assert the rate `Δbytes/Δms` for a fixed fixture.
5. The baseline is cleared after disconnect/reconnect (no cross-session delta is generated on the next sample).
6. For each row in §2.2, assert the corresponding legacy element is absent: core path, helper status, update chip, routing preset, direct mode, TUN interface name, node_health, DNS, login item or fallback wording.
7. Navigation contains exactly four items and begins with “Dashboard”. Neither the source nor the navigation exposes the `Intent|Topology|Globe|…` features excluded by §5, item 3.
8. Render `Event::Notice` when it arrives, preserving the daemon’s text. Previously the UI buffered notices without displaying them.
9. Respect advertised capabilities: no inbound mode selector without `tun_mode`, no probe button without `probe`, and no traffic card without `stats`.
10. `scripts/guard.sh` prints **exactly one** I1 exemption (the timer in §4.1). The diff for `crates/xt-contract` and `crates/xt-ipc` must be **empty**. Changes under `crates/**` must fall within §3.3.
11. The interface **does not display any mode selector** (`run-mode-select` is gone), nor does it show the "Proxy Mode / Direct" text.
12. When `hello.capabilities` omits `tun_mode`, the main button is **disabled** and explains “The current daemon does not provide TUN mode (capability `tun_mode` not advertised)”. A fake client asserts that `mode` in `Connect` requests is **always `tun`**.
13. TUN Path (§3.3): daemon unit test asserts `Connect{mode: Tun}` is accepted and capability table contains `tun_mode`; UI large button is clickable. **Actual traffic takeover requires S6 on a physical Mac**; CI must not claim takeover verification.

**Requires the user’s physical Mac**: compare screenshots with the legacy dashboard and check the top bar in the actual macOS window. The release pipeline currently captures only Status and Settings at launch. Extend it to all four pages and check that the top bar is visible.

---

## 8. Non-Goals and Open Questions

**Original exclusions**
- Backend and contract changes under the original decision 5, including new commands, fields, events or advertised capabilities. See the later T2 decision below.
- Intent, topology, geography/globe and split-routing rule pages (decision 2);
- Update checks, new helper/TUN capabilities, remote subscription fetching and changes to the menu bar panel.
- Rebuilding Logs, Nodes or Subscriptions. Decision 3 called for retaining them.
- Modifying branch `xraytun3` or `xraytun3/**` (decision 4).

**Decisions on 2026-10-01**
- **Version = `1.2.0`** (§0).
- **Start Panel = Top bar connection panel + macOS menu bar tray, both retained** (§3, §3.1); tray remains unchanged in this version (only "Show main window / Quit").
- **Keep the existing v1 pages** without recreating the legacy versions: “no additional features required”. The logs page needs only the live stream and a level on each line (§6).
- **Use option C for sampling** (§4.1): put a single display timer in the UI and exempt only that line in `scripts/guard.sh`. T2 allows option D to be reconsidered (§4.1, §8.2).
- **Mode: Abandon direct connection and proxy, retain only TUN** (§3.3); the top of the dashboard is changed to **a single large start button** (§3.2), with only this start/stop control visible in full screen.
- **Enable TUN under T2** (§3.3): allow the backend change, remove the early rejection and advertise `Capability::TunMode`. Retain `RunMode::Proxy` and its data path for CI and `xt-cli`, while removing it from the product UI.

**Open decisions**
Option **A** for discovering the physical interface was approved and implemented on 2026-10-01 (§3.3, gap 1). Two questions remained:
2. **Should the sampling timer move from C to D?** (§4.1). Now that the release changes `xt-daemon`, it could sample once per second there, as the legacy app did, and avoid making a UI exception to I1. Keep **C** unless the user changes the decision.
3. **Should the menu bar show status and speed or offer connection controls?** (§3.1). The default is to keep “Show main window” and “Quit”. Adding controls requires shell changes in `apps/desktop/**`.

---

## 9. Implementation status on 2026-10-01

| Documented feature | Implementation | Evidence |
| --- | --- | --- |
| Dashboard rebuilt to match the legacy layout (status area / meta / traffic / banner / diagnostics) | `apps/ui/src/pages/Dashboard.tsx`, `components/notices.ts` | `tests/acceptance/truthfulness.test.tsx` (18 items) + `tests/acceptance/v12-dashboard.test.tsx` (6 items) |
| Large Start Button + Top Bar (No Mode Selector) | `components/startButton.ts`, `components/Topbar.tsx`, `styles.css` (Block 13, +503 lines) | `components/startButton.test.ts` (13 cases), `truthfulness.test.tsx`'s `tun_mode` gated cases |
| UI transfer rate calculation (option C) | The only sampling interval in `components/trafficRate.ts` + `store/daemon.ts` | `components/trafficRate.test.ts` (10 cases), `v12-dashboard.test.tsx`'s "output rate only after two samples / clear baseline on disconnect" case |
| guard's I1 narrow exemption | `scripts/guard.sh`'s `scan_code_exempt` + inline marker `GUARD-EXEMPT(I1-UI)` | `bash scripts/guard.sh` → `GUARD PASSED`, and **print the exemption row** (exactly one line) |
| TUN path opened (T2) | `crates/xt-daemon/src/lib.rs` (remove the early return and advertise `TunMode`) | `crates/xt-daemon/tests/e2e_real_xray.rs`: capability assertion + add §12.5 "`Connect(tun)` must be accepted" (CI compile and run) |
| Logs retain only two features | **Unchanged** `apps/ui/src/pages/Logs.tsx` (current status matches target scope exactly) | Reading of §6 |
| Intent/Topology still not implemented | No new pages added; navigation remains exactly 4 items | `v12-dashboard.test.tsx`'s source-level assertion (no intent/topology/globe files under `src/`) + `truthfulness.test.tsx`'s navigation ban |
| Physical uplink discovery (option A) | `xt-helperproto` (new command + version 2), `xt-helperd/dispatch.rs`, `xt-macosnet` (`discover_physical` public API + imp/stub), `xt-daemon/helper.rs`, `xt-daemon/flow.rs` | helperproto roundtrip test (new variant), Rust side compiled and tested by CI |

**Verification limits and deferred cleanup**
- S6 has yet to verify helper installation and rollback, utun takeover, routes and DNS on a physical Mac. This release can claim only that the daemon advertises the TUN path and accepts the request.
- The development machine runs a different OS. The team ran UI checks (`vitest`, `tsc --noEmit`, `vite build`) and `scripts/guard.sh` locally. CI builds and checks the Rust code on branch pushes (`xraytun-next-release.yml`).
- Physical uplink discovery implements option **A** (helper `DiscoverPhysical`, protocol version 1→2; daemon no longer hardcodes `en0`). The option C versus D decision for the network-speed timer remains open in §8.
- The new dashboard uses `topbarStatus.ts` and the top bar/dashboard components to render status labels. Keep the unused `components/StatusBadge.tsx` until a cleanup can also update the `badge--disconnected/connecting/…` styles in `styles.css` and their documentation in `docs/design/DESIGN-SYSTEM.md`.

### 9.1 Round 3 changes (2026-10-16): the subscription flow and three places where users could not tell where to go next

This round connected previously documented features that users could not reach and added a next step to two places where the UI left users stuck.

| Item | Implementation | Evidence (available locally or only in CI) |
| --- | --- | --- |
| Remote subscription fetching (first implemented in this round, after the original plan in §6) | `crates/xt-daemon/src/subs.rs` (`fetch_body` = **`/usr/bin/curl`** absolute path + argv; validation, redaction and a mode-0600 state file), `lib.rs`'s `add_subscription` / `refresh_subscription` / `record_subscription_error`, announce `Capability::SubscriptionFetch` | Rust: CI run `38885737929` (`be0beb6`) four jobs all green, including `clippy -D warnings` and `cargo test --workspace` |
| End-to-end subscription use cases (real HTTP + real curl, zero new dependencies) | `crates/xt-daemon/tests/e2e_real_xray.rs`: `start_subscription_server` (`std::net::TcpListener`), `ControlHarness` (runs only control plane, no real xray needed), `remote_subscription_add_list_and_refresh`, `remote_subscription_failure_never_leaks_the_url` | Same as above: CI compile and run |
| Settings page subscription section (Add/Refresh, still gated by capability) | `apps/ui/src/pages/Settings.tsx` (controls render only with `subscription_fetch`; error message **rendered inside the subscription card**) | `apps/ui/tests/acceptance/subscription.test.tsx` (4 items, passed through local `vitest`) |
| Equivalent CLI commands, including headless use | `crates/xt-cli/src/lib.rs`: `add-subscription`, `refresh-subscription` and the new `import-nodes <text-or-dash>` | Rust verified by CI; only the command shape and `guard.sh` were checked locally |
| Walkthrough finding 1: **nodes existed, but none was selected**. The disabled button said “No node selected” without telling the user where to go. | `components/startButton.ts` changes the eighth case to a clickable **Select node** button; “On the Nodes page, click ‘Set as current node’ on a row.” The `select` action in `Dashboard.tsx` opens Nodes. | `components/startButton.test.ts` and `tests/acceptance/node-import.test.tsx` distinguish this case from the enabled Start button after selection. |
| Walkthrough finding 2: the error from adding a subscription appeared at the top of Settings, far from the subscription card at the bottom. | `pages/Settings.tsx` routes errors by source. Subscription errors appear inside the card, with a single instance of the test ID visible at any time. | `tests/acceptance/subscription.test.tsx` (fourth case) |
| Walkthrough finding 3: Nodes did not say what to do with a subscription URL. | With `subscription_fetch` advertised, the import area in `pages/Nodes.tsx` directs users to enter the URL in Settings → Subscriptions. | Local `tsc --noEmit` and full `vitest` suite (92 passed, 1 skipped). |

**Verification status**: subscriptions are now implemented. Only the UI was verified locally. **CI is the sole check** for the Rust build and end-to-end behavior.
Only the user can verify helper authorization and `utun` takeover on a physical Mac, so the team still makes no claim about bypassing a firewall.

### 9.2 Round 4 changes (2026-10-16): fixes after an independent user walkthrough

After round 3, an independent reviewer in a fresh agent session read only the source code and release notes. The team reviewed all ten findings.
`docs/ux/USER-JOURNEY-REAL-PERSON.md` §7 records the outcomes. Six changes to **code or UI** follow, in order of severity.

| Change | Implementation | Criterion |
| --- | --- | --- |
| **Fixes "switching nodes while connected to TUN silently downgrades to SOCKS"**: The old path runs the proxy flow (`tun_fd: None`), but the state machine still uses `mode: Tun`, waiting for a `RoutesCommitted` that never arrives — the interface gets stuck on "Committing routes" while the local machine is actually on SOCKS, and the old utun/default route may still be active | `crates/xt-daemon/src/flow.rs` (`switch_needs_tun_flow` + `connect_flow` TUN branch: first `disconnect_flow()` then `connect_tun_flow(new node)`) | Pure function unit tests (three TUN branches true, Proxy/Disconnected false) |
| **Explain why the daemon is unreachable and show the log path.** The shell previously sent `LaunchReport` only to `eprintln`. | `apps/desktop/src/daemon_launch.rs` (`LaunchReport` / `Launch::report`), `lib.rs` (state, `daemon_launch_report` command and injection flag), `apps/ui/src/components/launchReport.ts`, `App.tsx` (one request for `code === 'io'`) | `src/components/launchReport.test.ts` (8 tests); `tests/acceptance/transport-diagnosis.test.tsx` (4: display, no command without the flag, no display without shell data, no display for non-I/O errors) |
| **Show where to find the original error**: the dashboard displays the daemon log path under the failure | `apps/ui/src/components/DaemonLogHint.tsx` + `Dashboard.tsx` | `tests/acceptance/error-next-step.test.tsx` |
| **Subscription errors in plain language**: 4xx/5xx attributed to HTTP by `--fail`; curl 6/7/28 with "Inference: check network first" + masked host | `crates/xt-daemon/src/subs.rs` (`--fail`, `network_hint`) | `network_hint` unit tests (including "22 must not be reported as a network issue") |
| **Uninstall scope matches the script exactly**: List three items verbatim + retained status directory | `apps/ui/src/pages/Settings.tsx` (`helper-uninstall-scope`) | Acceptance test assertions verify all four paths appear verbatim |
| **Include first-launch instructions in the DMG** (an unnotarized app can be blocked before startup, the first place users get stuck) | `docs/install/FIRST-LAUNCH.txt`, the release workflow’s DMG steps, README and the v1.2.2 notes | Documentation and workflow diff. There is **no** code acceptance check; Gatekeeper requires a physical Mac. |

### 9.3 Round 5 changes (2026-10-16): the user chose TUN as the only mode in the product

The user chose to “drop the SOCKS proxy and use TUN only.” This release updates **every way to start a connection**.
A previous bug switched from TUN to SOCKS when the user changed nodes: the interface said TUN while traffic went through a proxy.

| Entry point | Change | Acceptance check |
| --- | --- | --- |
| Settings | "Proxy Entry" card → "Local API" (`api-listen-card`); fields change from "SOCKS Listen Address" to "Local API Listen Address"; description explicitly states "This version only supports TUN; daemon no longer provides inbound SOCKS" | `tests/acceptance/tun-only.test.tsx` (entire text is identical, so that valid negative sentence won't be misjudged) |
| Settings capability row | Keep the daemon’s advertised capability text verbatim. Add “`proxy_mode` is reserved for CI end-to-end tests. TUN is the product’s only connection mode.” | Second test above; existing tests continue to assert the original text. |
| CLI | `xt-cli connect` Changed from `proxy` to `tun` (`CONNECT_MODE`) | `connect_uses_tun_because_the_product_is_tun_only` unit tests |
| Contract | Document that `RunMode::{Proxy,Tun}` and `Capability::ProxyMode` exist without exposing proxy as a product mode. | The comments document the decision for future maintainers. |
| Documentation | Add a sentence to the README and DMG instructions. ARCHITECTURE, TRUE-INFORMATION and IA record the change in their respective sections. | — |

**One local SOCKS port remains for measurements.** “Test latency” uses `xt_xrayconf::generate_probe` to start a loopback SOCKS listener for each node
at `listen: 127.0.0.1` and measure its TTFB. This release retains the **measurement path**.
Removing it would require another way to measure TTFB. A TUN probe requires root and the helper.

**Why the daemon still has its SOCKS data plane.** CI’s only end-to-end test proving that bytes cross the tunnel
uses that path (`crates/xt-daemon/tests/e2e_real_xray.rs`). TUN requires root and a privileged helper unavailable in CI.
The contract also requires the daemon to return `Unsupported` for unadvertised capabilities. Removing the data plane
would remove the evidence. The user chose TUN as the product’s only mode and kept the internal verification path. See the comments in
`crates/xt-contract/src/model.rs` and `crates/xt-daemon/src/flow.rs`.

### 9.4 Round 6: two TUN failures reported on a physical Mac (v1.2.4)

Clicking “Start” on a physical Mac produced `config_invalid` and `interface name must be utunN`.
The configuration itself was valid. The preflight could not work under macOS, and fixing it exposed a second failure. Details are in
`docs/release-notes/v1.2.4.md` and §9 of the walkthrough. Two lessons followed.

1. **A preflight must run under the conditions it claims to check.** `xray run -test` creates a real inbound (upstream `main/run.go` calls
   `startXray()` before checking `-test`). It needs a resource available only at process launch:
   the utun descriptor from the helper. TUN now skips this preflight and lets the core report configuration errors. See `crates/xt-daemon/src/flow.rs`,
   in `connect_tun_flow`.
2. **Descriptor handoff depends on `FD_CLOEXEC`.** Setting CLOEXEC on receipt prevents descriptor leaks,
   but it must be cleared before spawning the core. Otherwise the helper reports a successful handoff while the core finds no TUN device.
   `crates/xt-datapath/src/lib.rs` contains the implementation and a unit test for `clear_cloexec` using a real `pipe(2)`.
   The old repository documented the same problem. This time a report from a physical Mac exposed it again.

### 9.5 Round 7: a second Mac report led to a helper peer-validation fix (v1.2.5)

After installing v1.2.4, the user clicked “Start” and the daemon logged
`permission_denied: SecCodeCopyGuestWithAttributes failed (OSStatus -67049)`.
`-67049` means `errSecCSBadObjectFormat`. The helper failed while using the audit token to identify the peer’s SecCode,
before it could compare cdhashes. Three changes addressed this:

1. `crates/xt-helperd/src/trust.rs` now tries `SecCodeCreateWithAuditToken` first, as securityd does.
   It uses `SecCodeCopyGuestWithAttributes` for compatibility and tries the PID only as a last resort. Errors retain the original OSStatus.
2. Replace the single `kSecCodeInfoUnique` comparison with an intersection of the per-architecture `kSecCodeInfoCdHashes` sets.
   Selecting different slices of the same universal binary no longer causes a false rejection.
3. `apps/desktop/src/helper_install.rs` exposes `HelperStatus.update_available`. Settings adds an “Update helper” button.
   When an app upgrade leaves an installed helper that differs byte for byte from the bundled helper, the interface must say so.
   This prevents silently running an old helper with a new app.

**New test on a physical Mac**: copy the current test binary, ad-hoc sign the copy, run it as a child process and use an actual AF_UNIX socket with
`LOCAL_PEERTOKEN` to assert that the helper can identify an authorized peer and that their sets of cdhashes intersect. The old test only checked rejection of an untrusted peer,
so it could not prove the successful path. **The verification boundary still applies**: no run on a physical Mac has verified utun, routes or DNS in this version.
