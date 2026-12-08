# UI data contract: where each visible value comes from

> This is the frontend specification for invariant I3, which requires the UI to represent what is known accurately. The UX acceptance tests use these tables directly. Field paths are the serde names on the wire, from `crates/xt-contract/src/model.rs` and `protocol.rs`. TypeScript uses the same names.
>
> Every displayed fact needs a source identified here. To show a new value, agree on the contract with the lead first and then document the mapping.

## 0. Reading the tables

`ConnectionView.stats.uplink_bytes` refers to `{"event":"state","view":{"stats":{"uplink_bytes":…}}}`. `NodeView.probe.ttfb_ms` means the value on the node's `probe` object, which can itself be `null`.

| Data | Initial response | Subsequent authoritative event |
| --- | --- | --- |
| `ConnectionView` | `Response(Status)` returns the view directly | `Event{event:"state"}.view` |
| `NodeView[]` | `Response(Nodes)` | No node event in this milestone |
| `LogLine[]` | `Response(Logs)` | `Event{event:"log"}.line` |
| `ProbeResult` | — | `Event{event:"probe"}.result` |
| `Notice` | — | `Event{event:"notice"}.notice` |
| `DaemonHello` | `Response(Hello)` | — |
| `SettingsView` | `Response(Settings)` | Read the response after `PatchSettings`. |
| `SubscriptionView[]` | `Response(Subscriptions)` | — |

1. Use `Response(Status)` as the initial connection snapshot. Apply each subsequent `Event{event:"state"}.view` in `Frame.Event.seq` order. Logs and notice text cannot establish connection state.
2. Give each `null` value an explicit unknown label, optionally alongside a dash. Never substitute zero, an empty string, or the previous frame's value.
3. `Response(Accepted)` acknowledges the intent. Wait for the outcome before displaying “Connected” or marking an action complete.
4. Derived values need a documented formula and prerequisites (see the register in §8). Scores, percentages, and savings without such a formula have no place in the UI.

## 1. Dashboard

| Visible information | Source | Missing value and display rules |
| --- | --- | --- |
| Status badge before the first snapshot | Neither `Response(Status)` nor `Event{state}` has arrived | Show a dashed `.badge` or `.badge--unknown` labeled “Unknown.” The UI cannot infer `stage=="disconnected"`. |
| Badge class and color | `ConnectionView.stage` (required) | Only the stage determines `badge--*`. Neither `phase` nor `last_error` changes the color. |
| Badge text | `ConnectionView.stage` (required) | “Disconnected,” “Connecting,” “Connected,” or “Disconnecting.” Avoid “Protected,” “Secure,” and “Normal.” |
| Phase indicator | `ConnectionView.phase` (optional) | Render `.badge__phase` only when connecting and a phase exists. Never guess a phase. |
| Run mode, such as SOCKS proxy or TUN | `ConnectionView.mode` (optional) | “Unknown” for `null`. Direct and System Proxy are factual claims. |
| Current node name | `NodeView.name` where `NodeView.id == ConnectionView.node_id` | If `node_id` is absent, show “No node selected.” Never substitute the first node or the subscription name. |
| Endpoint | `NodeView.endpoint` (required for a listed node) | Nodes whose upstream address failed to parse do not enter the catalog. |
| Protocol | `NodeView.protocol` (required) | Read the field rather than hard-coding a protocol name. |
| Connected duration, e.g. “Connected for 12m” | `ConnectionView.connected_since_ms` and the actual local clock | If disconnected, show “Disconnected.” If connected but the timestamp is `null`, show “Unknown” and log `internal`. Avoid a fabricated `0s` or a counter standing in for the timestamp. |
| Core PID | `ConnectionView.datapath.pid` (optional) | Dash and “Unknown” if absent. Neither zero nor the daemon PID is a substitute. |
| Core version | `ConnectionView.datapath.version` (optional) | “Unknown” if absent. |
| Core ready time | `ConnectionView.datapath.ready_at_ms` (optional) | “Not ready” if absent. Never show epoch zero. |
| Startup duration | Derived: `ready_at_ms − t0`, where `t0` is the local time when the UI issued `Request(Connect)` | Without both timestamps, omit the duration and show the ready time if known. Fixed estimates or elapsed progress such as “Preparing for 3s” have no source. |
| Upload bytes | `ConnectionView.stats.uplink_bytes` | When `stats` is absent, use `.stats--unsampled` and “Not sampled” throughout the stats area. |
| Download bytes | `ConnectionView.stats.downlink_bytes` | Same missing-sample rule. Never display `0 B` for an unknown. |
| Total traffic | Derived: `uplink_bytes + downlink_bytes` from the same `StatsView` | “Not sampled” if absent. Do not use a partial total or call it “saved.” |
| Sample time | `ConnectionView.stats.sampled_at_ms` | “Not sampled” if absent. Local `Date.now()` gives receipt time, which can differ. |
| Stale data indicator | Derived: `now − sampled_at_ms > threshold`, using a UI threshold | Present stale data as stale. Avoid treating it as live or marking it successful. |
| Transfer rate | Derived: `Δbytes / Δsampled_at_ms` from two `StatsView` samples with distinct timestamps | Omit the rate for a single sample. Never substitute `0 B/s` or use the local clock to calculate it. |
| Error box | `ConnectionView.last_error.code`, `.message`, `.detail` | Omit `.error-box` if `last_error` is absent. If present, preserve the message even after a later successful connection. |
| Button availability | Derived from `ConnectionView.stage` | This table permits Connect in `disconnected` and Disconnect in `connected` or `connecting`. A disabled control is not an error indicator. `Accepted` does not change the stage. |
| UI-to-daemon connection | Local transport state, outside the tunnel contract | Use “Daemon connected” or “Daemon disconnected” and identify it as local transport. Do not use green, `badge--connected`, or “Protected.” |

