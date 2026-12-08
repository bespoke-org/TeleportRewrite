# XrayTun Next design system v1

> This document explains `apps/ui/src/styles.css` and defines the **class names** used by UI components.
> The authoritative sources are `crates/xt-contract/src/model.rs` (`Stage`, `ConnectPhase`,
> `LogLevel`, `NoticeSeverity`, `ErrorCode`) and §7 of `00-CONTRACT-FREEZE.md` (real data).
> If this document disagrees with either source, follow the code and frozen contract and correct this document.
>
> Scope: tokens, component specifications, state colors and corresponding contract values, class names, motion and accessibility.
> Light appearance, icon libraries, component frameworks and decorative visualizations are outside scope (see §9).

---

## 1. Design principles and how to test them

1. **Every status color makes a claim.** Each hue must have a corresponding field and condition in §4. Where a component has no such condition,
   use lighter and darker grays to show hierarchy. This applies I3 to color as well as text.
2. **Reserve green for `stage == connected`.** In proxy mode, this proves that the SOCKS endpoint accepts connections.
   Keep green off primary buttons, daemon connectivity indicators, successful probes, saved settings and nonempty lists.
3. **Distinguish unknown, zero and failure.** For `stats == null`, show “Not sampled” with no digits.
   A measured byte count of **zero** uses normal text color. An error uses `--state-error` (§4.5).
4. **Include a text equivalent for color.** Label badges and log levels, and include the `ErrorCode` when a probe fails.
   People viewing a grayscale screenshot or unable to distinguish the colors must have access to the same information.
5. **Limit decoration.** Omit shadows, gradients, animated corner radii, skeleton screens and invented progress percentages.
   Use the six font sizes, eight spacing steps and four corner radii specified below.

---

## 2. Design tokens

The values in `:root` in `styles.css` must match these tables exactly.

### 2.1 Surfaces and hierarchy

| Variable | Value | Purpose |
| --- | --- | --- |
| `--bg` | `#0e1320` | App main background |
| `--bg-sunken` | `#090d16` | Recessed areas such as log content, code blocks and unsampled placeholders |
| `--bg-chrome` | `#0b1018` | Fixed window chrome: left navigation |
| `--surface-1` | `#161d2c` | Level 1 surface: cards, list rows |
| `--surface-2` | `#1c2436` | Input fields, buttons and pill interiors |
| `--surface-hover` | `#1a2333` | hover |
| `--surface-active` | `#1b2740` | Selected/Pressed |

Use at most three surface colors on a page. Separate sections with whitespace and a subtle divider rather than a border around every block.

### 2.2 Borders

| Variable | Value | Purpose |
| --- | --- | --- |
| `--border` | `#263148` | **Decorative** dividers. The 3:1 requirement does not apply (measured contrast 1.19–1.49:1). |
| `--border-strong` | `#5c7290` | **Informative outlines** for buttons, fields, dropdowns and other focusable controls. Minimum measured contrast 3.02:1, meeting WCAG 1.4.11. |
| `--border-dashed` | `var(--tint-unknown-border)` | Dashed outline for unsampled or unknown values (≥3:1). The `.unknown` text uses `--state-unknown`. |

### 2.3 Text

| Variable | Value | Purpose | Worst-case contrast (`--surface-active`) |
| --- | --- | --- | --- |
| `--text` | `#e6ecf5` | Main text, measured values | 12.53:1 ✓ |
| `--text-dim` | `#a7b3c6` | Secondary text, field name, unit description | 7.02:1 ✓ |
| `--text-faint` | `#7f8fa6` | Metadata, footnotes, paths | 4.52:1 ✓ |
| `--on-accent` | `#06101f` | Text on the accent color | — |

All three text levels meet the 4.5:1 AA threshold for small text on each of the six backgrounds. See the contrast calculations below.

### 2.4 Interaction and Semantic Colors

