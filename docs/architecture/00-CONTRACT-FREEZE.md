# 00 · Frozen v1 contract: required reading for xraytun-next contributors

> Agree on interfaces before implementing them. Three backend developers and one frontend developer can work in parallel using this page and `crates/xt-contract/`.
>
> The authoritative definitions are in `crates/xt-contract/src/{error,model,protocol}.rs`. This page explains the design. If it disagrees with the code, update the page.
>
> The freeze covers public `xt-contract` types, the `xt-ipc` frame format, crate dependency direction and file ownership (§9). Contact the lead before changing any of them. The lead updates this document first.

## 0. Five required invariants

| # | Invariant | Automated check |
| --- | --- | --- |
| I1 | **No timed waits.** No `sleep`, polling or fixed synchronization delays. | `scripts/guard.sh` scans the tree. A readiness event triggers one nonblocking attempt. |
| I2 | **No fallback.** Each intent follows one path. Failure is a reported terminal outcome. | The closed `ErrorCode` enum has no `Retry/Fallback/Degraded`. The guard scans identifiers for `fallback`, `retry` and `backoff`. |
| I3 | **Observed data.** Every displayed value maps to a real field. Unknown means `None` or “Not sampled.” | The contract supplies neither default byte counts nor default latency. UI tests check the source of each value. |
| I4 | **One-way dependencies.** Lower layers are independent of higher layers. The UI sees only public wire types. | `cargo tree` and the layer table (§2). |
| I5 | **Least privilege.** Only the helper changes system networking. It accepts a closed command set. | Update, 2026-10-01 (T2): the original plan to defer the helper was superseded. Releases include `xt-helperd`; the daemon exposes `Capability::TunMode` and enters the TUN flow. Helper installation, rollback, utun, routes and DNS still await hardware acceptance. Do not claim working TUN. |

## 1. Processes

```
┌───────────────────────────────────────────────────────────────────┐
│ UI (React + Vite, apps/ui)                                        │
│ Render state and collect input. No business rules.                │
└───────────────────────┬───────────────────────────────────────────┘
                        │ AF_UNIX · length-prefixed JSON (xt-ipc)
                        │ /run/xraytun/daemon.sock
┌───────────────────────▼───────────────────────────────────────────┐
│ xraytund · control plane (unprivileged user)                      │
│ settings · subs · nodes · lifecycle (xt-state) · datapath         │
│ stats · probe · bus · ipc-server                                  │
└─────────┬─────────────────────────────────────┬───────────────────┘
          │ spawn/stop/kill child               │ Closed commands
          │                                     │ (TUN enabled, hardware acceptance pending)
┌─────────▼─────────────────────┐     ┌─────────▼───────────────────────┐
│ Xray (upstream datapath)      │     │ xraytun-helperd (root)          │
│ Real process and byte counts  │     │ utun, routes, DNS and snapshots │
└───────────────────────────────┘     └─────────────────────────────────┘
```

**Why move the daemon out of the Tauri process used in v0.9.2?**

1. Crashing or reloading the UI leaves the tunnel running.
2. CI can exercise real business logic without a WebView.
3. The CLI and UI share one contract, with the same operations available headlessly.
4. Process isolation contains crashes and identifies the failing component.

The boundary costs an IPC round trip and another process to manage. Only the UI/daemon boundary justifies that cost in this stage. Internal services need neither independent deployment nor scaling. TCP would add port conflicts, latency and packaging work.

## 2. Crate layers and dependency direction

