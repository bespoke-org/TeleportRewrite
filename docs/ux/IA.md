# XrayTun Next information architecture

> Owner: UX (task 3). The first end-to-end milestone covers connecting, disconnecting, switching nodes, measuring real traffic in proxy mode, and displaying the results (`00-CONTRACT-FREEZE.md` §8). The contract in `crates/xt-contract/` defines the facts. This document specifies where each one appears. Every item in the UI must have a corresponding contract field, request, or event. Section 5 lists the exclusions.

> **October 1, 2026 update (T2).** The user chose TUN as the only product connection mode. These changes supersede the original design recorded below:
>
> 1. v1.2.0 implements the global top bar in `apps/ui/src/components/Topbar.tsx`. It displays status only. The single Start/Stop button sits at the top of the dashboard.
> 2. The first navigation item was renamed from Status to **Dashboard** (`apps/ui/src/App.tsx:17`), as specified in §§1–2.
> 3. There is no mode selector (`run-mode-select`). `Connect` always sends `mode: 'tun'` (`apps/ui/src/pages/Dashboard.tsx:122`). For `Capability::TunMode`, rule B now controls whether the Start button is enabled. If the daemon omits the capability, the button stays disabled and explains why. This updates the `tun_mode` row in §0 and the mode-switching row in §5. TUN takeover still awaits S6 acceptance on a physical Mac.

## 0. Navigation and capabilities

**Rule A. Every entry needs both a contract and a working implementation.**

1. Which real field, `Request`, or `Event` in `xt-contract` answers the question behind this entry?
2. Does the corresponding implementation exist in `crates/*`, and does `DaemonHello.capabilities` include the capability?

An entry that opens an empty page or accepts a click without doing anything misrepresents the product (I3). Omit it from navigation.

**Rule B (added by the lead, `00-CONTRACT-FREEZE.md` §3.1). The daemon's capability advertisement governs visibility.**

| Evidence | UI behavior |
| --- | --- |
| `hello.capabilities` includes the capability | Show its entry so users can find it. |
| `hello` arrived and `capabilities` omits the capability | Omit the entry. Rendering it would offer an action that returns `unsupported`. |
| `hello === null` | The handshake is pending. Withhold the entry until the daemon identifies its capabilities. |

The original design listed five capabilities. The table includes subsequent updates.

| Capability | Control | Advertised? |
| --- | --- | --- |
| `proxy_mode` | Originally Connect/Disconnect in the dashboard and top bar. **October 16:** the product offers only TUN. Its single dashboard button is gated by `tun_mode`. The top bar only shows status (`apps/ui/src/components/Topbar.tsx`). Proxy remains available for end-to-end CI and headless debugging. See `Capability::ProxyMode` in `crates/xt-contract/src/model.rs:311` and `capability-scope-note` in `apps/ui/src/pages/Settings.tsx:262`. | Yes, both at the September 29 milestone and after removal of the product entry. |
| `stats` | Uploaded and downloaded byte counts | Yes |
| `probe` | **Probe** on the Nodes page | Yes. The milestone includes `xt-probe`. |
| `subscriptions` | Read-only subscription list in Settings, including its empty state, `node_count`, and `last_error`. **October 16:** this capability governs reads only. | Yes, for local subscription file parsing, as agreed with the lead. |
| `subscription_fetch` | **Add subscription** and **Refresh** (`AddSubscription`, `RefreshSubscription`) | **September 29:** no. The lead deferred remote fetching, so the URL field and Refresh button were absent. **October 16:** yes (`crates/xt-daemon/src/lib.rs:354`). See the gate in `apps/ui/src/pages/Settings.tsx:171`, input at line 317, and Refresh at line 376. |
| `tun_mode` | Large Start/Stop button at the top of the dashboard | Yes, since October 1 (T2). An absent capability disables the button with an explanation. There is no mode selector. |

