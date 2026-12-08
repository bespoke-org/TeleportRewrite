# Final verification record (lead)

> This record gives the commands the lead ran on the frozen tree after integration, their exit codes and key output. Historical console messages are translated into English.
> The [backend verification report](B3-E2E-EVIDENCE.md) and [live verification report](LIVE-EVIDENCE.md) record the individual runs. The original acceptance checklist is archived in `93917b7:docs/product/ACCEPTANCE.md`.

## 0. Tree at the time of verification

| Item | Value |
| --- | --- |
| Time | 2026-09-29 10:2x UTC |
| Contributors | Final verification started once all writers were inactive and no one was editing files. |
| Size | 13 crates, 8030 lines of Rust source and 1860 lines of Rust tests. The UI had 2838 lines of source, 962 lines of tests and 1187 lines of CSS. Documentation totaled 2904 lines. |
| Toolchain | Locally installed rustup/cargo 1.98.1, removing the dependency on GCP Cloud Run. Xray `26.3.27 linux/amd64`. |

## 1. Run all acceptance checks with one command

```bash
cd /Users/xbtg-/deepseek-harness/xraytun-next
CARGO_TARGET_DIR=/Users/xbtg-/deepseek-harness/.cargo-targets/lead bash scripts/verify.sh
```

Results from `/tmp/verify-final2.log` (`verify_exit=0`):

```
PASS       guard (automated checks for five invariants)
PASS       clippy (--workspace --all-targets -D warnings)
PASS       cargo test (entire workspace)
PASS       E2E: Xray process and measured traffic (e2e_real_xray)
PASS       UI: tsc --noEmit
PASS       UI: vitest
PASS       UI: vite build
All checks passed
```

`cargo test --workspace` ran 35 test binaries, including integration tests, with **128 passed / 0 failed**.
The UI reported **29 passed / 1 skipped**. The skipped acceptance test requires `XT_LIVE=1` and ran
separately (§3). `vite build` processed 45 modules and produced 16.91 kB of CSS.

## 2. Guard checks on a clean tree and an injected violation

* On the clean tree, `bash scripts/guard.sh` reported `GUARD PASSED` (crates=31 / ui=17 / violations=0 /
  warnings=0, 11 s).
* A temporary file, `crates/xt-contract/src/__guard_probe.rs`, containing `pub fn retry() {}` produced
  `GUARD FAILED` and identified the offending line. Removing the file restored `PASSED`.
* The guard itself had two documented defects. It initially flagged a Chinese word inside a block
  comment, which led to a token-based scan. Multiple substitution passes also misidentified `", "` as
  a string. A single tokenization pass fixed that issue and preserved line numbers.

In the contract crate, `crates/xt-contract/tests/wire.rs` passed all 8 tests. They round-trip every
Request/Response/Event/Frame variant through JSON and check the named keys on collection responses.
One test exercises the frontend team's reported defect: serde rejects an internally tagged newtype
variant that wraps a sequence.

## 3. Independent acceptance runs

| Who | Check | Result |
| --- | --- | --- |
| UX (independent) | Drove the actual UI with a daemon, Xray, AF_UNIX and SOCKS. Ran five consecutive times with `XT_LIVE=1`. | 5/5 exited 0. Each run received 65536 B and StatsService reported `downlink=131362`. Distinct `sampled_at_ms` values showed the samples were fresh. The UI displayed `128.3 KiB (131362 bytes)`. |
| UX (independent) | Applied a negative control with `XT_TEST_MUTATE` to each of the five truthfulness assertions. | All five mutations caused the corresponding check to fail. UX found and corrected an earlier version of A4 that always passed. |
| backend-3 | Loopback E2E with Xray: connect → SOCKS → stats → switch (new PID) → transfer again → disconnect (PID disappeared) → probe TTFB. | All three cycles produced a stats sample. |
| backend-2 | Tested a daemon with `xt-cli` and ran `xray run -test` on three generated configurations. | All three returned `Configuration OK.`. An unknown node returned `not_found`. With `--timeout-ms 1`, the command exited with an `io` timeout. |