| Variable | Value | Meaning | Required contract condition |
| --- | --- | --- | --- |
| `--accent` | `#4f8ef7` | Interaction emphasis (focus ring, primary button, clickable) | Independent of data; indicates "actionable" only |
| `--accent-hover` | `#6ba0ff` | Hover state | Same as above |
| `--state-idle` | `#8b98ab` | Neutral: Not connected | `ConnectionView.stage == "disconnected"` **and** `last_error == null` |
| `--state-progress` | `#4f8ef7` | In progress (same value as `--accent`, intentionally shared, no new color created) | `stage ∈ {"connecting","disconnecting"}` |
| `--state-connected` | `#34d399` | **Only this can be green** | `stage == "connected"` (and `mode` is explicit, see §4.3) |
| `--state-warning` | `#fbbf24` | Warning | `NoticeSeverity.warning` / `LogLevel.warn` / Explicit downgrade criteria listed in this document §4.4 |
| `--state-error` | `#f87171` | failed | `last_error != null` / `NoticeSeverity.error` / `LogLevel.error` |
| `--state-unknown` | `#a3a8cf` | **Not sampled/unknown** (independent hue: light purple, luminance ratio to neutral gray: 1.26) | `stats == null` or any `Option` field is `null` |

Six pairs of background and border tints for badges, notices and unknown-value placeholders:

| Status | `--tint-*-bg` | `--tint-*-border` | Text/Background | Background/Surface Ratio |
| --- | --- | --- | --- | --- |
| connected | `#12302a` | `#1f5545` | 7.37:1 ✓ | 1.19 |
| progress | `#14243a` | `#2a4d78` | 4.87:1 ✓ | 1.08 |
| error | `#2d171b` | `#5b2b33` | 6.07:1 ✓ | 1.00 |
| warning | `#2a2310` | `#57471f` | 9.34:1 ✓ | 1.08 |
| idle | `#1d2534` | `#3b4a63` | 5.25:1 ✓ | 1.10 |
| unknown | `#0d121c` | `#5f6b85` | 8.09:1 ✓ | 1.11 |

> A tint’s background deliberately has only 1.0–1.2 contrast against its surface. It gives a badge a slight visual boundary.
> The text, outline and hue convey the actual status. The background alone cannot distinguish states.

### 2.5 Spacing

| Variable | Value | Purpose |
| --- | --- | --- |
| `--sp-1` | `2px` | Icon-to-label spacing and vertical padding in pills |
| `--sp-2` | `4px` | Compact gap |
| `--sp-3` | `6px` | Inline gap, button padding |
| `--sp-4` | `8px` | Control padding, list row spacing |
| `--sp-5` | `12px` | Block padding |
| `--sp-6` | `16px` | Card padding, field spacing |
| `--sp-7` | `24px` | Between blocks |
| `--sp-8` | `32px` | Bottom page whitespace |
| `--gutter` | `20px` | Left and right margins (window-level constant, not included in the scale) |

### 2.6 Rounded Corners / Font Size / Font Weight / Line Height

| Variable | Value |
| --- | --- |
| `--radius-xs` | `3px` |
| `--radius` | `6px` |
| `--radius-lg` | `10px` |
| `--radius-pill` | `999px` |
| `--fs-2xs` | `10.5px` |
| `--fs-xs` | `11.5px` |
| `--fs-sm` | `12px` |
| `--fs-md` | `13px` (body baseline) |
| `--fs-lg` | `14px` |
| `--fs-xl` | `20px` (primary number) |
| `--fw-regular` / `--fw-medium` / `--fw-semibold` | `400` / `500` / `600` |
| `--lh-tight` / `--lh-ui` / `--lh-read` | `1.25` / `1.55` / `1.75` |
| `--font-ui` | `system-ui, -apple-system, "Segoe UI", "Noto Sans SC", sans-serif` |
| `--font-mono` | `ui-monospace, SFMono-Regular, Menlo, Consolas, monospace` |

### 2.7 Tabular digits

