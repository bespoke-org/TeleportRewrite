# B3 · End-to-end evidence from a real Xray core (backend-3 / task-6 / task-9)

> These results come from local runs. Commands, exit codes and measured values are preserved. Log and console messages have been translated into English.
> The tests used a real HTTP origin, a loopback Xray server (VLESS + freedom), an Xray client process, AF_UNIX frames and byte counts from StatsService. There were no mocks on the path under test.

## 0. Environment

| Item | Value |
| --- | --- |
| xray | `Xray 26.3.27 (Xray, Penetrates Everything.) d2758a0 (go1.26.1 linux/amd64)` |
| Binary | `/Users/xbtg-/deepseek-harness/.scratch/bin/xray` (override with `XT_XRAY_BIN`) |
| Target | `CARGO_TARGET_DIR=/Users/xbtg-/deepseek-harness/.cargo-targets/backend-3` |
| Nodes | `vless://<uuid>@127.0.0.1:<port>?encryption=none&type=tcp&security=none#n1` (two UUIDs on the same Xray server) |
| Server | `vless` inbound (clients=2, decryption=none, tcp) and `freedom` outbound, listening only on 127.0.0.1 |

## 1. `cargo test -p xt-daemon --test e2e_real_xray -- --nocapture`

`exit=0`, `test result: ok. 1 passed; 0 failed; ... finished in 10.79s`.

Excerpts from a complete run (`e2e_exit=0`):

```
[e2e] Origin http://127.0.0.1:22889 (65536 bytes of fixed content)
[e2e] VLESS server ready on 127.0.0.1:22723
[e2e] daemon 1.0.0 pid=957401 capabilities=[ProxyMode, Stats, Probe, Subscriptions]
[e2e] Nodes dmxlc3N8MTI3LjAuMC4xfDIyNzIzfG4x / dmxlc3N8MTI3LjAuMC4xfDIyNzIzfG4y
[e2e] State stage=Connecting phase=Some(PreparingConfig) pid=None
[e2e] State stage=Connecting phase=Some(StartingCore) pid=None
[e2e][xt-daemon] Core started pid=957427
[e2e] State stage=Connecting phase=Some(AwaitingReady) pid=Some(957427)
[e2e] State stage=Connected pid=Some(957427)
[e2e] Connected pid=957427 version=Xray 26.3.27 (Xray, Penetrates Everything.) d2758a0 (go1.26.1 linux/amd64)
[e2e] SOCKS5 request received 65536 bytes
[e2e] stats uplink=79 downlink=131288 sampled_at_ms=1790674805286
[e2e] Switched nodes, pid=957442, received 65536 bytes again
[e2e] After switch: stats downlink=131288
[e2e] TailLogs returned 36 lines including core output
[e2e] Disconnected, pid=957442 is gone
[e2e] TTFB dmxlc3N8MTI3LjAuMC4xfDIyNzIzfG4x = 6ms
[e2e] TTFB dmxlc3N8MTI3LjAuMC4xfDIyNzIzfG4y = 5ms
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.79s
```

Xray's own log recorded both listeners and the proxy hop: `listening TCP on 127.0.0.1:10863` (socks),
`10864` (api), `dialing TCP to tcp:127.0.0.1:22723` and `proxy/vless/outbound: tunneling
request to tcp:127.0.0.1:22889 via 127.0.0.1:22723`.

### Assertions and observations

