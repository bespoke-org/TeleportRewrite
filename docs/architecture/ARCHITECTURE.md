# xraytun v1 architecture and design rationale

> Why is the system organized this way?
>
> The code and `docs/verification/` document what was built. `00-CONTRACT-FREEZE.md` and `crates/xt-contract/` define the fields. This document starts from the constraints, derives the boundaries and records the alternatives and costs.
>
> Each section covers observations, alternatives, decisions, costs and acceptance criteria. Read the tables for decisions and the rejected alternatives to challenge them.
>
> Evidence follows the previous repository's conventions: ✅ means a local run with recorded command and output; 📄 means a document or commit supports the claim; 🧠 means unverified reasoning. Reserve “verified” for ✅.

---

## 0. Summary

> This desktop application changes system networking and must show users what the network is actually doing. System configuration requires a privilege boundary. A single-machine installation has no need for network microservices. Accurate status rules out silent fallback, dummy controls and presenting an unknown count as zero.

---

## 1. Design constraints

Make the assumptions explicit so the choices can be evaluated against them.

### 1.1 Constraints

| # | Constraint | Source | Consequence |
| --- | --- | --- | --- |
| C1 | Creating a `utun` requires root (`com.apple.net.utun_control` uses `CTL_FLAG_PRIVILEGED`). | 📄 Previous repository, `docs/01-architecture.md` §1 | A small privileged process is required. |
| C2 | The datapath parses untrusted internet traffic, including TLS records and proxy handshakes. | 📄 Ibid. §2.2 | Run the parser unprivileged, outside the helper. |
| C3 | Users install a desktop app on one machine. | Product requirement | Services need neither independent scaling nor deployment. TCP adds ports, latency and packaging work. |
| C4 | Users need to know whether their connection works now. | 📄 Previous `docs/09-network-drop/UX-AND-HISTORY.md` and `docs/incidents/` | Show the current step and the actual failure. |
| C5 | Users explicitly rejected automatic fallback. | 📄 Previous commits `0ef7ac3`, `928b76d`, HANDOFF §1.2 | Automatic reconnection and node substitution violate the requirement. |
| C6 | The single development machine initially lacked Rust and had no macOS hardware. | ✅ Linux x86_64 according to `uname`; installed Rust via rustup (1.98.1) after finding no cargo. | Verify portable paths end to end on Linux. Do not claim macOS-specific paths work without testing them. |

### 1.2 Separate privileges from packet processing (C1 and C2)

```
Starting Xray inside the root helper would be simpler, but the entire proxy engine would then parse untrusted internet traffic as root.
```

Keep privileged operations and the datapath in separate processes. The helper knows interface creation, addressing, route installation, DNS, descriptor transfer and snapshot rollback. It accepts neither arbitrary commands nor arbitrary paths.

> **Cost:** an extra IPC call, an installed service and recovery from helper crashes halfway through network configuration. Snapshots support that recovery.
> **Check:** the privileged component has no proxy protocol parser. External commands use absolute paths and argument vectors without a shell.

### 1.3 Local components instead of network microservices (C3)

The request was to use microservices where possible. For a desktop installation, consider what independent services would actually provide:

```
Network microservices: independent scaling and deployment, fault isolation across machines
Desktop installation: one user, one machine, one installation
TCP costs: port conflicts, firewall prompts, latency, packaging size and additional failure points
```

Use separate components where the boundary has a benefit:

| Requirement | Desktop implementation | Rejected alternative |
| --- | --- | --- |
| Fault isolation | Processes for UI, daemon, helper and Xray | Six local daemons |
| Single responsibility | Crates with compile-time one-way dependencies | HTTP calls between local functions |
| Independent verification | Pure functions and a headless CLI sharing the UI contract | A deployment configuration for each service |

**Check:** `cargo tree` must be acyclic. Each new process must isolate a specific failure or privilege. See `00-CONTRACT-FREEZE.md` §1.

### 1.4 Accurate UI state (C4 and C5)

Incidents in the previous repository yielded three UI rules (📄 `docs/incidents/`, HANDOFF §3):