**Use tabular digits for all numbers.** Proportional digits change width as byte counts update and cause the line to shift.

```css
.mono, .num {
  font-variant-numeric: tabular-nums;
  font-feature-settings: "tnum" 1;
}
```

Apply this to the main `--fs-xl` statistic (`.stats__value`), `nodes__endpoint`, `probe`, `log-line__ts`,
timestamps and byte counts in `kv__value`, and `banner__time`. **Do not animate** font size: the changing digits should stay in place.
`.mono` selects a monospace typeface. `.num` keeps the body typeface and requests tabular digits.

### 2.8 Animations

| Variable | Value | Purpose |
| --- | --- | --- |
| `--dur-fast` | `120ms` | The only duration in use: hover and color or border changes |
| `--ease-out` | `cubic-bezier(0.2, 0, 0, 1)` | Entrance transitions |

> Define tokens for actual uses only.
> Add another duration or easing function when a component requires it.

Rules:
1. **Use `transition`. Do not use `setInterval`, `setTimeout` or `rAF` for animation** (I1). The UI guard scans for
   `setInterval(` and `setTimeout(`. Only `Event::State` advances the connection.
2. The only repeating animation is `xt-pulse` on `.badge--connecting .badge__dot` (1.4s, linear).
   The same badge always shows the “Connecting” text and current phase, so the pulse is never the sole progress indicator.
3. Do not transition `width/height/top/left`.
4. Disable the pulse and all transitions for `prefers-reduced-motion: reduce` (see the animation example below).

### 2.9 Focus

```css
--focus-ring: 0 0 0 2px var(--bg), 0 0 0 4px var(--accent);
```

All focusable elements use `:focus-visible { outline: none; box-shadow: var(--focus-ring) }`.
Two concentric rings ensure visibility on any background (outer ring `--accent` to `--surface-1` is 5.25:1).

---

## 3. Components

Each specification identifies the component’s classes, source fields, required wording and prohibited uses.
Trace **every visible fact** in the component to §4 or the mapping in `TRUE-INFORMATION.md`.

### 3.1 Stage Badges `badge` (stage × phase)

Structure:

```html
<span class="badge badge--connected">
  <span class="badge__dot" aria-hidden="true"></span>
  <span class="badge__label">Connected</span>
  <span class="badge__phase">…</span>          <!-- Only while connecting -->
  <span class="badge__code">core_exited_early</span> <!-- Only on failure -->
</span>
```

Class modifiers use the enum value serialized by serde in snake_case. Use the contract spelling directly.

| Class Name | Contract Condition | Color | Required Text |
| --- | --- | --- | --- |
| `.badge` (base state, no modifier) | `stage == null` (snapshot not yet arrived) | `--state-unknown` + dashed line | "Unknown" |
| `.badge--unknown` | Same (explicit notation) | `--state-unknown` + Dashed line | "Unknown" |
| `.badge--disconnected` | `stage == "disconnected"` | `--state-idle` | "Disconnected" |
| `.badge--connecting` | `stage == "connecting"` | `--state-progress` | "Connecting" + sub-phase |
| `.badge--connected` | `stage == "connected"` | `--state-connected` (**the only green**) | “Connected” |
| `.badge--disconnecting` | `stage == "disconnecting"` | `--state-progress` (hollow ring, see below) | "Disconnecting" |
| `.badge__phase--preparing_config` | `phase == "preparing_config"` | progress | "Generate configuration" |
| `.badge__phase--starting_core` | `phase == "starting_core"` | progress | "Start Core" |
| `.badge__phase--awaiting_ready` | `phase == "awaiting_ready"` | progress | "Waiting for ready" |
| `.badge__phase--committing_routes` | `phase == "committing_routes"` | progress | "Submit routes" |

Use shape as well as color to distinguish states:
* Base state or `unknown`: a rounded box with a dashed border distinguishes an unread state from a confirmed idle state.
* `connecting`: Solid circle + pulse;
* `disconnecting`: a **hollow ring** with no pulse. It shares the connecting hue, but its shape distinguishes teardown from startup.
* `connected`: Solid circle (green); `disconnected`: Hollow thin ring (gray).