The four top-level entries are page containers. Logs and Settings are always available on the daemon control plane. The contract defines no `logs` or `settings` capability bits. The September 29 design gated individual controls (Connect, mode selection, probing, subscriptions, and statistics) while keeping the corresponding pages available. On October 16, TUN became the only product mode, so `tun_mode` controls Start/Stop, mode selection disappeared, and `proxy_mode` was retained for CI. The lead was informed of this interpretation. A decision to gate entire pages would require updating this specification before changing the tests.

## 1. Page hierarchy

```text
Global top bar (visible on every page)
  Connection badge  ← ConnectionView.stage
  Current node      ← ConnectionView.node_id → NodeView.name
  October 16: status only. Start/Stop is on the dashboard (Topbar.tsx).

Sidebar          Page content
  Dashboard
  Nodes
  Logs
  Settings         └─ Subscription management

Global transport error on any page ← transportError(code + message)
```

These are the four top-level pages. Section 6 compares them with the original eight-item navigation.

## 2. What each page answers

| Page and user question | Immediately visible | Secondary | Contract | Capabilities |
| --- | --- | --- | --- | --- |
| **Dashboard** — Am I connected, through which node, and with how much traffic? Why did the last connection fail? | `stage` badge, `phase` while connecting, node name from `node_id`, Connect/Disconnect and its availability, `stats.uplink_bytes` and `downlink_bytes` or “Not sampled,” verbatim `last_error` | `datapath.pid`, `version`, `ready_at_ms`, `stats.sampled_at_ms` | `Event::State{view: ConnectionView}`, `Request::Status` | Originally `proxy_mode` for connections. **October 16:** `tun_mode` controls the dashboard button. Proxy remains for CI and headless debugging (`crates/xt-contract/src/model.rs:311`). `stats` controls byte counts. |
| **Nodes** — Which nodes exist, which have been tested, how fast are they, and which do I want to use? | Each row shows `name`, `protocol`, `endpoint`, `source`, and `probe.ttfb_ms`, `probe.error`, or “Not probed.” Each has a select-and-use action. Fixed copy explains that selecting a node uses it and failure never selects another node automatically. | User-initiated `Request::ProbeNodes` | `Request::ListNodes` → `NodeView[]`, `Event::Probe{result}` | `subscriptions` for the catalog, `probe` for the button |
| **Logs** — What happened and exactly why did it fail? | Last N actual lines with `ts_ms`, `level`, `target`, and `message` | Earlier lines | `Request::TailLogs{n}` → `LogLine[]`, `Event::Log{line}` | Always available |
| **Settings** — Which daemon is running? What are the local API address, log level, and subscription sources? | `DaemonHello.daemon_version` and `pid` or “Unknown” before hello, `SettingsView.socks_listen`, `SettingsView.log_level`. **October 16:** the **Local API listen address** field supplies the local API address for the TUN-only product. It exposes no SOCKS inbound. See the Local API card in `apps/ui/src/pages/Settings.tsx`. | Subscription management: `SubscriptionView.url`, `node_count`, `fetched_at_ms`, `last_error`, `AddSubscription`, `RefreshSubscription`. Original transport error text. | `Request::Hello` → `Response::Hello`, `GetSettings`, `PatchSettings`, `ListSubscriptions`, `AddSubscription`, `RefreshSubscription` | `subscriptions` for the subscription section |

### 2.1 Why the status bar is global

“Am I connected?” is the most common question when opening the app. The earlier audit (`UX-AND-HABITS.md` §2) describes opening to the dashboard (T1) and switching nodes in two steps (T2). The original design put status and Connect/Disconnect in the global bar so they were available from any page.

That design knowingly duplicated Disconnect on the dashboard, a problem observed in `IA-AND-OVERBUILD.md` §2.2. It required both buttons to use the same `stage` and the same enablement rules (`INTERACTION.md` §1). The October 1 update above records the eventual single-button design.

## 3. Primary and secondary information