1. Remove the control when removing a capability. A dead button implies the feature exists.
2. Show success only with evidence. A missing observation cannot prove a healthy connection.
3. Show the original failure. Do not advise an unspecified retry that the program will never attempt.

v1 enforces these rules through its types:

```rust
ConnectionView {
    stage: Stage,                 // Show Connected only at the Connected stage.
    phase: Option<ConnectPhase>,  // Show the step currently in progress.
    stats: Option<StatsView>,     // None = no successful sample. Display “Not sampled.”
    last_error: Option<ErrorBody>,// Preserve the actual failure rather than hiding it with a later success.
}
```

`None` and `Some(0)` distinguish an unknown value from a measured zero. That distinction implements I3.

---

## 2. The incidents behind the five invariants

Each invariant records a failure, the alternatives considered, the cost of the decision and a repeatable check.

### I1 · No timed waits

Startup previously polled the SOCKS port every 50 ms. Retries paused for fixed intervals of 700 ms or 500 ms. A slow start looked like a crashed core. Fast machines waited unnecessarily and slow machines could still exceed the delay. 📄 Commit `d6c492e`.

| Approach | Decision |
| --- | --- |
| Sleep, then check | ✗ Slow, hard to reproduce, hides the true failure. |
| Poll at a fixed interval | ✗ Same problems, plus an arbitrary timeout. |
| Event-driven readiness | ✅ On each core output line, try a nonblocking connection. On early exit report `CoreExitedEarly` with the actual exit code and recent output. |

A silent core may never exit. Allow one deadline as an upper bound. Expiration must produce a specific `ErrorBody` and cannot drive a retry loop. Check: `bash scripts/guard.sh` scans for `sleep|interval|setInterval|setTimeout|poll_interval`.

#### Readiness must cover every required capability

The first implementation declared readiness once the SOCKS port accepted a connection. The `xt-stats` client then tried to connect to the StatsService API exactly once. Xray's SOCKS listener sometimes accepted connections before its API listener.

I3 already prevented missing data from appearing as zero. This race caused the opposite problem: available data appeared as “Not sampled” for an entire session.

| Approach | Decision |
| --- | --- |
| Retry the stats connection a few times | ✗ Violates I2 and hides the incomplete readiness definition. |
| Skip the first sample and deal with it later | ✗ Leaves `stats: None` throughout the session. |
| Require every mandatory port (SOCKS and API) to accept | ✅ After each core log line, try each address still pending. Declare readiness only once all accept. |

Independent UX acceptance testing found the race by running the real daemon and Xray repeatedly: it occurred in two out of five runs (📄 `docs/ux/LIVE-EVIDENCE.md` §4). This motivates independent testing with real processes and repeatable criteria.

Requiring TCP accept on the API port still failed twice in eight runs. Further investigation found two problems with the timing of state publication:

1. The daemon committed and published `Connected` before installing its stats client. The UI requests `Status` as soon as it sees `Connected`, so its first request could land in the gap.
2. An h2 handshake does not guarantee that the gRPC service can answer a query. A reachable TCP port is only a prerequisite.

**Final fixes, without sleeps, timer-driven retries or fallback:**

* Install the stats client before publishing `Connected`. The guarantees implied by a state must hold when it becomes observable.
* Include a successful counter query in readiness. If it fails, use the next core log event to trigger another attempt. The core logs each query. `timeout_at` bounds silence. If sampling stays unavailable, emit a Notice and show “Not sampled.”

After the change, `e2e_real_xray` passed 20 consecutive runs. The previous batch failed twice in eight runs. 📄 `docs/verification/FINAL-VERIFY.md` §4 records the timeline, including the incomplete first fix.

### I2 · No fallback

The old version switched to another node after failure, automatically reconnected at startup and ran a network watchdog. Users could end up on a different node without knowing why. The fallback hid the original error. When the mechanism was removed, more than 30 tests that asserted fallback behavior also had to go. 📄 Commits `0ef7ac3`, `fd4e83f`, `550eaf8`, `928b76d`.