**The base badge is unknown.** A neutral gray `idle` badge would imply that the daemon reported a disconnection when the UI has received no state.
A `.badge` with no modifier therefore uses the dashed unknown treatment.

**Prohibited**:
* Using green or `--state-connected` while `stage == "connecting"` would claim success before the connection completes.
* Do not place “Protected”, “Secure” or “Normal” next to `badge--connected`. `Connected` proves only that
  the data plane accepted a connection (the SOCKS port in proxy mode). It says nothing about where **system traffic** went.
* Hide `.badge__phase` whenever `stage != "connecting"`, even if `phase != null`. A phase belongs to the connecting state.
* This specification predates the helper. At this stage `committing_routes` could never be reported by the daemon (frozen contract §8).
  The stylesheet supports the enum value, but displaying that phase here would require fabricating it.

### 3.2 Status dot `badge__dot`

The dot is the graphical part of the badge. Place its text label beside it and bind both to the same state.
Do not use a standalone colored dot elsewhere to communicate connection state.

### 3.3 Statistics Card `stats` / `stats__item`

Structure:

```html
<section class="stats" aria-label="Measured traffic">      <!-- or .stats--unsampled -->
  <div class="stats__item">
    <div class="stats__label">Uplink</div>
    <div class="stats__value num">1.24</div>
    <div class="stats__unit">MiB</div>
  </div>
  …
  <div class="stats__sampled-at num">Sampled at 12:04:31</div>
</section>
```

Bindings for `ConnectionView.stats`:

| Visible Information | Contract Fields | Null Display |
| --- | --- | --- |
| Uplink bytes | `stats.uplink_bytes` | Apply `.stats--unsampled` to the **whole card** and show no number. |
| Downlink Bytes | `stats.downlink_bytes` | Same as above |
| Sampling Time | `stats.sampled_at_ms` | Same as above |

* Apply `.stats--unsampled` **only** when `stats == null`. Use a dashed border, `--state-unknown` and an
  `.unknown` label reading “Not sampled”. The original `__value` rule lists 0 / 0 B / -- / N/A as possible placeholders; the table above and §4.5 require no numbers for missing samples.
* When `stats != null`, zero is a **valid measurement**. Display `0` in `--text`, reserving `--state-unknown` for missing data.
* Display a rate in B/s **only after two `stats` samples with different `sampled_at_ms` values**.
  Omit the rate after one sample. A single measurement cannot establish 0 B/s.
* “Total” is a **derived value** equal to `uplink_bytes + downlink_bytes`. Both counts must come from the same frame
  (the same `StatsView`). Never label the sum “Saved”.

### 3.4 Node Row `nodes__row`

```html
<li class="nodes__row nodes__row--selected nodes__row--current"> … </li>
```

| Class Name | Contract Conditions | Visual |
| --- | --- | --- |
| `.nodes__row--selected` | `SettingsView.selected_node == NodeView.id` | Left 2px `--accent` colored bar (inset) |
| `.nodes__row--current` | `ConnectionView.node_id == NodeView.id` **and** `stage == "connected"` | Line end `.badge--connected`, green only at this location |

The selected row identifies the node for the next connection. The current row identifies the node connected now. Both conditions can be true or false independently.
A green indicator belongs only to the current node.

Inline elements: `nodes__name` (`NodeView.name`), `nodes__protocol` (`NodeView.protocol`),
`nodes__endpoint` (`NodeView.endpoint`, `.mono`), `nodes__meta` (protocol and subscription source),
`nodes__probe` (contains `.probe--*`),
`nodes__source--subscription|manual` (`NodeView.source.kind`) and `nodes__actions`.

### 3.5 Probe `probe`