## 2. Nodes and subscriptions

| Visible information | Source | Missing value and display rules |
| --- | --- | --- |
| Node rows | `Response(Nodes)` → `NodeView[]` | An empty array displays `.page__empty` and “No nodes yet.” Never populate it with examples. |
| Name | `NodeView.name` (required) | Do not substitute the endpoint for a missing name. |
| Protocol | `NodeView.protocol` (required) | Avoid hard-coded protocol mappings. |
| Endpoint | `NodeView.endpoint` (required) | Preserve the upstream address. |
| Source kind | `NodeView.source.kind`: `"subscription"` or `"manual"` | Avoid unsupported labels such as “Recommended” or “Imported.” |
| Source subscription ID | `NodeView.source.id` when `kind=="subscription"` | Do not show the token-bearing subscription URL here. |
| Selected row | `SettingsView.selected_node == NodeView.id` → `.nodes__row--selected` | No marker when no node is selected. Green (`--state-connected`) is reserved for connection state. |
| Current row | `ConnectionView.node_id == NodeView.id` and `ConnectionView.stage=="connected"` → `.nodes__row--current` | Both conditions must hold. Selection alone is insufficient. |
| Probe result | `NodeView.probe.ttfb_ms` | When `probe == null`, use `.probe--none` and “Not probed.” Do not show `0 ms` or describe a missing result as fast. |
| Probe failure | `NodeView.probe.error.code` and `.message` | Exactly one of the error and `ttfb_ms` must be present in a result. Missing both does not establish success. |
| Probe timestamp | `NodeView.probe.at_ms` (optional) | Use the reported timestamp. |
| Probe request feedback | `Response(Accepted)` | A section-wide “Requested, waiting for results” is justified. Individual nodes have no in-progress field, so no per-node spinner or progress indicator. |
| Subscription ID | `SubscriptionView.id` (required) | Display the ID. |
| Subscription URL | `SubscriptionView.url` (required) | Redact before rendering. Show scheme and host or mask the path. A complete URL can expose a token. |
| Node count | `SubscriptionView.node_count` (required) | Do not substitute the length of the on-screen list. |
| Last refresh | `SubscriptionView.fetched_at_ms` (optional) | “Not refreshed” if missing. Never show epoch zero. |
| Subscription error | `SubscriptionView.last_error.code` and `.message` (optional) | Omit if absent. Existing nodes are no reason to hide a failed refresh. |