| Approach | Decision |
| --- | --- |
| Automatically try the next node | ✗ Users rejected software choosing a node on their behalf. |
| Reconnect automatically or use a watchdog | ✗ Hides persistent failures as intermittent problems. |
| Fall back to a direct connection | ✗ Users may think their traffic is still protected. |
| Use the selected node and report the actual failure | ✅ |

A failure interrupts service until the user clicks again. That interruption can be explained, unlike a silent change of route.

The sole exception is cleanup on crash or exit. Restore the local configuration from the helper snapshot and remove stale state. This preserves the original intent and its outcome.

Check: the closed `ErrorCode` enum has no `Retry`, `Fallback` or `Degraded` variants. The guard scans for fallback, retry and backoff identifiers and the corresponding original-language terms.

### I3 · Display observed facts

A UI can misrepresent unknown as zero, connecting as connected, or missing features as disabled buttons. The earlier project's rule was to omit nonfunctional controls and show success only when there is evidence (HANDOFF §3).

| Situation | Misleading display | v1 behavior |
| --- | --- | --- |
| Traffic unsampled | `0 B` | `stats: None` displays “Not sampled.” |
| Unknown core version | Hard-coded version | `datapath.version: None` hides the row. |
| Unmeasured latency | `--` or 0 ms | A `ProbeResult` contains either `ttfb_ms` or `error`. |
| Unimplemented capability | Disabled button | Omit the control when the capability is absent from `Capabilities`. |

The guard scans runtime UI code for `preview*/mock/fake/dummy`. UX tests in `truthfulness.test.tsx` change input values to detect hard-coded displays and check that missing samples differ from zero.

### I4 · One-way dependencies

If a UI depends on Rust internals or a low-level crate imports a higher layer, field changes require manual searches for every caller. Even determining who may change system networking then requires reading implementation details.

`Cargo.toml` enforces the layers in §3. `xt-contract` owns the shared process vocabulary. The guard checks every crate against its dependency allowlist; `cargo tree` must be acyclic.

### I5 · Least privilege

Only the helper changes system networking through a closed command set. The datapath runs as the ordinary user. At the time of the initial plan, the helper was unimplemented (§8), so TUN operation could not be claimed. Report that status explicitly.

---

## 3. Three questions for each component boundary

Every boundary adds serialization, asynchronous handling, error conversion or version drift. v1 uses this rule:

> Separate a component when it can be verified independently or requires privilege or fault isolation.

### 3.1 Process communication

```
┌───────────────────────────────────────────────────────────────────┐
│ UI (React, apps/ui)                                               │
│ Render events and send user intents.                              │
└───────────────────────┬───────────────────────────────────────────┘
                        │ AF_UNIX · length-prefixed JSON (xt-contract vocabulary)
┌───────────────────────▼───────────────────────────────────────────┐
│ xraytund · control plane (unprivileged user)                      │
│ settings · subs · nodes · state · datapath                        │
│ stats · probe · bus · ipc-server                                  │
└─────────┬─────────────────────────────────────┬───────────────────┘
          │ spawn/monitor child                 │ Closed commands
          │                                     │ (deferred at this stage)
┌─────────▼─────────────────────┐     ┌─────────▼───────────────────────┐
│ Xray (upstream datapath)      │     │ xraytun-helperd (root)          │
│ Real process and byte counts  │     │ utun, routes, DNS and snapshots │
└───────────────────────────────┘     └─────────────────────────────────┘
```

**Why a separate daemon?**

| Question | Answer |
| --- | --- |
| What does it isolate? | UI crashes and reloads leave the tunnel running. Business logic can be tested without a WebView. The source of a crash is clear. |
| Who owns the state? | The daemon has sole ownership. The UI subscribes and does not maintain independent authoritative state. |
| Can it be verified independently? | ✅ `xt-cli` uses the same contract to drive the real daemon without a GUI in end-to-end tests. |

**Rejected alternatives**