First ask whether someone needs the information at a glance when something breaks. Users often open the app precisely then (`05-ui-spec.md` §1). Then ask whether this is a one-time setting that can live one level deeper.

| Information | Placement | Reason |
| --- | --- | --- |
| `stage`, `phase`, `last_error` | Primary, in the top bar or dashboard | First facts needed during failure |
| Upload/download bytes or “Not sampled” | Primary | Answers whether traffic is flowing (I3) |
| Current node | Primary | Identifies the current route |
| Per-node TTFB or failure reason | Primary on Nodes | Informs selection |
| `datapath.pid`, `version`, `ready_at_ms` | Secondary | Troubleshooting details, all `Option` fields |
| `stats.sampled_at_ms` | Secondary | Indicates how recent a displayed count is |
| `socks_listen`, `log_level` | Primary within Settings | One-time choices on a secondary page |
| Subscription management and `last_error` | Secondary section of Settings | Infrequent use. The empty Nodes page needs a direct route there (§4). |

## 4. Empty states and first run

An empty state should identify the next action available to the user. For exact wording, see `INTERACTION.md` §5.

| Condition | Display and next action | Avoid |
| --- | --- | --- |
| `nodes.length === 0` | “No nodes.” Link directly to the add action in **Settings → Subscriptions** only if `subscription_fetch` is advertised. | Enabling Connect without a node, or offering Add when it would return `unsupported`. Disable Connect and explain why. |
| `logs.length === 0` | “No logs.” | Fabricated placeholder rows |
| `subscriptions.length === 0` and `subscriptions` advertised | “No subscriptions.” Offer Add only if `subscription_fetch` is advertised. | A fake subscription with zero nodes |
| `hello === null` | Show “Unknown” for daemon version and PID. | An invented version or PID 0 |

The original product left users on an empty dashboard to guess that they needed to visit Nodes first (`UX-AND-HABITS.md` §2, T1). The intended first-run route is **open → empty dashboard → Settings/Subscriptions in one click → add and fetch → select a node on Nodes → connect**. The empty state should go straight to the subscription section.

On September 29 the daemon did not advertise `subscription_fetch`, so the route could not be completed in the UI. Nodes could come only from the daemon's subscription file. **October 16 update:** the daemon now advertises fetching (`crates/xt-daemon/src/lib.rs:354`), Settings has the URL input (`Settings.tsx:317`), and Nodes explains where to find it (`apps/ui/src/pages/Nodes.tsx:86-90`).

## 5. Entries excluded from navigation

| Entry | Contract and implementation | Automated check |
| --- | --- | --- |
| TUN mode selector | `RunMode::Tun` exists. Since T2 on October 1, the daemon advertises `Capability::TunMode` and the product offers only TUN. S6 hardware acceptance is outstanding. | No `run-mode-select`, exactly four navigation items |
| Privileged helper or authorization status | `ErrorCode::HelperUnavailable` exists. **October 1:** the release contains `xt-helperd` and enables the TUN path. Installation, rollback, and takeover await S6. | No helper entry in this version's navigation |
| Automatic reconnection or recovery | No `Retry`, `Fallback`, or `Degraded` in the contract or a backend fallback path (I2). | Scan copy against `INTERACTION.md` §6 |
| Geography, topology, globe | No geographic fields or connection list. Outside scope (§8). | Exactly four navigation items |
| Audit upload, accounts | Outside the contract and milestone. | Exactly four navigation items |
| Retry or automatic node switch | No retry request. A failed switch ends the intent (I2). | Scan prohibited copy and confirm no Retry button |
| Probe when `probe` is absent | `Request::ProbeNodes` exists. The daemon determines availability. | No `probe-button` |
| Read-only subscriptions when `subscriptions` is absent | `ListSubscriptions` exists. The daemon determines availability. | No `subscriptions-section` |
| Subscription writes when `subscription_fetch` is absent | `AddSubscription` and `RefreshSubscription` exist. Initially deferred. **October 16:** implemented and advertised in `crates/xt-daemon/src/lib.rs:354`. | No `add-subscription-button`, `refresh-subscription-button`, or `subscription-url-input` |
| Statistics when `stats` is absent | `StatsView` exists. The daemon determines availability. | No stats card |

