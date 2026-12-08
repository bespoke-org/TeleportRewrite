# Live acceptance evidence (UX, task 3)

> The acceptance run exercised the daemon, Xray, AF_UNIX, SOCKS and StatsService and measured actual bytes. Two of the five initial runs that reached the statistics check exposed a race between StatsService and Xray's API listener (§§3–4). After backend-3 fixed readiness, I rebuilt the daemon and ran the test independently five times. All five reached the assertion and measured more than zero bytes (§4.1).
>
> The original, unedited logs are under `/Users/xbtg-/deepseek-harness/.scratch/ux-live/*.log`. Log excerpts and UI labels below are translated into English. Commands, identifiers, readings and exit codes retain their recorded values. The report distinguishes completed runs, failed attempts and conclusions drawn from code.

## 0. Test environment

| Item | Observed value |
| --- | --- |
| Time | 2026-09-29, 09:23–09:42 UTC. Initial acceptance ran from 09:23 to 09:35. The post-fix tests ran from 09:41 to 09:42. |
| Xray | `/Users/xbtg-/deepseek-harness/.scratch/bin/xray` reported `Xray 26.3.27 (… ) d2758a0 (go1.26.1 linux/amd64)`. |
| xt-daemon | `/Users/xbtg-/deepseek-harness/.cargo-targets/ux/debug/xt-daemon`. SHA-256 prefix before the fix: `da5ab2dac554c70dcc2b52db4185fe6a`. After the fix: `5775f550d576dac5a4727dc21833b0e5`. The binary's modification time of 09:41:32 was later than both changed sources, `xt-datapath/src/lib.rs` at 09:38:23 and `xt-daemon/src/flow.rs` at 09:38:28. |
| Node / Vitest | `v24.21.0` / `vitest 3.2.7 linux-x64` |
| Test | `apps/ui/tests/acceptance/live-daemon.test.ts`, running under jsdom when `XT_LIVE=1` |

## 1. Commands

```bash
export RUSTUP_HOME=/Users/xbtg-/deepseek-harness/.rustup
export CARGO_HOME=/Users/xbtg-/deepseek-harness/.cargo
export PATH="$CARGO_HOME/bin:$PATH"
export CARGO_TARGET_DIR=/Users/xbtg-/deepseek-harness/.cargo-targets/ux

cd /Users/xbtg-/deepseek-harness/xraytun-next
cargo build -p xt-daemon          # Cold build: 13m29s. Incremental builds: 39.55s after the protocol fix, 24.82s after the race fix. All exited 0.

cd apps/ui
export XT_DAEMON_BIN=$CARGO_TARGET_DIR/debug/xt-daemon
export XT_XRAY_BIN=/Users/xbtg-/deepseek-harness/.scratch/bin/xray
XT_LIVE=1 XT_SOCKET=/tmp/xraytun-live-ux.sock npx vitest run tests/acceptance/live-daemon.test.ts
```

The test started an HTTP origin on a local socket and an Xray server on loopback with a VLESS inbound and a freedom outbound. It created a subscription file and started `xt-daemon` with `--socket`, `--state-dir`, `--xray`, `--log-level` and `--subscription-file`. The test implements its own SOCKS5 client without a third-party package.

## 2. Passing live run

`/Users/xbtg-/deepseek-harness/.scratch/ux-live/live-pass.log` contains the same output as `live-evidence-attempt-1.log` (2026-09-29 09:34). The command exited **0** and reported `Test Files 1 passed (1) / Tests 1 passed (1)`.

```text
[live] Event stream stages: connecting → connecting → connecting → connected → connected
[live] Rendered UI stages: unknown → disconnected → connecting → connected
[live] Received through daemon SOCKS: 65536 bytes (expected 65536)
[live] StatsService sample: uplink=80 downlink=131362 sampled_at_ms=1790674462385
[live] UI stats-downlink text: 128.3 KiB (131362 bytes)
```