| Alternative | Reason |
| --- | --- |
| Put the logic in Tauri as in v0.9.2 | The core would share the WebView lifecycle and business logic could only be tested through the UI. |
| A local daemon for each capability | The isolation benefit does not justify packaging, startup and log aggregation costs (C3). |
| gRPC instead of AF_UNIX + JSON | Only the local UI and CLI consume it. Users can inspect a JSON frame with `nc`. Ease of diagnosis matters more than encoding speed here, and protoc would add a build dependency. |

### 3.2 Crate layers and compile-time dependency direction

```
L0  xt-contract ─────── Types, errors, events and frames (no I/O, tokio or unsafe)
      ▲
L1    ├── xt-state      Pure connection state machine
      ├── xt-bus        In-process watch/broadcast bus
      ├── xt-settings   Settings file and atomic replacement
      ├── xt-subs       Pure subscription parser
      └── xt-xrayconf   Pure config generator
      ▲
L2    ├── xt-ipc        AF_UNIX frames (client/server)
      ├── xt-nodes      Node catalog and selection
      ├── xt-stats      StatsService byte counts
      ├── xt-probe      Measured TTFB
      └── xt-datapath   Xray process lifecycle
      ▲
L3    ├── xt-daemon     Service assembly and external IPC
      └── xt-cli        Headless client sharing the UI contract
```

Three decisions shape the layers:

1. **No traits in the contract.** The process boundary is already expressed by `Frame`, `Request` and `Event`. Add a trait when two actual implementations need it and their differences can be tested.
2. **Put pure functions in the lower layers.** `xt-state`, `xt-subs` and `xt-xrayconf` perform no I/O, so their cases can be tested in milliseconds.
3. **Two composition roots.** Only `xt-daemon` and `xt-cli` at L3 assemble the other layers. Other crates may use only the dependencies in the table.

---

## 4. Event-driven data flow

### 4.1 Connect (proxy mode, the only complete path in the original iteration)

```
User clicks Connect
  │  Request::Connect{node_id, mode=proxy}   ──────────────► daemon
  │  ◄── Response::Accepted (acknowledgement; outcome follows)    │
  │                                                          │
  │   Event::State{stage=connecting, phase=preparing_config} ◄┘
  │        │ Generate the config using pure xt-xrayconf functions and write it to disk
  │        │ xray run -test preflight ── failure → ConfigInvalid (do not start the datapath)
  │   Event::State{phase=starting_core}      ← Spawn the process and get its PID
  │   Event::State{phase=awaiting_ready}     ← Try connecting on each core output line
  │   Event::State{stage=connected, connected_since_ms=<actual clock>,
  │                datapath={pid, version, ready_at_ms}}
  ▼
The UI shows Connected only when it has this evidence.
```

Acknowledging the request separately lets the UI receive the outcome as an event. A synchronous connect would make the client block or poll, violating I1.

### 4.2 Disconnect

```
Request::Disconnect → Accepted
  → SIGTERM core → deadline as failure bound → SIGKILL → reap child
  → helper.TunDown (deferred in this stage; absent in proxy mode)
  → Event::State{stage=disconnected}
```

Stop the datapath before removing network configuration. The core holds the tunnel descriptor.

### 4.3 Switch to the selected node

```
Request::SwitchNode{node_id} → Accepted
  → Generate config (outbound tag = node-<new id>) → preflight → restart core → wait for ready event
  → Success: Event::State{connected, node_id=new}
  → Failure: Event::State{disconnected, last_error=actual cause}; stop here
```

Xray's API can add or remove outbounds live, but existing connections can remain on the old outbound. This intermediate state is hard to explain and test. Switching is typically minutes apart; a roughly 300 ms restart is acceptable. If live reconfiguration becomes necessary, first define how old connections are handled. Adding fallback would not solve that problem.

### 4.4 Consumer-driven traffic sampling (new in v1)

Xray's `StatsService` is pull-only. A speed display needs a sampling cadence, but a daemon `interval` timer would violate I1.

```
Consumer (UI) finishes a frame → requests Status → daemon:
   ├─ Cached sample < 100 ms old → return it without querying the core
   └─ Otherwise → query StatsService for measured bytes, update cache and return
```