| Assertion | Observation |
| --- | --- |
| Connect signals readiness with an event | The Connected event carried `pid` and `ready_at_ms`. Readiness took 68–171 ms. |
| SOCKS5 delivers the entire payload | Byte-for-byte `assert_eq` passed for 64 KiB of fixed content. |
| Stats report sampled traffic | `uplink=79` / `downlink=131288` (the socks inbound and `node-<id>` outbound counters together accounted for ≥ 64 KiB). |
| sampled_at_ms comes from the clock | Epoch milliseconds (> 1.7e12), rather than a counter. |
| Switching nodes replaces the process | `Connected pid=957427` → `SwitchNode` → `pid=957442`. The old PID's `/proc/<pid>` entry was gone. |
| Traffic flows after the switch | All `65536` bytes matched again. |
| Disconnect terminates the process | The `/proc/<pid>` entry for PID 957442 disappeared and `last_error` was `null`. |
| TailLogs includes core output | The 36 lines included core messages with `target=xray.stdout/stderr`. |
| Probe measures TTFB | 6 ms / 5 ms using a temporary instance, a separate SOCKS inbound port for each node and the local HTTP origin. |
| Capabilities reported by this run | `[ProxyMode, Stats, Probe, Subscriptions]`. The list omitted `TunMode`, `NodeImport` and `SubscriptionFetch`. |
| Capabilities in the code on **2026-10-16** | `ProxyMode, TunMode, Stats, Probe, Subscriptions, NodeImport, SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:343-355`, with `SubscriptionFetch` at `:354`). Local compilation was unavailable and CI had not run. This row records a code inspection only. |

### Readiness race (task-9, independently found by UX)

The API and SOCKS listeners become ready in separate events. The fix added the API address to
`DatapathSpec.required_addrs` so the same event-driven check covers both. The E2E regression test added
**three consecutive connect/disconnect cycles** and asserted that each produced a stats sample:

```
[e2e] Cycle 1 pid=957469 uplink=79 downlink=131288
[e2e] Cycle 2 pid=957485 uplink=79 downlink=131288
[e2e] Cycle 3 pid=957503 uplink=79 downlink=131288
```

In xt-datapath, `ready_requires_every_required_addr_to_accept` covers the case where SOCKS accepts
connections but the API has yet to listen. The check must wait until the deadline, return
`DatapathUnavailable` and list the unready addresses in the error detail.
`ready_when_all_required_addrs_accept` checks that the core is ready once both ports accept connections.

## 2. Does the code sleep?

All matches from `grep -rn "sleep" crates/xt-daemon crates/xt-datapath crates/xt-stats crates/xt-probe`:

```
crates/xt-daemon/src/main.rs:5:            //! (Signal-driven, without polling or sleep.)
crates/xt-daemon/tests/e2e_real_xray.rs:6: //! No fixed waits: every wait is event-driven with a timeout.
crates/xt-daemon/tests/e2e_real_xray.rs:295:  // The test needs neither a second port wait nor a sleep.
crates/xt-datapath/Cargo.toml:7:          description = ".../stop without sleep"
crates/xt-datapath/src/lib.rs:256:        /// Wait until the core listens on every required port. Event-driven, no polling or sleep.
crates/xt-datapath/src/lib.rs:303:            _ = tokio::time::sleep_until(deadline_at) => break WaitOutcome::NotReady,
crates/xt-datapath/src/lib.rs:347:        /// Stop and reap. SIGTERM → deadline → SIGKILL, without sleep.
crates/xt-datapath/src/lib.rs:831:        // `signal.pause()` needs no sleep, and SIGTERM is explicitly ignored.
crates/xt-probe/src/lib.rs:200:              _ = tokio::time::sleep_until(deadline_at) => { ... }
```

The critical path has no fixed sleeps. The two executable matches use `tokio::time::sleep_until(deadline)`
in a `select!` branch that bounds the wait. If readiness times out, the code returns
`DatapathUnavailable` and identifies the unready addresses. The other matches are comments or descriptions.
The E2E and unit tests use `timeout(deadline, fut)` around event loops to detect a live `/proc` entry,
its disappearance or an incoming event.

## 3. `xt-cli` integration with the daemon binary, Xray and curl over SOCKS5

Commands from the complete script at `/tmp/xt-b3-joint.sh` (`exit=0`):

```bash
cargo build -p xt-daemon -p xt-cli
<target>/debug/xt-daemon --socket $D/daemon.sock --state-dir $D --xray .scratch/bin/xray --log-level info &
<target>/debug/xt-cli --socket $D/daemon.sock hello|nodes|connect <id>|status|switch <id2>|probe <id1> <id2>|tail-logs 6|get-settings|patch-settings --log-level debug|get-settings|disconnect|status
curl --socks5 127.0.0.1:$SOCKS http://127.0.0.1:$ORIGIN/payload.bin -o out.bin
```

Output summary:

```
capabilities: proxy_mode, stats, probe, subscriptions
connect n1  → stage: connected | pid: 957286 | stats: not sampled
status      → stats: up=0 down=0 @1790674793260          # Sample taken before traffic flowed
curl        → bytes received: 65536 | BYTES-MATCH: ok
status      → stats: up=103 down=131492 @1790674793376   # Measured byte counts
switch n2   → stage: connected | pid: 957321 | stats: not sampled   # New session's first sample still pending
curl        → BYTES-MATCH: ok
status      → stats: up=103 down=131492 @1790674793524
probe       → 29 ms / 16 ms
tail-logs 6 → 6 lines of Xray output (target=xray.stdout)
get/patch   → log_level: info → debug (persisted to disk)
disconnect  → stage: disconnected | pid: not running | stats: not sampled
process     → NO-XRAY-PROCESS: ok (the daemon's Xray child process is gone)
SIGTERM     → daemon exited
```

## 4. Static checks

```
$ cargo clippy -p xt-datapath -p xt-stats -p xt-probe -p xt-daemon --all-targets -- -D warnings
    Finished `dev` profile ...            # exit=0, no warnings
$ bash xraytun-next/scripts/guard.sh
crates=31 Rust files, ui=17 TS files
Violations=0 warnings=0
GUARD PASSED                              # exit=0
```

### 4.1 Test fixture defect found and fixed during final verification

`cargo test -p xt-datapath` hung indefinitely during acceptance. A fake core script stayed alive for every
argument, so the `xray version` probe in `start()` never returned. The fixture exposed the same risk in
the core launcher. Three changes followed:

1. The fixture handles `version` first and exits. It writes the script to a temporary file, applies
   `chmod` and renames it atomically to address intermittent `ETXTBSY (Text file busy)` errors
   from concurrent fork/exec.
2. `read_version` and `validate_config` now time out after 10 s and 20 s respectively. A timeout returns
   `DatapathUnavailable` rather than `ConfigInvalid`. A binary that ignores its arguments can no longer
   hang `start()` indefinitely.
3. Process exit and the last line arriving at the reader are separate events. `CoreExitedEarly` drains
   output for up to 500 ms to include the actual final lines in its error detail. The SIGKILL test waits
   for the core's `term-ignored` message to confirm the signal handler is installed.

Three consecutive runs each reported `xt-datapath 11 passed`, `xt-stats 6 passed` and `xt-probe 14 passed`,
with zero failures or hangs.

## 5. Verification limits

* **TUN mode was unimplemented at the time of the run.** `Connect{mode: tun}` returned `Unsupported` and
  the daemon omitted `TunMode` from its capabilities. This run could not establish that TUN worked.
  **2026-10-16 update:** The daemon now advertises `TunMode` (`crates/xt-daemon/src/lib.rs:345`) and
  `Connect{mode: tun}` proceeds past the previous early return. S6 acceptance of helper installation and
  rollback, utun, routing and DNS on a physical machine remains outstanding. A working TUN is still
  unverified.
* **Remote subscription fetching was unimplemented at the time of the run.** `AddSubscription` and
  `RefreshSubscription` returned `Unsupported`, and nodes came only from `--subscription-file`
  (default `<state-dir>/subscription.txt`). **2026-10-16 update:** The daemon now advertises
  `Capability::SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`). The requests invoke
  `add_subscription` (`:408`) and `refresh_subscription` (`:457`) using `/usr/bin/curl`
  (`crates/xt-daemon/src/subs.rs:196`). The only production use of `Unsupported` left is in
  `crates/xt-macosnet/src/stub.rs`. E2E tests `remote_subscription_add_list_and_refresh`
  (`crates/xt-daemon/tests/e2e_real_xray.rs:734`) and `remote_subscription_failure_never_leaks_the_url`
  (`:834`) had been added. The author could not compile locally and CI had not run, so their pass status
  was pending CI.
* The E2E probe targets the local origin and can run offline. This run did not exercise the default
  online target, `http://cp.cloudflare.com/generate_204`. The daemon takes the target as a URL and
  follows the same code path for loopback.
* The `/proc/<pid>` liveness check works on Linux. The E2E contract covers local Linux runs only.
  macOS would need `kill(pid,0)`.