Subscriptions populate the node catalog (`xt-nodes` consumes `xt-subs`). They usually need configuring only once, so they live within Settings. This adds a level compared with v0.9.2. The direct link from the empty Nodes page compensates for that extra level. A missing link should be reported as a defect.

The separate read and write capabilities matter here. On September 29 only `subscriptions` was advertised (local file parsing and listing). There was a read-only section, no Add button, and no way to import a new subscription through the UI. **October 16:** the daemon advertises both read and HTTP/HTTPS fetch capabilities, including `Capability::SubscriptionFetch` at `crates/xt-daemon/src/lib.rs:354`. The write controls appear when `capabilities` allows them (`apps/ui/src/pages/Settings.tsx:171`).

## 6. Changes from v0.9.2

| v0.9.2 | This milestone | Reason |
| --- | --- | --- |
| Eight entries: Dashboard, Nodes, Subscriptions, Rules, Topology, Location, Logs, Settings | Four: Dashboard, Nodes, Logs, Settings | Rules, topology, and location have no corresponding contract fields. Subscriptions moved into Settings. The old audit found four unrelated functions on the Topology page (`IA-AND-OVERBUILD.md` §2.2). |
| Three-way segmented control for Direct, System Proxy, and TUN | **October 1 (T2):** TUN only, with `tun_mode` gating Start | Contract modes are `RunMode::{Proxy,Tun}`. The product offers TUN and, at this point, retains proxy for CI and `xt-cli`. The daemon advertises availability. |
| Intermediate connection states could appear as connected | Render `stage` and `phase` using the exact labels in `INTERACTION.md` §1. | Claiming success early undermines trust (`05-ui-spec.md` §1). |
| Missing latency could read `0 ms` or `-1 ms` | “Not probed” | See `05-ui-spec.md` §5. Exactly one field in `ProbeResult` is `Some` (`model.rs`). |

## 7. Acceptance checks

`apps/ui/tests/acceptance/truthfulness.test.tsx` checks the following claims:

1. Navigation has exactly `nav-dashboard`, `nav-nodes`, `nav-logs`, and `nav-settings`.
2. No page contains a prohibited claim (§5, `INTERACTION.md` §6).
3. `stats == null` displays “Not sampled,” with no form of `0 B` standing in for missing data (§3, `INTERACTION.md` §4).
4. Changing an injected byte count or latency changes the displayed value accordingly.
5. Every reachable page has a meaningful empty state (§4).
6. Test rule B (§0) with capabilities both present and absent. Check `probe`, `subscriptions`, `stats`, and `tun_mode`, including positive controls for `probe`, `subscriptions`, and `tun_mode`. Before the handshake (`hello === null`), withhold gated entries. **October 1 update (T2):** `tun_mode` gates the enabled state of the large Start button. If absent, the disabled button explains “The current daemon does not provide TUN mode.” If present, Start is available. Neither case renders `run-mode-select` (`truthfulness.test.tsx:464-492`).

## 8. Outstanding checks at the time of writing

1. The hierarchy in §§1–2 was a design proposal against the UI team's DOM contract (`data-testid`). At the time, `apps/ui/src/**` had yet to be written. It needed both tests and inspection of `App.tsx` after implementation.
2. The direct link from an empty Nodes page to Subscriptions (§4) still needed verification. If missing, record it as an information-architecture gap.
3. Tests for `INTERACTION.md` §1 only indirectly covered the original requirement that two Disconnect buttons share a stage. If only one button appears, the two-button requirement is inapplicable and needs a manual check.