Rendering drives sampling. Hiding or stopping the UI stops queries. There is no background timer or arbitrary daemon sampling period.

Without a consumer the cached sample does not refresh; that is intentional. The guard checks daemon code for interval timers.

---

## 5. Mapping error codes to UI messages

Each member of the closed `ErrorCode` enum describes a failure the application can present specifically:

| Code | Source | Display | Avoid |
| --- | --- | --- | --- |
| `config_invalid` | Config preflight | Invalid configuration and the core's original explanation | “Try again” |
| `core_exited_early` | Datapath | Core exited before readiness, with exit code and recent output | “Unstable connection” |
| `datapath_unavailable` | Datapath | Missing or unexecutable Xray and its path | “Network error” |
| `helper_unavailable` | Privileged component | Helper missing or version mismatch | “Permission issue, try again” |
| `conflict` | State machine | Current state does not permit the operation | Silently ignoring it |
| `permission_denied` | Privileged component | Actual reason for denial | “Setup failed” |
| `not_found`, `invalid_request`, `io`, `internal` | Various | Original error with context | Any claim that the issue was handled |

An “other” category would present unclassified bugs as intermittent network trouble, a recurring problem in earlier incidents. Removing that category forces classification.

---

## 6. Verification strategy

| Claim | Repeatable check |
| --- | --- |
| I1: no timed waits | `scripts/guard.sh`; readiness tests establish that startup succeeds without sleep. |
| I2: no fallback | Closed `ErrorCode` enum and guard scan. |
| I3: accurate displays | Guard scans runtime UI; negative checks in `truthfulness.test.tsx` must fail on incorrect input. |
| I4: one-way dependencies | Guard checks every crate's dependencies; `cargo tree` has no cycles. |
| Real processes and bytes | `xt-daemon` E2E runs real Xray, an HTTP origin and AF_UNIX. It asserts byte counts. |
| UI uses real data | UX live tests render data from real daemon events. |
| Wire format | `crates/xt-contract/tests/wire.rs` round-trips every JSON variant to catch runtime serialization errors. |
| Guards can fail | Deliberately introduce a violation or change an injected value; the corresponding check must go red. |

**Observed results** (commands and output in `docs/verification/FINAL-VERIFY.md`):

```
bash scripts/verify.sh
PASS guard · PASS clippy · PASS cargo test(128) · PASS E2E(real Xray)
PASS UI tsc · PASS UI vitest(29) · PASS UI build
```

**Evidence index**

| File | Contents |
| --- | --- |
| `docs/verification/FINAL-VERIFY.md` | Lead's verification of the frozen tree, commands, exit codes, unverified items and integration fixes |
| `docs/verification/B3-E2E-EVIDENCE.md` | Real Xray E2E output, PIDs, bytes, TTFB and process-exit evidence |
| `docs/ux/LIVE-EVIDENCE.md` | Independent live acceptance, race investigation and negative checks for five UI assertions |
| `docs/product/ACCEPTANCE.md` | Per-criterion status: verified, pending, conditional or outside this iteration |

The Linux x86_64 development machine could verify proxy mode end to end but had no macOS TUN hardware. The original plan excluded implementing, testing or claiming TUN/helper support. **2026-10-16 update:** the daemon now advertises `Capability::TunMode` and helper installation is implemented. S6 hardware acceptance remains pending. TUN is the only public mode, while proxy mode provides the CI datapath (`crates/xt-daemon/tests/e2e_real_xray.rs`) because CI lacks a root helper. A local TUN takeover still cannot be claimed as verified. `rustup target add aarch64-apple-darwin` permits a cross-platform `cargo check`. Reports must distinguish compiling from running.

---

## 7. Migration and exclusions

### 7.1 Why rewrite in parallel?

| Approach | Decision |
| --- | --- |
| Refactor released v0.9.2 in place | ✗ Each commit would have to preserve existing behavior and satisfy the new architecture simultaneously. |
| Parallel rewrite in `xraytun-next/` | ✅ Keep the earlier version frozen and releasable. Design the new contract first and compare both implementations against the same criteria. |

