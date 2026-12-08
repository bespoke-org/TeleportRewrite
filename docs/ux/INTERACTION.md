# Interaction specification: labels, behavior, and evidence for each state

> Owner: UX (task 3). This companion to `IA.md` gives the exact labels and actions for each state. All claims in the UI must follow from `crates/xt-contract`, specifically `ConnectionView`, `Event`, `ErrorBody`, or `DaemonHello` (I3).

## 0. General rules

| Invariant | What it requires of the UI |
| --- | --- |
| **I1. No timed waits.** | Only a request response or an event can advance state. Do not use `setTimeout`, `setInterval`, or polling. Tests can use `waitFor` and events. |
| **I2. No automatic fallback.** | Each intent takes one path. A failure ends it. Display the reason and stay in that state. Avoid claims about retries, automatic recovery, or selecting another node for the user. |
| **I3. Show only what the data supports.** | Every value traces to a field. Use “Not sampled,” “Unknown,” or “Not probed” when appropriate. Never substitute zero for a missing value. Display errors verbatim. |

Each entry follows this sequence:

```text
State and required field values → exact wording → behavior → counterexample
```

## 1. Connection lifecycle

### 1.0 State summary

`Stage` is a closed enum with four values. Use these exact labels.

| `ConnectionView.stage` | Badge | Connection controls | Other information |
| --- | --- | --- | --- |
| `disconnected` | **Disconnected** | Connect is available with a selected node (§1.1). Omit Disconnect. | Verbatim `last_error` if present |
| `connecting` | **Connecting** | Disable Connect and Disconnect. | `phase-label` and `phase-code` |
| `connected` | **Connected** | Offer Disconnect. | Optional elapsed time from `connected_since_ms` and actual `stats` |
| `disconnecting` | **Disconnecting** | Disable both buttons. | None |

Only `stage` determines the badge. The presence of `phase`, `last_error`, or `stats` does not change it. The contract ties `stage == Connected` to verified data-plane readiness (`00-CONTRACT-FREEZE.md` §4). In `awaiting_ready`, it is too early to display “Connected.” A failed connection has `disconnected` and `last_error`: keep the “Disconnected” badge and show the error separately. Never relabel `connecting` as “Retrying.”

### 1.1 `disconnected`

- **Evidence:** `stage === 'disconnected'` and `phase === undefined`.
- **Labels:** “Disconnected.” Look up `node_id` in `NodeView[]` and use its `name`, or show the ID if the entry is missing. For `node_id === undefined`, show “Not selected.”
- **Connect:** when `SettingsView.selected_node === undefined` and no current `node_id` exists, disable Connect and show “No node selected.” An unavailable action, including one with `last_error?.code === 'unsupported'`, should appear unavailable.
- **Action:** clicking Connect sends `Request::Connect{node_id, mode:'proxy'}` in this milestone. Wait for `Event::State{stage:'connecting'}` before changing the UI.
- **Counterexamples:** claiming success on click, accepting a click with no selected node only to fail, or requesting helper installation in this milestone, which has no helper.

### 1.2 `connecting`

When `stage === 'connecting'`, read the phase from `ConnectionView.phase`. For `phase === null`, show only “Connecting.” Otherwise use the following labels.

| `phase` | `phase-label` | `phase-code` | Meaning |
| --- | --- | --- | --- |
| `preparing_config` | **Generating configuration** | `preparing_config` | The core has yet to start. |
| `starting_core` | **Starting core process** | `starting_core` | The process is being launched. |
| `awaiting_ready` | **Waiting for the core to accept connections** | `awaiting_ready` | The core's readiness has yet to be established. |
| `committing_routes` | **Committing routes** | `committing_routes` | This phase belongs to TUN. Although unexpected in the proxy milestone, display it if reported. |

Disable both buttons. The contract has no disconnect transition from `Connecting`. It also has no estimated completion time or progress percentage. Labels such as “Almost done” and “Connected, optimizing” would overstate the evidence.

