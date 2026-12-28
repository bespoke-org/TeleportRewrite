# Architecture

The [Mac app](../macos/Sources/App/Connection/) and [CLI](../crates/tp-cli/src/) share one [daemon session](../crates/tp-daemon/src/session/) over [local IPC](ipc.md). Quitting either client leaves Xray running.

```text
TeleportMenuBar ─┐
                 ├── Unix socket ── tp-daemon ── child process ── Xray
tp ──────────────┘                       │
                                    Unix socket
                                         │
                                    tp-helperd ── macOS network settings
```

[IPC handlers](../crates/tp-daemon/src/ipc.rs) queue commands for one task. [tp-state](../crates/tp-state/src/lib.rs) computes transitions. The task owns Xray and [cleanup](../crates/tp-daemon/src/session/cleanup.rs). A switch stops the old connection before starting its replacement. Disconnect cancels the replacement. Never substitute another portal or fall back from VPN to proxy.

The [catalog](../crates/tp-daemon/src/catalog.rs) resolves saved IDs against current sources. If a refresh removes the selected portal, the daemon keeps its ID until the user chooses another. Conflicting DNS policies for the same ID prevent connection, even if only one source specifies DNS.

## Routing

[Local TCP rules](../crates/tp-xrayconf/src/routing.rs) win in this order: exact domain, longest suffix, single IP, longest CIDR prefix, GeoSite, GeoIP. The selected provider's rules follow in order, across all portals. A refresh that changes provider rules or sniffing settings disables that set until reapproved. Unmatched traffic uses the selected proxy. Direct exposes your IP unless the VPN [kill switch](macos.md#kill-switch) redirects it through the tunnel.

`tp routing get` lists local rules and provider sets. Use `tp routing preview` to inspect a set. Edits affect new connections only. `routing_busy` means nothing changed. `routing_not_applied` means the daemon saved the edit but couldn't confirm it. Reconnect if `unconfirmed` persists.

`tp routing check site.test` predicts VPN routing for HTTPS over TCP/443 without DNS or a site request. "Depends on IP" means an earlier IP rule could change the result. Pass `--proxy` for hostname-only checks, even when a proxy is active. Without TLS sniffing, the active VPN ignores the name. [Group checks](../crates/tp-daemon/src/session/check.rs) run locally because Xray's `TestRoute` can advance the balancer.

With TCP rules active, VPN mode blocks new UDP/443 flows to encourage TCP fallback. Xray can reuse an existing UDP route across ports, bypassing that block or [profile DNS](macos.md#profile-dns).