This duplicates code temporarily. During migration, describe precisely which v1 capabilities work (see the product scope table).

### 7.2 Exclusions and their consequences

| Exclusion | Reason | User impact |
| --- | --- | --- |
| macOS TUN and privileged helper | The original development machine had no macOS hardware to verify them. | The first iteration offered SOCKS only and could not route all system traffic. **2026-10-16 update:** the product now exposes only TUN. The daemon advertises `Capability::TunMode` (`crates/xt-daemon/src/lib.rs:348`); CLI `connect` uses `CONNECT_MODE = RunMode::Tun` (`crates/xt-cli/src/lib.rs:35`). `Capability::ProxyMode` and `RunMode::Proxy` remain for CI and headless debugging (`crates/xt-contract/src/model.rs:311`, `crates/xt-daemon/tests/e2e_real_xray.rs`). Real TUN operation remains unverified. |
| Automatic reconnection, fallback and watchdog | Users explicitly rejected them (📄 `0ef7ac3`, `fd4e83f`). | A user must act after failure. |
| Audit uploads, maps and topology diagrams | Outside minimum scope. The prior repository documented the cost of these features. | Those panels are absent. |
| v0.9.2 settings and protocol compatibility | I2 rules out compatibility fallback. Reject version mismatches. | Existing users must configure v1 again. |

See `docs/product/SCOPE.md` for the full exclusions and tradeoffs.

---

## 8. Architecture decision records (ADRs)

| # | Decision | Rationale | Rejected alternative |
| --- | --- | --- | --- |
| D1 | Separate privileged helper from datapath | Avoid parsing untrusted packets as root (C1+C2). | Run Xray inside the helper. |
| D2 | Separate control daemon | Isolate UI crashes and permit headless verification. | Logic in the Tauri process. |
| D3 | AF_UNIX + length-prefixed JSON | Easy inspection; no protoc dependency. | gRPC or network microservices. |
| D4 | Data types only in contract | No need for traits with a single implementation. | A full set of service traits. |
| D5 | Event-driven readiness | Sleeps and polling hide actual failures (I1). | Earlier 50 ms polling. |
| D6 | Use selected node and stop on failure | Users want an explainable interruption (I2). | Switch to next node automatically. |
| D7 | Consumer-driven stats | No timer or arbitrary sampling period. | Daemon interval polling. |
| D8 | Represent unknown with `None` | Displaying unknown as zero misleads users (I3). | Default or placeholder values. |
| D9 | Parallel rewrite | Avoid competing constraints of old and new architectures. | Refactor the released version in place. |
| D10 | Restart on node switch | Avoid retaining connections on the old exit. | Live API update, deferred until existing-connection semantics are defined. |

---

## 9. Maintaining this document

* Update the architecture here first. State precisely which fault or privilege a new boundary isolates.
* Record newly discovered problems using §2: symptom, observed consequence, alternatives, cost and test. Keeping the rationale prevents the next contributor from repeating a failed approach.
* Replace 🧠 with ✅ once a claim has test evidence. If the evidence contradicts the reasoning, update the conclusion as well.

### 9.1 Further reading by component

These documents explain how each area implements the decisions in §3 and §4:

| File | Questions answered |
| --- | --- |
| [`sections/b1-foundation.md`](sections/b1-foundation.md) | Length-prefixed JSON versus gRPC, pure state machine, explicit intents, event bus versus callbacks, and cancellation-safe `next_frame` |
| [`sections/b2-config.md`](sections/b2-config.md) | JSON settings file versus database, readable stable NodeIds and pure config generation |
| [`sections/b3-runtime.md`](sections/b3-runtime.md) | Independent daemon, event-driven readiness, consumer-driven sampling and restart on node switch |

Related references: [Frozen contract](00-CONTRACT-FREEZE.md), product scope in `docs/product/SCOPE.md`, interactions and copy in `docs/ux/`, design system in `docs/design/`, and verification in `docs/verification/`.