The run satisfied both requirements of task D.

1. **Events drove the UI.** The `Event::State` stream emitted `connecting` before `connected`. A probe recorded the React render on each Provider state commit, giving the sequence `unknown → disconnected → connecting → connected` without timed sleeps.
2. **The UI displayed measured bytes.** The test retrieved 65536 bytes from the loopback origin through the daemon's SOCKS inbound. `Request::Status` triggered a sample with `downlink_bytes=131362`, at least the 65536 bytes received. The UI displayed `128.3 KiB (131362 bytes)`. According to backend-3, StatsService counts traffic at both the inbound and the node outbound, which explains the larger total.

React logged `An update to DaemonProvider inside a test was not wrapped in act(...)` twice. Events arrived between `waitFor` checks. All assertions passed. The warnings remain open (see §7).

## 3. Failed attempts and diagnosis

| Run | Time (UTC) | Result | Evidence and cause | Owner and outcome |
| --- | --- | --- | --- | --- |
| L1 | 09:23 | Failed | `Failed to write frame: write EPIPE`. My binary was built at 09:22:51. The lead's Serde fix for `Response::Nodes` followed at 09:23:45 (`protocol.rs` modification time). The old binary failed at runtime when serializing `list_nodes`, and the daemon closed the connection. Rebuilding resolved it. | UX build timing, resolved |
| L2 | 09:31 | Failed | `[step=ui-disconnected] Badge sequence: Disconnected`. The jsdom `MutationObserver` lost queued records when I called `disconnect()` immediately after `waitFor` succeeded. Replacing the observer with a React render probe fixed the instrumentation. | UX test instrumentation, resolved |
| L3 | 09:31 | Failed | `[step=socks-request-done] status.stats missing`. Daemon warning: `WARN xt_daemon::flow: Failed to connect to StatsService: this connection will show Not sampled error=io: failed to connect to API inbound 127.0.0.1:28364: Connection refused`. | backend-3, fixed (§4.1) |
| L4 | 09:33, three consecutive runs | Failed / passed / passed | The race in L3 occurred once in these three runs. | backend-3, fixed (§4.1) |
| L5 | 09:34 | Passed | Evidence run in §2. | — |

Five runs with the **pre-fix binary** reached the stats assertion. Three passed and two hit the race described in L3.

## 4. StatsService raced with the Xray API listener

* At `crates/xt-daemon/src/flow.rs:170`, the daemon tried `StatsClient::connect(prepared.api_addr)` once after `CoreReady` indicated the SOCKS port was reachable. On failure it logged a warning and left `stats = None` for the whole session. I2 rules out retry and fallback.
* The API and SOCKS inbounds become ready separately. With the same binary and configuration, one run showed an h2 connection and `accepted tcp:… [api -> api]`. Another tried the API port before it could accept and received `Connection refused (os error 111)`.
* The UI correctly avoided displaying unknown as zero. The race created a different error: it kept showing “Not sampled” for a session that had already transferred measurable bytes. L3 and §2 captured both outcomes with the same binary.
* I reported this to backend-3 and proposed making the API listener part of event-driven readiness. Try each pending port on an Xray output line until the connection deadline, without a sleep, poll or fallback.

Before the fix, “Not sampled” could mean the daemon lost this startup race and never obtained a client to read an available measurement. The rendering rule still applies: show “Not sampled” only when `stats == undefined`.

### 4.1 Readiness fix and five independent runs (task 9 → task 10)

Following the lead's decision, backend-3 added `required_addrs: Vec<SocketAddr>` to `xt-datapath::DatapathSpec`. On each Xray output line, try one TCP connection to each pending address. Return `ReadyInfo` once SOCKS and the API port both accept. If the core exits early, report `CoreExitedEarly`. The deadline bounds failure. The daemon passes the API address in `required_addrs`. No sleep, polling loop or retry was added.