| Class Name | Contract Conditions | Display |
| --- | --- | --- |
| `.probe--ok` | `NodeView.probe.ttfb_ms != null` | `NN ms` (`.mono`), **use `--text`, not green** |
| `.probe--fail` | `NodeView.probe.error != null` | `ErrorCode` Text + `--state-error` |
| `.probe--none` | `NodeView.probe == null` | `.unknown` with “Not probed”. Use `--` for a placeholder, never a latency number. |

`ProbeResult` guarantees that **exactly one** of `ttfb_ms` and `error` is `Some`. The UI must not treat the presence of either value as success.
If both are empty, the contract has been violated. Render `.probe--none` and log `internal`.

`.probe--ok` means **measured**. A response in 800 ms still uses `.probe--ok`.
Avoid red, yellow and green latency bands: the contract defines no thresholds for them.

### 3.6 Log Line `log-line`

| Class Name | Contract Condition | `log-line__level` Text |
| --- | --- | --- |
| `.log-line--error` | `LogLine.level == "error"` | "Error" |
| `.log-line--warn` | `level == "warn"` | "Warning" |
| `.log-line--info` | `level == "info"` | "Information" |
| `.log-line--debug` | `level == "debug"` | “Debug” |

Four columns: `log-line__ts` (`ts_ms`, `.mono`), `log-line__level` (text and color),
`log-line__target` (`target`) and `log-line__message` (`message`).
The level **must** include text; color alone is not permitted. An empty log list should display "No logs"; do not write "Everything is normal".

### 3.7 Notification Bar `banner` / Error Box `error-box`

| Class Name | Contract Conditions | Purpose |
| --- | --- | --- |
| `.banner--info` | `Notice.severity == "info"` | Neutral description |
| `.banner--warn` | `severity == "warning"` | Warning |
| `.banner--error` | `severity == "error"` | Error |
| `.banner__code` | `Notice.code` | Display the `ErrorCode` verbatim so the UX tests can assert it. |
| `.banner__message` | `Notice.message` | Display as-is, do not rewrite |
| `.banner__time` | `Notice.at_ms` | `.mono` Absolute timestamp |
| `.error-box` | `last_error != null` | Most recent real failure, `error-box__code` = `last_error.code` as-is, `error-box__message` = `last_error.message` as-is, `error-box__detail` optionally collapsible |

* Preserve `banner__message` verbatim. A canned message such as “Connection failed, please try again later”
  suggests retry behavior the contract does not provide.
* `last_error` and `stage` describe independent facts. Even after `stage == "connected"`, keep the historical failure visible in
  `error-box`. Do not change the `.badge--*` color to red.

### 3.8 Empty State `page__empty` / Unsampled `unknown`

```html
<div class="page__empty">
  <div class="page__empty-title">No nodes yet</div>
  <div class="page__empty-hint">Add a subscription in Settings or enter a node manually.</div>
</div>
```

* An empty state identifies **which collection is empty** and the **next action**. It cannot establish overall health or protection.
* An inline `.unknown` placeholder uses `--state-unknown` text, a dashed rounded border and a
  `--tint-unknown-bg` background. Use a label (“Not sampled”, “Unknown” or “Not probed”), optionally preceded by `—`.
  **Never put digits in `.unknown`.** Hue, border and wording distinguish it from a measured zero and from `--state-error`.

### 3.9 Shared containers

`card` / `card__title` / `card__body` form cards. Use `kv` / `kv__key` / `kv__value` for key-value pairs (e.g. daemon
version and PID), `row` / `row__label` / `row__value` for form rows, and `muted` for `--text-dim`.
Add `.mono` to timestamps and byte counts in `kv__value`. Read the daemon’s `pid` and `protocol_version`
from `DaemonHello`, never from hardcoded values.

### 3.10 Buttons and Inputs