### 1.3 `connected`

- **Evidence and copy:** `stage === 'connected'` permits the “Connected” badge and “Disconnect” button.
- **Details:** show `datapath.pid`, `version`, `ready_at_ms`, and `connected_since_ms` only for populated fields. See §4 for `stats`.
- **Action:** Disconnect sends `Request::Disconnect`. Wait for an event advancing `stage` to `disconnecting`.
- **Counterexamples:** using an open SOCKS port alone as proof of connectivity or displaying claims such as “Protected” or “Secure” that have no contract field.

### 1.4 `disconnecting`

- **Evidence and copy:** `stage === 'disconnecting'` displays “Disconnecting” with both buttons disabled.
- **Action:** wait for `Event::State{stage:'disconnected'}`.
- **Counterexamples:** reporting disconnection before the event or claiming to restore network settings when the helper does no such work in this milestone.

## 2. Switching nodes

| Item | Specification |
| --- | --- |
| Evidence | `NodeView.id`, `NodeView.name`, `SettingsView.selected_node`, and, while connected, `Request::SwitchNode`. |
| Fixed explanation | **“Selecting a node uses it. If it fails, you’ll see the error. The app won’t automatically switch to another node.”** |
| Buttons | When disconnected, **Set as current node** sends `PatchSettings{selected_node}`. The contract returns `Conflict` for `switch_node` when disconnected. When connected, **Switch and use now** sends `Request::SwitchNode`. |
| Behavior | Each click expresses one intent. Show the new current node only when `Event::State{node_id}` reports its ID. On failure, display the actual ID and verbatim `last_error` and stay in the resulting state. |
| Prohibited | Automatically trying the next node, or claiming “Switched to the fastest node,” “Trying other nodes,” “Switched to a backup node,” or “Automatically selected the best node.” |

The original project recorded a total loss of connectivity after switching to a bad node (`08-failure-modes.md` §B H1). At the time it recovered by automatically switching back to the previous working node. The current contract removed that path (`ErrorCode` has no `Retry/Fallback`, see `00-CONTRACT-FREEZE.md` §6). Tell the user what happens so a terminal failure cannot be mistaken for a retry in progress.

## 3. Failures

Read connection errors from `ConnectionView.last_error: ErrorBody {code, message, detail?}`, subscription failures from `SubscriptionView.last_error`, probe failures from `ProbeResult.error`, and transport failures from the store's `transportError`.

Display `code` and `message` verbatim together in `data-testid="last-error"`. Line wrapping is allowed. Rewriting, translating, and summarizing the backend message are prohibited. The same rule applies to `ErrorCode::Unsupported`: show its explanation without promising future support.

A failure ends the intent. The user can initiate a new action. There is no automatic retry, node switch, or countdown. Avoid copy such as “Retry,” “Automatically retrying,” “Recovering automatically,” “Reconnecting automatically,” “Switched for you,” “Switched,” “Protected,” “Automatically completed,” “Restoring connection,” or “Will retry later.”

Show the error block only when `last_error !== undefined`. A `disconnected` stage alone does not establish a failure. The error block supplements the status badge (§1.0).

## 4. Missing and measured statistics

> If `stats === undefined` or `null`, show **Not sampled**. Never use a zero-byte value for a missing sample.

| Condition | Behavior |
| --- | --- |
| `hello.capabilities` omits `stats` | Omit the whole stats card. A “Not sampled” card would imply the capability exists. |
| `ConnectionView.stats: StatsView \| undefined` has no sample | `stats-uplink`, `stats-downlink`, and `stats-sampled-at` each display exactly “Not sampled.” Omit units, zeros, and empty progress bars. |
| A sample exists | Display the actual `stats.uplink_bytes` and `downlink_bytes` with appropriate units (B/KB/MB/GB), and format `sampled_at_ms` as local time. Preserve the measured values. |
| `stats != null` and both counts equal `0` | Display the measured **0 B**. Sampling succeeded and there was no traffic. |