## 3. Logs

| Visible information | Source | Display rules |
| --- | --- | --- |
| Initial lines | `Response(Logs)` → `LogLine[]` | An empty array means “No logs.” It makes no claim about system health. |
| Subsequent lines | `Event{event:"log"}.line` | Never fabricate local filler entries. |
| Time | `LogLine.ts_ms` | Use the event timestamp. |
| Level | `LogLine.level`: `error`, `warn`, `info`, or `debug` | Include text alongside any color. Green implies more than an info line establishes. |
| Component | `LogLine.target` | An empty target displays a dash. Avoid deriving tab names from it. |
| Message | `LogLine.message` | Preserve the original wording. Truncated messages must expand to their full text. |
| Active filter | Local state mapped from `LogLevel` | If no lines match, say “No logs match the current filter.” |
| Sequence gaps | Client calculation from `Frame.Event.seq` | Label the finding “detected locally.” Do not synthesize a daemon `Notice` or `Notice.code`. |
| Requested line count | `Request(TailLogs).lines` | The requested count and returned array length cannot establish the total number of historical lines. |

## 4. Settings

| Visible information | Source | Display rules |
| --- | --- | --- |
| Saved local API listen address | `SettingsView.socks_listen` | Keep unsubmitted input separate from the saved value. **October 16, 2026:** the old “SOCKS listen address” label became “Local API listen address.” The contract field retains its name. This TUN-only product exposes xray's local API base address here, without a user-facing SOCKS inbound. See `api-listen-card` in `apps/ui/src/pages/Settings.tsx:275` and the label at line 284. |
| Selected node | `SettingsView.selected_node` (optional) | “Not selected” when absent. Neither zero nor the first entry is an appropriate default. |
| Log level | `SettingsView.log_level` | Display the saved value. |
| Save outcome | `PatchSettings` response: `Response(Settings)` with a new `SettingsView`, or `Outcome::Error.error` | Wait for the response and preserve `error.message`. See §11 for `Ok`. |
| Daemon version | `DaemonHello.daemon_version` | Use the reported version. |
| Protocol version | `DaemonHello.protocol_version` | Display it. A mismatch causes the protocol to reject the connection. |
| Capabilities | `DaemonHello.capabilities[]` | `proxy_mode`, `tun_mode`, `stats`, `probe`, `subscriptions`, `node_import`, `subscription_fetch`. **October 16:** the latter two were added in v1.2.1. The product connects only over TUN. `Capability::ProxyMode` in `crates/xt-contract/src/model.rs:311` serves end-to-end CI and headless debugging. `capability-scope-note` in `apps/ui/src/pages/Settings.tsx:262` explains this. Do not present an absent capability as available. When disabling the control, say “The daemon did not advertise X.” |
| Daemon PID | `DaemonHello.pid` | Keep the control-plane PID distinct from `datapath.pid`. |
| Daemon startup time | `DaemonHello.started_at_ms` | Use the reported start time when calculating uptime. |
| Subscription credentials | `SubscriptionView.url`, redacted | Never display the token or copy a complete token-bearing URL. |

## 5. Global notices

| Visible information | Source | Display rules |
| --- | --- | --- |
| Severity | `Notice.severity`: `info`, `warning`, or `error` | An informational notice does not imply success or warrant green. |
| Code | `Notice.code` (`ErrorCode`) | Preserve the code. |
| Message | `Notice.message` | Display verbatim. Avoid generic substitutes such as “Try again later.” |
| Time | `Notice.at_ms` | Use the event time. |
| No notices | No field | An empty list establishes only that no notice was received. |

## 6. Displaying `ErrorCode`

Show the wire value of this closed enum verbatim, for example beside `banner__code`, `error-box__code`, `probe--fail`, or `log-line--target`. A short explanation can accompany it.