I rebuilt the fixed sources with `cargo build -p xt-daemon`. The incremental build took 24.82 seconds and exited 0. The binary timestamp was 09:41:32, later than `xt-datapath/src/lib.rs` (09:38:23) and `xt-daemon/src/flow.rs` (09:38:28). I ran the same command five times and kept every log under `.scratch/ux-live/reverify-run-{1..5}.log`.

| Run | Log | Time (UTC) | Exit | Received via SOCKS | StatsService sample | UI stats-downlink |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | `reverify-run-1.log` | 09:41:46 | 0 | 65536 B | uplink=80 downlink=131362 sampled_at_ms=1790674906194 | `128.3 KiB (131362 bytes)` |
| 2 | `reverify-run-2.log` | 09:41:53 | 0 | 65536 B | uplink=80 downlink=131362 sampled_at_ms=1790674913465 | `128.3 KiB (131362 bytes)` |
| 3 | `reverify-run-3.log` | 09:42:00 | 0 | 65536 B | uplink=80 downlink=131362 sampled_at_ms=1790674920872 | `128.3 KiB (131362 bytes)` |
| 4 | `reverify-run-4.log` | 09:42:08 | 0 | 65536 B | uplink=80 downlink=131362 sampled_at_ms=1790674928167 | `128.3 KiB (131362 bytes)` |
| 5 | `reverify-run-5.log` | 09:42:15 | 0 | 65536 B | uplink=80 downlink=131362 sampled_at_ms=1790674935665 | `128.3 KiB (131362 bytes)` |

**Five of five passed.** Each run exited 0, reached the stats assertion and returned a defined `stats` with `downlink_bytes=131362 > 0`. Each had a different `sampled_at_ms`, evidence of a fresh measurement. All five showed the `connecting → connected` event sequence and the `unknown → disconnected → connecting → connected` render sequence. Run 2 also received an initial `disconnected` event when the daemon sent its current state after `subscribe`.

None of the five runs reported a StatsService connection failure or `Connection refused`. Both original assertions remained in place: `stats` must pass `toBeDefined()`, and `downlink_bytes` must be at least the 65536 bytes received.

Backend-3 also reported regression tests with three connect/disconnect cycles in `cargo test -p xt-daemon --test e2e_real_xray`, requiring non-None stats each time, plus two readiness unit tests in xt-datapath. I did not rerun those tests. The independent evidence in this report comes from the five runs above.

## 5. Negative checks for the five truthfulness assertions

The test helper `mutated(name, actual, replacement)` normally returns the original value. Setting `XT_TEST_MUTATE=<name>` substitutes a value that contradicts the assertion.

```bash
cd apps/ui
XT_TEST_MUTATE=<name> npx vitest run tests/acceptance/truthfulness.test.tsx
```

| Assertion | Mutation | Change | Observed result | Exit |
| --- | --- | --- | --- | --- |
| A1: Missing `stats` displays “Not sampled” with no zero byte count | `1-stats-present` | Supply a sample | `1 failed \| 17 passed`. A1 failed on the “Not sampled” display check. | 1 |
| A2: `connecting` disables Connect and shows the exact phase | `2-stage-disconnected` | Change the stage to `disconnected` | `4 failed \| 14 passed`. All four phase cases failed. | 1 |
| A3: Display the original `last_error` | `3-error-dropped` | Remove `last_error` | `1 failed \| 17 passed` (A3). | 1 |
| A4: Display the injected bytes and latency | `4-bytes-wrong` | Supply 999999 while the assertion still expects 1234567 | `1 failed \| 17 passed` (A4). | 1 |
| A5: Reject unsupported claims in UI text | `5-forbidden-injected` | Inject “Switched you to the fastest node” into the text under scan | `1 failed \| 17 passed` (A5). | 1 |

A4 initially passed even under mutation because the assertion used the mutated variable as its own expected value. After I made the expectation constant and mutated only the input, the test failed as intended.