| Layer | Crate | Responsibility | Allowed dependencies |
| --- | --- | --- | --- |
| L0 | `xt-contract` | Types, errors, events and frames | serde, thiserror |
| L1 | `xt-state` | Connection state machine (pure functions) | L0 |
| L1 | `xt-bus` | In-process event bus (watch/broadcast) | L0, tokio(sync) |
| L1 | `xt-settings` | Single settings file with atomic replacement | L0 |
| L1 | `xt-subs` | Parse four subscription formats (pure functions) | L0, base64/url/yaml |
| L1 | `xt-xrayconf` | Generate Xray JSON (pure functions) | L0, serde_json |
| L2 | `xt-ipc` | Client/server AF_UNIX frame transport | L0, tokio(net,io) |
| L2 | `xt-nodes` | Node catalog and selection without fallback | L0, L1 |
| L2 | `xt-stats` | Read StatsService byte counts over h2c | L0, h2/http |
| L2 | `xt-probe` | Measure time to first byte | L0, L1 |
| L2 | `xt-datapath` | Xray process lifecycle and event-driven readiness after SOCKS and all required_addrs accept connections | L0 |
| L3 | `xt-daemon` | Assemble services and expose IPC | All |
| L3 | `xt-cli` | Headless client and end-to-end entry point | L0, xt-ipc |

`cargo tree --workspace` must be acyclic. Update the table before adding a crate.

### 2.1 Frozen interfaces for the three backend developers

```rust
// xt-subs
pub struct ParsedNode { pub id: NodeId, pub name: String, pub protocol: String, pub endpoint: String, pub outbound: serde_json::Value }

// xt-xrayconf (L1) depends only on xt-contract and has no knowledge of ParsedNode.
pub struct OutboundSpec { pub node_id: NodeId, pub outbound: serde_json::Value }
pub struct ConfigInputs { pub listen_socks: SocketAddr, pub api_listen: SocketAddr, pub selected: OutboundSpec, pub log_level: LogLevel }
pub fn generate(input: &ConfigInputs) -> Result<String, ErrorBody>;
/// Generate a temporary probe configuration with one SOCKS listener per node. Returns (configuration, ports).
pub fn generate_probe(outbounds: &[OutboundSpec], base_port: u16) -> Result<(String, Vec<u16>), ErrorBody>;

// xt-nodes depends on both xt-subs and xt-xrayconf, so the conversion belongs here.
impl Catalog { pub fn outbound_spec(&self, id: &NodeId) -> Result<xt_xrayconf::OutboundSpec, ErrorBody>; }

// xt-datapath
pub struct DatapathSpec {
    pub xray_bin: PathBuf,
    pub config_path: PathBuf,
    pub socks_addr: SocketAddr,
    /// All these ports must accept connections along with SOCKS (currently the StatsService API inbound).
    /// SOCKS and API readiness occur separately. Connecting once after SOCKS became ready previously
    /// got connection refused and left the entire session without samples (see docs/verification/LIVE-EVIDENCE.md §4).
    pub required_addrs: Vec<SocketAddr>,
    pub log_level: LogLevel,
}
pub async fn start(spec: &DatapathSpec) -> Result<RunningDatapath, ErrorBody>;

// xt-stats / xt-probe
impl StatsClient { pub async fn connect(api_addr: SocketAddr) -> Result<StatsClient, ErrorBody>; pub async fn sample(&self) -> Result<StatsView, ErrorBody>; }
```

The daemon computes `api_listen = SOCKS port + 1`. It is not a user setting.

## 3.1 Capability advertisement (new requirement)

`DaemonHello.capabilities` is the sole source of capability information.