Using `0 B`, `0 B/s`, or `0 bytes` for unknowns, retaining a stale frame, animating a fabricated rate, or labeling everything “No data” obscures the difference. As the comment in `crates/xt-contract/src/model.rs` explains, users read zero as evidence that no traffic flowed, even if the app simply has no measurement.

### 4.1 Latency

| Evidence | Exact display |
| --- | --- |
| `NodeView.probe === undefined` | **Not probed** |
| `NodeView.probe.ttfb_ms !== undefined` | **`<n> ms`**, using the measured integer |
| `NodeView.probe.error !== undefined` | Original `code` and `message` |

Do not use `0 ms` for an untested node or `-1 ms` for a failure. Color may accompany the required text.

## 5. Empty states

| Evidence | Exact copy | Next action and constraints |
| --- | --- | --- |
| No nodes in the list | **No nodes** | If `subscription_fetch` is advertised, point to Add in Settings → Subscriptions. Otherwise explain that the daemon supplies the catalog. Disable Connect and explain “No node selected.” Do not offer an Add action that returns `unsupported`. On September 29, 2026 the capability was absent. **October 16 update:** the daemon advertises it (`crates/xt-daemon/src/lib.rs:354`), Settings offers an input (`apps/ui/src/pages/Settings.tsx:317`), and Nodes includes directions (`Nodes.tsx:86-90`). |
| No log lines | **No logs** | No action. Avoid placeholder rows or a claim that everything is running normally. |
| Empty subscription list with `subscriptions` advertised | **No subscriptions** | Offer **Add subscription** only if `subscription_fetch` is advertised. Do not fabricate a subscription with zero nodes. |
| `hello === undefined` | **Unknown** for daemon version and PID | No action. Do not invent a version or report PID `0`. |

## 6. Prohibited wording

The following terms represent unsupported claims in rendered UI text. They may occur in tests and documentation.

| Wording | Reason |
| --- | --- |
| Retry / Auto-retry / Retrying | No retry request or `Retry` error code |
| Auto-recovery / Restoring connection / Automatic reconnection | No `Degraded/Fallback` state or watchdog in this milestone |
| Switched for you / Switched / Automatically selected / Automatically completed | Only a change in `node_id` establishes a switch |
| Protected / Secure protection / Traffic taken over | No protection field in the contract and no helper implementation in this milestone (I5) |
| Last resort / Fallback | I2 prohibits these mechanisms |
| Coming soon / Stay tuned | No basis for promising unimplemented capabilities |

The test scans the rendered tree's `textContent` for prohibited substrings. A separate regex checks zero-byte representations. Its negative lookbehind excludes values such as `10 B` and `1.0 B`. The Unicode escapes preserve the original localized byte unit.

```js
/(?<![\d.])0(?:\.0+)?\s*(?:B|B\/s|\u5b57\u8282|bytes?|KB|MB|GB)\b/
```

## 7. Assertions in `truthfulness.test.tsx`

| Section | Assertion |
| --- | --- |
| §1.2, connection phases | `stage='connecting'` disables Connect and displays the exact `phase-label` and `phase-code`. |
| §3, failure | When `last_error` exists, `last-error` contains its original `message` and `code`. |
| §4, missing sample | `stats == null` displays “Not sampled” and does not match the zero-byte regex. |
| §4, measured values | Changing injected `uplink_bytes` or `ttfb_ms` changes the displayed value. |
| §6, prohibited wording | The entire rendered tree passes the scan. A synthetic sample containing a prohibited term must fail, demonstrating that the check can detect it. |
| `IA.md` §0, rule B | If `capabilities` omits `probe`, `subscriptions`, or `stats`, omit its entry. Advertising `probe` must make the probe entry appear. |
| `IA.md` §5 | Exactly four navigation items. No entry for TUN, the helper, geography, or retry. |
