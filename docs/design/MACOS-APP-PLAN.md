# macOS TUN helper

## 5. Helper protocol and networking interfaces

The daemon checks the helper protocol version with `Status` and calls `DiscoverPhysical` to find the uplink before generating the Xray configuration. `TunUp` creates utun, sets its addresses, installs bypass routes, and records the default routes to apply later. `TakeTunFd` passes the descriptor over the Unix socket with `SCM_RIGHTS`. Once Xray inherits the descriptor and reaches readiness, the daemon requests `CommitRoutes`. `TunDown` and `RestoreStale` use the session snapshot for teardown and crash recovery. The wire commands and public networking functions are defined in [xt-helperproto](../../crates/xt-helperproto/src/lib.rs) and [xt-macosnet](../../crates/xt-macosnet/src/lib.rs).

Two fixes from the upstream macOS reports matter for app integration:

- The TUN preflight ran before the helper had created the interface. Xray now validates the TUN configuration during startup with the actual descriptor. The daemon marks the received descriptor close-on-exec, and the process manager clears that flag before spawning Xray so the child can inherit it. [TUN connection flow](../../crates/xt-daemon/src/flow.rs) · [Xray process manager](../../crates/xt-datapath/src/lib.rs)
- The helper uses the socket peer's audit token to look up its signing identity. For ad-hoc builds, a running slice's code-directory hash must match a hash from the installed daemon. This handles universal binaries. The pinned daemon path refers to XrayTun.app. The launchd helper is installed separately, so replacing the app alone can leave an older helper running. [Helper peer verification](../../crates/xt-helperd/src/trust.rs)

## DNS and rollback in v1.2.5

The daemon supplies `198.18.0.2` as the tunnel DNS server. The helper's DNS setter rejects that address as a tunnel sentinel. A connection that reaches this step fails to commit. [Daemon DNS request](../../crates/xt-daemon/src/flow.rs) · [DNS validation](../../crates/xt-macosnet/src/imp/dns.rs)

The helper adds the pending default routes before setting DNS and saves the updated list of installed routes only after DNS succeeds. On a commit error, the daemon requests teardown. Rollback reads the on-disk snapshot, which can still list those routes as pending, and removes routes recorded as installed. The resulting route table after this failure still needs verification on a physical Mac. [Commit and rollback implementation](../../crates/xt-macosnet/src/imp/mod.rs)