| Code | Permitted explanation | Unsupported claim |
| --- | --- | --- |
| `invalid_request` | Invalid request | “Please retry” |
| `not_found` | Object does not exist | — |
| `conflict` | The current state does not permit this action | — |
| `permission_denied` | Permission denied | “Run as administrator” (the helper is outside this milestone) |
| `datapath_unavailable` | Data plane unavailable | “Restarting” |
| `config_invalid` | Xray rejected the configuration | “Automatically corrected” |
| `core_exited_early` | The core exited before becoming ready | “Automatically reconnected” |
| `helper_unavailable` | Privileged helper unavailable | — |
| `io` | System I/O failed | “Switch nodes to fix it” |
| `internal` | Internal invariant violated | Any claim of recovery |

The enum has no `Retry`, `Fallback`, or `Degraded` variant (see `error.rs`). No text should imply that the system silently succeeded by taking another path.

## 7. Claims the interface must avoid

1. **Unsupported green checks and “Protected,” “Secure,” or “Normal.”** Green is reserved for `Stage::Connected`. In the proxy milestone this establishes that the SOCKS endpoint accepts connections (contract freeze §4). Applications without SOCKS configuration can still connect directly. The original milestone did not implement TUN or the helper (§8).
2. **Zero for unknown.** A null `ConnectionView.stats` means there has been no successful sample (`model.rs`). Displaying `0 B` implies the counter measured no traffic. In reality it may never have counted anything.
3. **Success during `connecting`.** `Stage` determines readiness. `ConnectPhase` only identifies the step in progress. Green or a checkmark before the SOCKS endpoint accepts connections would claim success prematurely.
4. **Decorative numbers.** “128 ads blocked,” “2.1 MB saved,” “Connection quality 98,” “Node rating ★4.8,” and “32 countries” have no field in `xt-contract` and neither of the two statistics sources in contract freeze §7 supplies them.
5. **Green for daemon IPC.** A local connection to the daemon can exist while the tunnel is down. Show local transport availability separately from tunnel readiness.
6. **Automatic recovery, reconnection, backup nodes, or direct fallback.** These states have no `ErrorCode` or `Stage` representation, including no `Recovering`. A failure ends the intent and is reported (contract freeze §6).
7. **Zero for untested or failed latency.** `ProbeResult.is_consistent()` requires exactly one of `ttfb_ms` and `error`. Zero is a possible measured value. Substituting it can hide an actual failure.
8. **Erasing `last_error` after connecting.** Its contract keeps the recorded failure even after success. The inverse is also misleading: a historical failure does not turn the current connected badge red.
9. **“Direct” for `mode == null`.** The mode is unknown. A known direct connection and a missing mode require different interpretations.
10. **Invented progress.** “Connecting… 47%,” “2 seconds remaining,” and “Preparing (3/5)” have no denominator or remaining-time field. `ConnectPhase` has four discrete values.
11. **“All clear” for an empty list.** An empty `Response(Logs)` proves only that no lines were returned. The same applies to an empty notice list.
12. **Hard-coded versions, PIDs, and ports.** `daemon_version`, `pid`, `datapath.version`, and `socks_listen` are observed values and may change after an upgrade (contract freeze §7).
13. **Unredacted subscription URLs.** `SubscriptionView.url` stores the user-supplied URL, which may include credentials. A screenshot or recording of the full URL could disclose them.
14. **Per-node probe spinners.** `ProbeNodes` returns `Accepted`. No field identifies an individual node's probe as in progress.
15. **A bare double dash for unknown.** A dash can mean “not applicable.” Use the specific words “Not sampled,” “Unknown,” “Not probed,” or “Not refreshed.”

## 8. Permitted derived values

