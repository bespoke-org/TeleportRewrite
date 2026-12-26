# How Route Check predicts HTTPS routes

[Route Check](macos.md#route-check) and `tp routing check` ask which route a new HTTPS connection over TCP/443 would take. They don't resolve the name, contact the site or inspect traffic. They assume TLS, so BitTorrent rules don't match. HTTP/3 uses UDP and is outside this check.

## Which rules are checked?

The [session owner](../crates/tp-daemon/src/session/check.rs) handles [IPC v17 `check_domain`](ipc.md#route-check). The app follows the active mode and defaults to VPN when disconnected. The CLI defaults to VPN unless you pass `--proxy`.

| Session for the requested mode | How Teleport checks |
| --- | --- |
| Connected VPN without TLS sniffing, including a group | Ignore the name. Only an IP rule can change the default route. |
| Connected single portal in other cases | Ask the running Xray `TestRoute` for the hostname, then account for possible IP matches in VPN mode. Xray can evaluate GeoSite regular expressions but doesn't identify the matching rule. |
| Connected automatic group in other cases | Evaluate the confirmed policy locally. Calling `TestRoute` could advance the round-robin balancer even without opening a connection. |
| Disconnected or connected in another mode | Evaluate the saved policy locally for the requested mode. |

A rule edit replaces the running policy for new connections without restarting Xray. The generated `xray.json` still describes startup. If `get_routing` reports `unconfirmed: true`, show the saved rules with a warning. A check can return `routing_busy` during an update. If the replacement couldn't be confirmed, a check in the active mode returns `routing_not_applied` rather than guessing. Reconnect to load the saved rules.

## What the hostname tells you

A proxy check models a client that sends the hostname without an IP, even offline. In VPN mode the checker normally assumes Xray can see the TLS server name alongside an unknown destination IP. Whenever sniffing is enabled, [Teleport sets `routeOnly: true`](../crates/tp-xrayconf/src/lib.rs) so a sniffed name can match a rule without replacing the original dial target. That keeps the IP available if you add an IP rule later. A real request can hide the name or use a cached address.

For example, consider these provider rules in order, with the VPN kill switch off:

1. `192.0.2.0/24` → Direct
2. `full:site.test` → Block
3. All other traffic → Selected Proxy

A proxy check for `site.test` reports **Block**. A VPN check reports **Depends on IP** because a connection to `192.0.2.11` could go Direct. With TLS sniffing off in the active VPN, the choice is between Direct and Selected Proxy, never the name-based block. Remove the IP rule and the same VPN check reports **Selected Proxy**.

The [local checker](../crates/tp-daemon/src/routing/predict.rs) considers possible IP and unresolved GeoSite matches before the first definite name match or fallback. It compares effective actions after kill switch remapping. If they agree it can report the route without claiming a particular rule won. A GeoSite regular expression that could change the result can leave it **Unknown**. **Depends on IP** is conservative: it doesn't mean DNS returned different routes or even that the name resolves.

## DNS and UDP limits

The destination portal supplies the session's DNS settings, not the routing source. Route Check doesn't query profile DoH, Xray DNS or the system resolver. A browser can use its own DNS or reuse a connection that predates an edit. VPN mode blocks new UDP/443 flows while TCP rules are active to encourage TCP fallback. Apps can reuse an existing UDP route across ports, [even for DNS](macos.md#profile-dns). A prediction doesn't establish which route the browser used.

## Isolated engine experiment

Feasibility study, 2026-12-25. Tested the bundled macOS arm64 Xray 26.11.9 (676eaf6) with synthetic policies, Unix sockets and a loopback DNS stub. No changes to the running tunnel, no user configuration, no external lookups or website connections. These tests exercise route selection, not the browser, packet sniffing or an actual VPN.

The pinned [RPC schema](https://github.com/XTLS/Xray-core/blob/v26.11.9/app/router/command/command.proto#L13-L29) accepts a domain, target addresses, port, inbound tag, network and protocol. [TestRoute](https://github.com/XTLS/Xray-core/blob/v26.11.9/app/router/command/command.go#L83-L96) calls the core's route picker, not an outbound connection. This does **not** make arbitrary configs offline: [the router](https://github.com/XTLS/Xray-core/blob/v26.11.9/app/router/router.go#L188-L219) may resolve names, use balancers or fire webhooks. Use generated matchers only.

Reproduction: start the bundled binary with JSON on stdin and the bundled Resources as XRAY_LOCATION_ASSET. Use api.listen on a Unix socket in a private temporary directory, RoutingService only, no traffic inbounds, one blackhole outbound, no DNS, AsIs, no scripts, balancers, probes or webhooks. Send unary gRPC /xray.app.router.command.RoutingService/TestRoute with PublishResult false, inbound tun (synthetic tag), TCP, port 443, protocol tls. Use distinct outbound labels as results; no real outbound endpoints are needed.

Rules in order for that inbound and TCP: BitTorrent → torrent; 192.0.2.0/24 → direct; 2001:db8::/32 → v6; geoip:private → private; domain:site.test → block; geosite:category-ru → ru; geosite:aws → site; fallback → proxy. The values in the right column are test labels, not routes from a real subscription.

| Inputs | Observed label |
| --- | --- |
| site.test, no IP / 192.0.2.11 / 11.0.0.5 | block / direct / block |
| site.test, both preceding addresses, either order | direct |
| site.test, 10.4.0.1 / 2001:db8::1 | private / v6 |
| site.test, protocol bittorrent | torrent |
| no name, 11.0.0.5 | proxy |
| www.ozon.ru, name only / with 192.0.2.11 | ru / direct |
| a.awsdns-42.com / a.awsdns-xx.com | site / proxy |

The [IP matcher](https://github.com/XTLS/Xray-core/blob/v26.11.9/app/router/condition.go#L89-L104) accepts any address in the set. One call for the whole DNS answer loses information. With a static DNS mapping to 192.0.2.11, IPIfNonMatch and a final catch-all, a name-only check selected the domain rule or fallback, not the earlier CIDR. IPOnDemand changed both outcomes to direct. Never change the live routing strategy to make the preview work.

Three starts per configuration: first result in 19–28 ms for the small AsIs policy, 23–25 ms after prepending **one batched rule** with 4,096 exact names. 100 additional sequential checks took 6–9 ms per batch. These are local observations, excluding DNS, not a bound for unbatched or large provider lists. The [local GeoSite parser](../crates/tp-xray/src/geo.rs) treats regex entries as uncertain. Scanning the shipped geosite.dat protobuf found 46 of 1,570 groups containing regexes (394 entries, 171 distinct patterns); category-ru had none.

The experiment used a separate process. In production, `RoutingService` shares the [session's private Unix socket](../crates/tp-daemon/src/session/connect.rs) with `StatsService`, never a loopback TCP listener. The service also permits rule replacement and balancer overrides. The [generated policy](../crates/tp-xrayconf/src/routing.rs) ends with a catch-all so the hostname-only check doesn't need a DNS retry. Don't assume the same for arbitrary Xray configurations.

A separate DNS experiment used a Unix dokodemo-door TCP inbound, a DNS outbound intercepting query types 1 and 28, and a tagged upstream restricted to a loopback stub. Two runs returned two synthetic A records and one AAAA record each. This isn't part of Route Check. The experiment didn't test a live portal, teardown or [system resolver fallback](dns-trial.md).