## 4. Integration fix for the timing of Connected and the first stats sample

Before the freeze, `verify.sh` intermittently failed the E2E assertion that a Status request immediately
after Connected must return a sample. Two of eight runs failed in one batch. The standalone E2E test
also failed at least once.

Two timing issues affected state publication. Retrying alone could not resolve them:

1. `flow.rs` called `commit(CoreReady)` to publish **Connected** before `StatsClient::connect(...)`.
   The UI requests Status as soon as it sees Connected. During that interval, Status returned
   `stats=None` and the UI displayed “not sampled.”
2. A successful h2 handshake did not guarantee that the gRPC service could answer yet. The API port
   could pass its TCP readiness check while the first query still failed.

The fix followed I1/I2 (no sleeps, retries or fallbacks):

* Install the stats connection before publishing Connected.
* Include one successful counter query in readiness. If it fails, wait for the **next core log line**
  before querying again. The core logs queries, so actual events advance the loop. A `timeout_at`
  deadline also bounds the wait for a silent core. If the stats service stays unavailable throughout
  that window, emit a Notice and keep the “not sampled” state. A zero value would misrepresent an
  unavailable measurement.

After both changes, `e2e_real_xray` passed **20 consecutive runs** (`PASS=20 FAIL=0`). The original
race surfaced in a batch with two failures out of eight runs. An intermediate fix that only reordered
publication still failed twice in eight runs, prompting the change to counter-query readiness.

> The lead changed `crates/xt-daemon/src/flow.rs` (originally owned by backend-3) after all writers
> stopped, then reran clippy, the workspace tests, E2E, guard and the full UI checks.

## 5. Items outside the verified results

| Item | Evidence gap | What verification requires |
| --- | --- | --- |
| macOS TUN and privileged helper | Outside the scope of this run and unimplemented at the time. The development machine ran Linux. | A physical Mac, the helper and on-device acceptance. |
| Running on macOS | A cross-target `check` established target availability for `aarch64-apple-darwin`. No macOS binary ran. | A physical Mac. |
| Tauri production transport (`tauri.ts`) | The environment had neither Tauri nor macOS. Live acceptance used `unixSocket.ts`, and the Rust side lacked an `xt_daemon_request` command. | A packaged app on a physical machine. |
| Remote subscription fetching (http/https) | This run omitted fetching and did not advertise `subscription_fetch`. **2026-10-16 update:** The implementation now advertises `Capability::SubscriptionFetch` (`crates/xt-daemon/src/lib.rs:354`) and fetches via `/usr/bin/curl` (`crates/xt-daemon/src/subs.rs:196`). The state file `subscriptions.json` has mode 0600. This update records a code change only, with no additional test run. | The earlier prerequisite no longer applies. **2026-10-16 update:** The implementation invokes `/usr/bin/curl` by absolute path and adds no dependencies. All other entries in this section still apply. |
| Default online probe target (Cloudflare generate_204) | Only the loopback target ran, keeping tests independent of external network access. | Permission for tests to use the network. |
| UI appearance and contrast | Contrast was calculated by formula, without sampling a browser rendering. No screenshots were taken. | A physical machine and screenshots. |
| unixSocket transport in a non-Tauri browser | By design, it fails with `transportError(io)`, as documented in the code. | — (expected behavior) |

## 6. Other recorded details

* The live test produced two React `act(...)` warnings. UX recorded them as test instrumentation issues
  that did not affect assertions.
* `xt-cli subscriptions` provided read-only access. At the time, `add/refresh` always exited 2 and
  reported that the capability was undeclared. **2026-10-16 update:** `add-subscription`,
  `refresh-subscription` and the new `import-nodes` command now send requests to the daemon
  (`crates/xt-cli/src/lib.rs:184`, `:192`, `:202`). A missing `--socket` is a usage error
  (exit 2, `lib.rs:124-127`). A failed connection is an I/O error (exit 1). The earlier behavior
  above describes 2026-09-29.