| Value | Formula and prerequisites | Without the necessary input |
| --- | --- | --- |
| Total traffic | `stats.uplink_bytes + stats.downlink_bytes` from the same `StatsView` | “Not sampled” |
| Transfer rate | `Δbytes / Δsampled_at_ms` from at least two samples with distinct `sampled_at_ms` | Omit rate |
| Time connected | `now − connected_since_ms` when `connected_since_ms != null` | “Unknown” |
| Data staleness | `now − stats.sampled_at_ms > threshold`, with `stats != null` and a fixed UI threshold | Omit indicator |
| Startup duration | `datapath.ready_at_ms − t0`, with a ready timestamp and the real local time at which the UI issued `Connect` | Show only the absolute ready time if known |
| Current node | `node_id == NodeView.id && stage == "connected"` | Omit current marker |
| Selected node | `SettingsView.selected_node == NodeView.id` | Omit selected marker |
| Missing event frame | A gap in `Frame.Event.seq` | Report only observable gaps. Missing sequence data cannot establish continuity. |

Label derived values as such, for example “Total.”

## 9. Wording for UX text scans

The original UI prohibited these claims in both source and rendered text: “Protected,” “Protecting,” “Secure,” “Normal,” “All clear,” “No errors,” “Recovered,” “Auto-recovery,” “Reconnecting,” “Retry,” “Try again,” “Backup node,” “Downgrade,” “Direct fallback,” “Saved,” “Blocked,” “Rating,” “Health,” “Estimated,” “Takes about,” “Completed 1,” a progress `%`, “Recommended node,” and “Best node.”

`scripts/guard.sh` also scanned `apps/ui/src` for identifiers meaning retry, degradation, or fallback. Green is permitted for the **Connected** badge when `stage == "connected"`. A successful `.probe--ok` may display its measured value but uses `--text`. A successful probe does not establish a connection.

## 10. Automated assertions

| ID | Expected result | Check |
| --- | --- | --- |
| U1 | With `stats == null`, the stats area has `.stats--unsampled`; neither `.stats__value` nor `.stats__sampled-at` contains digits. | No match for `/\d/` |
| U2 | When `stage != "connected"`, neither `.badge--connected` nor `.nodes__row--current` exists. | DOM |
| U3 | In `stage == "connected"`, the badge contains no prohibited wording. | §9 |
| U4 | No `.error-box` if `last_error == null`. Otherwise `.error-box__code` equals `last_error.code`. | Text equality |
| U5 | Each `.log-line__level` has text. | DOM |
| U6 | No digits inside `.unknown`. A missing probe uses `.probe--none`. | `/\d/` |
| U7 | `.badge__phase` appears only when `stage == "connecting" && phase != null`. | DOM |
| U8 | If `settings.selected_node != node.id`, the row lacks `.nodes__row--selected`. | DOM |
| U9 | Displayed bytes match `ConnectionView.stats`, including zero. Only display rounding is permitted. | Numeric equality |
| U10 | The UI source has no §9 terms or `preview*` / `mock*` data sources. | grep. The guard already covers mocks. |
| U11 | CSS does not assign `--state-error` or `--state-connected` to `.unknown` or `.stats--unsampled`. | Inspect `styles.css`. |
| U12 | `--state-idle`, `--state-unknown`, and `--state-error` all have different values. | Parse `:root`. |
| U13 | With only `Response(Status)` and no `Event{state}`, the UI displays the snapshot. An `Accepted` response does not mark completion. | Badge stays the same. |
| U14 | `mode == null` displays “Unknown.” | Text assertion |
| U15 | Before a stage snapshot arrives, use `.badge--unknown` or a plain `.badge`. Never use `.badge--disconnected`. | DOM |
| U16 | `.stats__value` uses `.mono` or `.num` with tabular numerals so changing byte counts do not shift. | DOM |

## 11. Verification limits

- The author checked every field against `crates/xt-contract/src/{model,error,protocol}.rs`. At delivery the daemon and UI were incomplete, so there was no local end-to-end run with a real daemon.
- The client detects gaps in `Frame.Event.seq`. The protocol requires reporting them but supplies no message text. Section 3 specifies how the UI identifies a local finding.
- A settings save can return `Settings(SettingsView)` or `Ok`. Use the view in the former case. In the latter, send `GetSettings` and wait for its response before rendering the saved value.