`btn` / `btn--primary` / `btn--danger` / `btn--ghost`, `input`, `select`, `field` /
`field__label` / `field__hint` / `field__error`.
Use `btn--danger` for **destructive actions** such as disconnect or delete. Display failure messages in
`error-box` or `banner--error`.
Use `--text-faint` and `--border` for `:disabled` controls. Reserve green and red for their defined states.
After `PatchSettings`, render the **returned `SettingsView`**. Avoid optimistic updates.

---

## 4. Mapping status colors to contract values

The UX tests use these conditions. Every status color on screen must match a row in the tables below.

### 4.1 stage → badge color

| Contract Value (`ConnectionView.stage`) | class | Color Variable | Prerequisites for Appearance |
| --- | --- | --- | --- |
| *No `ConnectionView` received yet (no `stage` exists)* | `.badge` / `.badge--unknown` | `--state-unknown` + dashed line | Indicates "interface unknown" only, **do not** render as `disconnected` |
| `"disconnected"` | `.badge--disconnected` | `--state-idle` | No additional conditions |
| `"connecting"` | `.badge--connecting` | `--state-progress` | No additional conditions |
| `"connected"` | `.badge--connected` | `--state-connected` | No additional conditions (the stage itself is evidence) |
| `"disconnecting"` | `.badge--disconnecting` | `--state-progress` | No additional conditions |

### 4.2 Phase colors while connecting

| `phase` | class | color variable |
| --- | --- | --- |
| `"preparing_config"` | `.badge__phase--preparing_config` | `--state-progress` |
| `"starting_core"` | `.badge__phase--starting_core` | `--state-progress` |
| `"awaiting_ready"` | `.badge__phase--awaiting_ready` | `--state-progress` |
| `"committing_routes"` | `.badge__phase--committing_routes` | `--state-progress` (unreachable in this round, see §3.1) |
| `null` | Do not render `.badge__phase` | — |

### 4.3 What “Connected” means

When `stage == "connected"`, the allowed phrases are “Connected” and “Proxy endpoint reachable”.
**Prohibited**: "Protected", "Secure", "System traffic proxied", "TUN takeover", "Firewall takeover".
When this specification was written, only `RunMode::Proxy` with a SOCKS inbound was implemented. The helper was still pending. `Connected` proves only
that the SOCKS port accepts connections. It cannot establish that system traffic uses the proxy.
When `ConnectionView.mode == null`, omit the mode label. Unknown mode does not imply direct routing.

### 4.4 Error / Warning / Unknown Color

| Color Variable | Sole Allowed Criterion | Must Not Be Used For |
| --- | --- | --- |
| `--state-error` | `ConnectionView.last_error != null`, `NoticeSeverity == "error"`, `LogLevel == "error"`, `SubscriptionView.last_error != null`, `ProbeResult.error != null`, `field__error` (local validation failed) | Not connected (no error), slow probe, button hover |
| `--state-warning` | `NoticeSeverity == "warning"`, `LogLevel == "warn"`, or a gap in `Frame::Event.seq` | In-progress operations or slow probe results |
| `--state-unknown` | Any `Option` field is `null`: `stats`, `phase`, `mode`, `node_id`, `connected_since_ms`, `datapath.pid`, `datapath.version`, `datapath.ready_at_ms`, `NodeView.probe`, `SubscriptionView.fetched_at_ms` | Measured 0, empty list, empty string |
| `--state-connected` | Only `stage == "connected"` | daemon IPC is normal, settings saved, probe successful, list non-empty |
| `--state-progress` | Only `stage ∈ {"connecting","disconnecting"}` | Any completed action |

### 4.5 Measured zero, missing samples and failures

| Scenario | Contract | Visual | Content |
| --- | --- | --- | --- |
| Measured as 0 | `stats != null`, bytes as `0` | Normal text `--text`, solid boundary | `0 B` |
| Never sampled | `stats == null` | `--state-unknown` + dashed border + tint | "Not sampled" (**no number**) |
| Failure | `last_error != null` / `ProbeResult.error` | `--state-error` + `error-box` | `ErrorCode` + real message |