* Render controls only for operations present in `capabilities` (I3). Hide unimplemented controls.
* Requests for unadvertised capabilities return `ErrorCode::Unsupported`. Reserve this code for capabilities absent in this version. Report operational failures with their actual code, such as config_invalid, core_exited_early or io.
* Original scope: advertise proxy, stats and `Subscriptions` (local parsing). Advertise probe only when implemented. Do not advertise `SubscriptionFetch` (HTTP/HTTPS) or `TunMode`. Return `Unsupported` for `AddSubscription` and `RefreshSubscription`, which require a fetch.
* **2026-10-01 update (T2):** the daemon now advertises `Capability::TunMode` in `hello()` in `crates/xt-daemon/src/lib.rs`. The code path is reachable. Real TUN operation still needs verification. At this date, `SubscriptionFetch` was still absent. The earlier scope remains here as history.
* **2026-10-16 update:** fetch and refresh have since been implemented. The capability list in the daemon's `hello()` now includes
  `ProxyMode, TunMode, Stats, Probe, Subscriptions, NodeImport, SubscriptionFetch`
  (`crates/xt-daemon/src/lib.rs:343-355`, with `SubscriptionFetch` at `:354`). The handlers at `lib.rs:408` (`add_subscription`) and `:457` (`refresh_subscription`) perform both operations. Only the non-macOS TUN stub in `crates/xt-macosnet/src/stub.rs` returns `Unsupported` in production.
  The rules above still apply: report actual subscription failures as `InvalidRequest`, `Io` or parse errors, and expose only advertised operations in the UI. End-to-end cases exist at `crates/xt-daemon/tests/e2e_real_xray.rs:734` and `:834`. The development machine could not compile them, and CI had not run when this note was written. Check CI before claiming they passed. Earlier statements record the pre-October 16 scope.
* Capabilities should correspond to user actions. Splitting `Subscriptions` from `SubscriptionFetch` lets a client offer local parsing without showing a nonfunctional Refresh button.

## 3. Protocol

See `crates/xt-contract/src/protocol.rs`. Three details matter:

* The first request on a new connection **must** be `hello`. If `protocol_version != PROTOCOL_VERSION`, return `invalid_request` and close the connection.
* `connect`, `disconnect`, `switch_node` and `probe_nodes` acknowledge with `Accepted`. An `Event` **must** report the final success or failure.
* `Event` sequence numbers (`seq`) start at 1 and increase consecutively. Clients must report gaps.

## 4. State machine (`xt-state`)

Internal state serves correctness. The wire representation serves clients. Convert only `state → ConnectionView` and cover all cases with tests.

```
Disconnected ──connect──▶ Connecting{PreparingConfig→StartingCore→AwaitingReady}
                                   │(tun) → CommittingRoutes
                                   ▼
                              Connected ──disconnect──▶ Disconnecting ──▶ Disconnected
                                   │
                                   └─ Early datapath exit/failure ──▶ Disconnected + last_error (no retry or next node)
```

Invariants:

* `stage == Connected` if and only if the datapath has demonstrated readiness (in proxy mode, SOCKS accepts a connection). Only then may the UI show Connected.
* On entry to `Connected`, set `connected_since_ms` from the actual clock. A counter cannot supply this timestamp.
* Every failure ends at `Disconnected` or `Disconnecting` with a `last_error`.

## 5. Event-driven waiting (I1)

**Forbidden:** `tokio::time::sleep`, `std::thread::sleep`, loops polling `Instant::now()`, `setInterval`/`setTimeout` outside UI animations, and fixed delays before a check.

**Allowed:**

* `tokio::time::timeout(deadline, fut)` sets a failure deadline. Expiration produces a specific `ErrorBody` such as `CoreExitedEarly`. Never use it to drive a retry loop.
* Each line of child stdout/stderr can trigger one readiness connection attempt, as in v0.9.2's `wait_ready`.
* `tokio::select!` waits on event sources.

Run `bash scripts/guard.sh` to check.

## 6. No fallback (I2)

* Selecting a node means using that node. Report its failure and stop. Never select the next node automatically.
* A startup failure does not reconnect, retry or switch to a direct route.
* Reject protocol version mismatches.
* Rollback restores local changes on exit or crash using the helper snapshot. It is cleanup. **2026-10-01 update (T2):** releases now include `xt-helperd`. Installation, rollback and snapshot restoration exist in code and still lack real-Mac acceptance evidence (S6).

## 7. Observed data (I3)

* Runtime UI data must not come from `preview*`, `mock*` or fixtures. Tests may use explicitly labeled fixtures built with contract types.
* Statistics come from actual `StatsService` samples and real process events. An unsuccessful sample yields `stats: null` and displays “Not sampled.”
* Version, PID, startup duration, TTFB and byte counts must come from observation.

## 8. Scope and acceptance for this iteration