* The workspace was committed as the `xraytun-next/` subtree on branch `xraytun-next-v1` of the
  same repository (§7.5). Both the files and the commit messages contain the evidence. No lines in
  the old `xray-tun/` tree (v0.9.2) changed during this work.

## 7.5 Release pipeline for the Linux core binaries

The root `release.yml` builds the macOS application (dmg/zip, notarization and site) on `macos-14` and
takes tens of minutes. This branch delivers linux-x86_64 `xt-daemon` and `xt-cli` binaries. Its Ubuntu
build takes a few minutes. Independent pipelines keep the two releases from blocking each other.
The Linux workflow is `.github/workflows/xraytun-next-release.yml`.

The local personal access token lacked Releases permissions. A publish attempt returned 403
`Resource not accessible by personal access token`. The repository's workflow token has
`contents: write`, the same permission the root `release.yml` already uses. Git tracks the source,
and the binaries are Release assets identified by SHA-256. The root `.gitignore` already excludes
large third-party artifacts.

Release commands:

```bash
git tag -a xraytun-next-v1.0.0 -m "..." <commit>
git push origin xraytun-next-v1.0.0        # Pushing the tag runs guard → clippy → tests with Xray → build → publish
```

Assets from the prerelease at `https://github.com/harodggg/xrayTun/releases/tag/xraytun-next-v1.0.0`:

| Asset | Bytes | sha256 |
| --- | --- | --- |
| `xraytun-next-1.0.0-linux-x86_64.tar.gz` | 2,826,693 | `30dd0da73e8d4141b47b8ebe20b55d2f42a577a13e1ffd97a896bcd109644de9` |
| `SHA256SUMS.txt` | 105 | — |

The release assets were downloaded and passed `sha256sum -c`. The extracted `xt-daemon` and `xt-cli`
binaries then completed the full smoke test. Connection took 71 ms, SOCKS delivered 65536 bytes
matching the origin's payload and SHA-256, StatsService reported `stats uplink=96 downlink=131492`,
and the PID disappeared after disconnect. The release notes include the same checklist.

## 7.6 Two failures first detected in CI

| # | Failure | Cause | Fix |
| --- | --- | --- | --- |
| 1 | All three `xt-xrayconf` acceptance tests using the real core failed in CI. | E2E tests read `XT_XRAY_BIN`, contract acceptance tests read `XRAY_BIN`, and both used absolute paths from the developer's machine as defaults in the public repository. | Standardize on `XT_XRAY_BIN`, continue accepting the old `XRAY_BIN`, then look for `xray` on `PATH`. Remove hardcoded paths and fail the test explicitly if Xray cannot be found. |
| 2 | Three `xt-datapath` tests reported `Text file busy (os error 26)`. | libtest runs each test in a separate thread. While thread A was writing a fixture script, thread B called `fork()` and its child inherited the writable file descriptor. Thread A's subsequent exec of the file was denied. Renaming a temporary file kept the same inode and could not solve this. | Use an in-process lock (`FIXTURE_LOCK`) to serialize tests that spawn processes. The fixture creation function returns the lock guard to the caller. The code documents why an async lock cannot solve this and uses `#[allow(clippy::await_holding_lock)]`. |

Both cases compiled and passed locally. CI reproduced the failures before their causes were understood.

## 8. Reproducing the checks

```bash
export RUSTUP_HOME=/Users/xbtg-/deepseek-harness/.rustup
export CARGO_HOME=/Users/xbtg-/deepseek-harness/.cargo
export PATH="$CARGO_HOME/bin:$PATH"

cd /Users/xbtg-/deepseek-harness/xraytun-next
bash scripts/verify.sh                 # Full suite, including the Xray E2E test and UI checks
bash scripts/verify.sh --fast          # Guard, clippy and unit tests only

# Live acceptance (daemon and UI)
cargo build -p xt-daemon
cd apps/ui && XT_LIVE=1 XT_SOCKET=/tmp/xraytun-live.sock npx vitest run tests/acceptance/live-daemon.test.ts
```