The three states have distinct classes and colors. The tests can assert that
`--state-idle`, `--state-unknown` and `--state-error` have distinct values in `:root`,
and that no CSS rule maps `.stats--unsampled` or `.unknown` to `--state-error` or `--state-connected`.

---

## 5. Class names for the UI

> Use classes from this list. Other class names have no defined styles.
> Follow block / block__element / block--modifier naming. Use the **contract enum value as the modifier suffix**,
> as in `badge--connected`, `log-line--warn` and `nodes__source--subscription`.

**Layout/Navigation**
`app` `app__nav` `app__nav-item` `app__nav-item--active` `app__main`

**Page**
`page` `page__title` `page__hint` `page__section` `page__section-title`
`page__empty` `page__empty-title` `page__empty-hint`

**General**
`card` `card__title` `card__body` `kv` `kv__key` `kv__value`
`row` `row__label` `row__value` `muted` `mono` `num` `unknown`

**Badge**
`badge` `badge__dot` `badge__label` `badge__phase` `badge__code`
`badge--unknown` `badge--disconnected` `badge--connecting` `badge--connected` `badge--disconnecting`
`badge__phase--preparing_config` `badge__phase--starting_core`
`badge__phase--awaiting_ready` `badge__phase--committing_routes`

**Button/Input**
`btn` `btn--primary` `btn--danger` `btn--ghost` `input` `select`
`field` `field__label` `field__hint` `field__error`

**Error/Notification**
`error-box` `error-box__code` `error-box__message` `error-box__detail`
`banner` `banner__severity` `banner__code` `banner__message` `banner__time`
`banner--info` `banner--warn` `banner--error`

**Dashboard**
`dashboard` `dashboard__grid` `stats` `stats__item` `stats__label` `stats__value`
`stats__unit` `stats__sampled-at` `stats--unsampled` `controls` `controls__note`

**Nodes**
`nodes` `nodes__list` `nodes__row` `nodes__row--selected` `nodes__row--current`
`nodes__name` `nodes__meta` `nodes__protocol` `nodes__endpoint` `nodes__source`
`nodes__source--subscription` `nodes__source--manual` `nodes__actions` `nodes__probe`
`probe` `probe--ok` `probe--fail` `probe--none`

**Logs**
`logs` `logs__list` `log-line` `log-line__ts` `log-line__level` `log-line__target`
`log-line__message` `log-line--error` `log-line--warn` `log-line--info` `log-line--debug`

**Settings**
`settings` `subs` `subs__list` `subs__row` `subs__url` `subs__meta`

**Accessibility Tools**
`sr-only`

---

## 6. Accessibility

* Include text on colored badges, log levels and notices (§3.1, §3.6, §3.7). They must remain legible in high-contrast grayscale.
* Use the same double `:focus-visible` ring on all focusable elements (§2.9).
* `--text-faint` is the lowest contrast text (4.52:1); any newly added "lighter" text is non-compliant.
* Announce status changes through a `.sr-only` node with `role="status"`. Take the announcement from the badge’s own text
  so that a color change is never the only sign of a state transition.
* For `prefers-reduced-motion: reduce`, disable `xt-pulse` and all transitions in the stylesheet.

---

## 7. Reproducing the contrast measurements

The measurements use WCAG relative luminance (`L = 0.2126R + 0.7152G + 0.0722B`, after linearizing the channels).
The script calculates contrast from the **actual token values**. To reproduce, run it under `/tmp` without adding it to the repository.

```bash
node -e '
const hex=h=>{h=h.replace("#","");return [0,2,4].map(i=>parseInt(h.slice(i,i+2),16)/255)};
const lin=c=>c<=0.03928?c/12.92:Math.pow((c+0.055)/1.055,2.4);
const L=h=>{const[r,g,b]=hex(h).map(lin);return 0.2126*r+0.7152*g+0.0722*b};
const R=(a,b)=>{let x=L(a),y=L(b);if(x<y)[x,y]=[y,x];return((x+0.05)/(y+0.05)).toFixed(2)};
for(const c of ["#e6ecf5","#a7b3c6","#7f8fa6","#8b98ab","#4f8ef7","#34d399","#fbbf24","#f87171","#a3a8cf","#5c7290"])
  console.log(c, "on s1", R(c,"#161d2c"), "on s2", R(c,"#1c2436"), "on active", R(c,"#1b2740"));
'
```