**Scope:** connect, disconnect, switch nodes and measure traffic in `proxy` mode, with the UI bound to actual values.

> **2026-10-01 update (T2):** the decision to defer macOS TUN and its privileged helper was superseded. The daemon removed the early `unsupported` return for non-proxy modes and advertises `Capability::TunMode`; the release includes `xt-helperd`. Helper installation and rollback, utun, and committing routes and DNS still await S6 hardware acceptance. Do not claim verified TUN operation. The product UI exposes TUN only. Keep `RunMode::Proxy` as the real datapath runnable in CI; at this stage `xt-cli` still uses it. Account management, audit uploads and geographic visualization remain out of scope.

**Out of scope:** accounts beyond subscriptions, audit uploads and geographic visualization. Leave the released `xray-tun/` tree untouched.

**End-to-end acceptance on the local Linux machine (real processes and bytes):**

```
# Downloaded Xray: /Users/xbtg-/deepseek-harness/.scratch/bin/xray (Xray 26.3.27 linux/amd64)
bash scripts/guard.sh                 # Automated I1/I2/I3 checks
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p xt-cli -- --socket <sock> connect <node>     # Event-driven, without sleep
# E2E: local HTTP origin + real Xray VLESS server on loopback, no external network
#   -> real SOCKS request -> StatsService byte count -> switch node -> request again -> disconnect
```

Use a real local HTTP origin, real sockets, real bytes, the Xray executable and AF_UNIX transport. Running the server on loopback removes the external network dependency. Keep mocks off the path under test.

## 9. File ownership in the upstream project

| Owner | Exclusive write access |
| --- | --- |
| lead | `Cargo.toml`, `crates/xt-contract/**`, `scripts/guard.sh`, `docs/architecture/ARCHITECTURE.md`, `docs/verification/**` |
| backend-1 | `crates/xt-bus/**`, `crates/xt-state/**`, `crates/xt-ipc/**` |
| backend-2 | `crates/xt-settings/**`, `crates/xt-subs/**`, `crates/xt-xrayconf/**`, `crates/xt-nodes/**`, `crates/xt-cli/**` |
| backend-3 | `crates/xt-datapath/**`, `crates/xt-stats/**`, `crates/xt-probe/**`, `crates/xt-daemon/**` |
| frontend | `apps/ui/**`, except `src/components/**`, `src/pages/**`, `src/App.tsx`, `src/main.tsx` and `tests/**` |
| ui | `apps/ui/src/components/**`, `apps/ui/src/pages/**`, `apps/ui/src/App.tsx`, `apps/ui/src/main.tsx` |
| design | `apps/ui/src/styles.css`, `docs/design/**` |
| ux | `apps/ui/tests/**`, `docs/ux/**` |
| product | `docs/product/**` |

Shared and read-only: `crates/xt-contract/**`. Request changes through the lead. When another owner needs to edit a file, send the filename, required interface and reason.

## 10. Environment and collaboration rules

* Export the toolchain variables in each new shell:
  ```
  export RUSTUP_HOME=/Users/xbtg-/deepseek-harness/.rustup
  export CARGO_HOME=/Users/xbtg-/deepseek-harness/.cargo
  export PATH="$CARGO_HOME/bin:$PATH"
  ```
* Give each concurrent build its own target directory to avoid locking: `export CARGO_TARGET_DIR=/Users/xbtg-/deepseek-harness/.cargo-targets/<your-name>`.
* Leave the released v0.9.2 `xray-tun/` frozen. Do not `git push` or write secrets to files.
* Claim a pass only after running the check. Record its command and output summary in `docs/verification/` or your report. Missing evidence is inconclusive.
* Anyone changing the contract, including the lead, must build it locally before announcing the change. Adding an `ErrorCode` variant once broke every build because `as_str()` lacked the corresponding match arm. Run `cargo clippy -p xt-contract --all-targets -- -D warnings`.
* Comments explain design reasons. The original convention used Chinese comments and English identifiers.