A5 also runs a permanent check for each forbidden phrase. It places the phrase between a prefix and suffix and requires the scanner to detect it, preventing an empty result from passing vacuously.

## 6. Standard acceptance checks

| Command | Result |
| --- | --- |
| `cd apps/ui && npm test` | `Test Files 3 passed \| 1 skipped (4)` and `Tests 29 passed \| 1 skipped (30)`. The live test is skipped by default. |
| `cd apps/ui && npx tsc --noEmit` | Exit 0 |
| `bash xraytun-next/scripts/guard.sh` | `violations=0 warnings=0 / GUARD PASSED` (translated) |

## 7. Independent UI assessment

**Observed in injected tests or live runs**

1. `stats == null` displayed “Not sampled,” with no `0 B` anywhere on the page. A sample measuring zero displayed `0`. A1 tested both cases.
2. All four phases displayed the expected `phase-label` and `phase-code` exactly. Connect was disabled while `connecting`.
3. The UI displayed the original `last_error` code and message alongside the status badge.
4. Changing the injected bytes or latency changed the UI (A4). The live UI rendered the 131362 bytes from StatsService as `128.3 KiB (131362 bytes)`.
5. A scan of all rendered text found no claims of retry, automatic recovery, switching or protection. Injecting a prohibited claim made the check fail.
6. Capability checks (the lead's rule B) controlled the available UI. An empty capability list hid the stats card, probe and subscriptions section. Announcing `subscriptions` alone showed a read-only section. Adding `subscription_fetch` exposed Add and Refresh. The presence of `tun_mode` determined whether `run-mode-select` appeared. With `hello=null`, none appeared.
7. Navigation had exactly four entries. Page content contained no links to unimplemented TUN, topology or globe features.
8. The nodes and logs pages displayed their expected empty states, “No nodes yet” and “No logs yet.”
9. In the live run, AF_UNIX delivered `connecting → connected`, React rendered the state, SOCKS delivered 65536 bytes and the UI showed a real stats sample. Disconnecting from the UI returned it to “Disconnected.”

**Limits of the evidence**

1. **Long-term stats accuracy.** The five post-fix runs (§4.1) tested both the display of missing samples and the data path. All five used the same machine, day, Xray and daemon binaries, and loopback origin. They supply no evidence across machines, across networks or over extended sessions.
2. **Production Tauri transport (`src/transport/tauri.ts`).** This test environment could not run Tauri on hardware. The live runs used `unixSocket.ts`. They verified the UI against real events but did not run the packaged application.
3. **Capabilities absent from a running daemon.** On September 29 the daemon announced only `proxy_mode/stats/probe/subscriptions`. I tested the disappearance of controls for absent capabilities such as `probe`, `tun_mode` and `subscription_fetch` by injecting hello responses. **October 16 update:** the real daemon now also advertises `Capability::TunMode`, `NodeImport` and `SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:343-355`). It can no longer reproduce those absent-capability scenarios as described in the September record. The update adds no new runtime evidence.
4. **React `act(...)` warnings.** Two warnings occurred when live events arrived between test checks. All assertions passed. I did not eliminate the warnings or establish whether they correspond to a problem in a real browser.
5. **Historical UX regressions.** `IA.md` and `INTERACTION.md` map earlier lessons, including duplicate disconnect buttons, to the design. I did not run comparative regression tests for each behavior in the older version.
6. **Daemon readiness fix.** The race did not recur on my path in five runs. I did not independently rerun backend-3's multi-cycle `e2e_real_xray` assertion or perform mutation tests on `required_addrs`. Those checks belong to backend-3's acceptance work.

## 8. Conclusions

* Task D's live acceptance run measured real bytes and exited 0 (§2).
* Task E required recording failed attempts. The record includes the stale-binary and instrumentation failures and the intermittent StatsService readiness defect (§§3–4).
* After the fix, all five independent runs passed (§4.1).
* Each of the five truthfulness assertions failed when its input was deliberately changed (§5).