Across `--surface-1`, `--surface-2` and `--surface-active`, all three text levels and six status colors
meet 4.5:1. Control outlines meet WCAG 1.4.11’s 3:1 threshold, with a minimum measured contrast of 3.02:1.
The decorative `--border` conveys no information and is exempt.

---

## 8. CSS animation

```css
@keyframes xt-pulse { 50% { opacity: 0.35 } }
.badge--connecting .badge__dot { animation: xt-pulse 1.4s linear infinite }
@media (prefers-reduced-motion: reduce) {
  .badge--connecting .badge__dot { animation: none }
  *, *::before, *::after {
    transition-duration: 0.01ms !important;
    animation-duration: 0.01ms !important;
    animation-iteration-count: 1 !important;
  }
}
```

Only `Event::State` advances the connection state. A CSS animation may continue while a connection is starting,
but elapsed time can never cause the UI to declare that it has connected.

---

## 9. Exclusions

* **Light theme**: this version has no measured light palette. Omit the `prefers-color-scheme: light` branch until its colors have been checked.
* **Decoration**: shadows, gradients, blur, skeleton screens, invented progress percentages and animated icons have no backing contract field.
* **Topology map / Globe / Map / Geovisualization**: Frozen per §8, explicitly not implemented.
* **TUN and helper indicators**: the stylesheet covers `RunMode::Tun` and `CommittingRoutes`, but the implementation at the time of this specification
  had no helper. Showing either as an observed state would have fabricated it.
* **Icon library**: use text symbols such as “·” and “—” or other inline characters. No library dependency is required.

---

## 10. Acceptance Evidence and Unverified Items

### 10.1 Checks run and results recorded

| Check | Command (Working Directory) | Result |
| --- | --- | --- |
| Invariants | `bash scripts/guard.sh` (`xraytun-next/`) | **PASSED**: 0 violations, 0 warnings |
| TS type + bundling | `npm run build` (`xraytun-next/apps/ui/`, = `tsc --noEmit && vite build`) | **exit 0** |
| Application bundle | `./node_modules/.bin/vite build` (`apps/ui`, Vite 6.4.3) | 45 modules, with 16.91 kB of generated CSS in `index-*.css` |
| CSS syntax | `esbuild apps/ui/src/styles.css --outfile=/dev/null` | exit 0 |
| Class names | Script comparing the §5 list, `styles.css` and the UI’s `className` values | All 109 listed classes have styles. No unlisted CSS class and no missing UI class were found. |
| Tokens | Same script | All 64 tokens were defined and used. No references to undefined tokens. |
| State colors | Same script | `--state-idle/#8b98ab`, `--state-unknown/#a3a8cf` and `--state-error/#f87171` are distinct. Only `.badge--connected` uses `--state-connected`. None of `.unknown`, `.stats--unsampled` or `.probe--none` uses the error or connected color. |

> These results cover only the checks that were run.

### 10.2 Remaining verification

* **Browser screenshots are pending.** Review spacing, wrapping, long endpoints (`.nodes__endpoint` uses
  `overflow-wrap: anywhere`) and the fit of the four log columns in a narrow window once the UI is implemented.
* Contrast was calculated from solid token colors. This gives the same result for solid text, but does not account for gradients or transparency.
  The design uses no gradients.
* The TUN-specific `CommittingRoutes` style **has no real sample to verify**. The helper had not yet been implemented
  when this specification was written. The phase existed only in the contract type.
* Checking the actual effect of `prefers-reduced-motion` requires the corresponding system setting. No screenshot verification was performed.
