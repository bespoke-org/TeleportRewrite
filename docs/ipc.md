# Local IPC

The [Rust protocol](../crates/tp-contract/src/protocol.rs) defines the wire format. Update the [Swift codec](../macos/Sources/DaemonClient/DaemonProtocol.swift) and [protocol tests](../macos/Tests/DaemonClient/DaemonProtocolTests.swift) together when changing a shared operation.

## Client connections

On macOS, open Teleport to start the LaunchAgent (`tp-daemon --user-service`). The menu bar app and `tp` use the same socket at `$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock`. After [installing the command line tool](macos.md#command-line-tool), run `tp status` or `tp portal list` without specifying a socket.

For a standalone daemon, pass `--socket` before or after the command. The CLI only tries the specified path. Other platforms require this option. The Swift app and `just cli` also accept `TP_SOCKET`. An explicit `--socket` takes precedence in `just cli`.

Each Unix stream carries UTF-8 JSON frames prefixed by a four-byte unsigned big-endian payload length. The maximum payload is 1 MiB. The first request on every connection must be a hello.

```json
{"kind":"request","id":1,"request":{"op":"hello","client_version":"development","protocol_version":17}}
```

1. Match each response to its request ID on the same socket. Keep each ID unique until its terminal reply. A protocol version mismatch ends the connection. The hello response advertises capabilities. Clients should offer only supported operations.
2. To observe live changes, subscribe to `state` and `notice` before requesting `status`. The initial snapshot supersedes earlier state frames. Event sequence numbers start at 1 per connection. A gap means the client should report missing events and refresh its snapshot.
3. Read `list_nodes` and `get_settings` for the picker. Use node IDs because display names can repeat. For remote subscriptions, the picker also reads `list_subscriptions` and uses the provider title or hostname unless the user chose a name. Subscription URLs can contain credentials. A successful `patch_settings` confirms a saved selection immediately.
4. For `connect`, `switch_node` and `disconnect`, an `accepted` reply starts the wait for completion. The daemon sends a final `status` response or an error on that request ID. An initial error rejects the request immediately. Include the expected `mode` in `switch_node`. The daemon rejects a mismatch before saving the target or stopping the current session. For a successful connect or switch, verify `connected`, the target ID and the requested mode. The [Linux daemon](../README.md#linux) advertises `proxy_mode` and rejects `tun` requests before changing the selection. A switch during recovery confirms the saved target with `waiting_for_network` or `reconnecting`. The CLI reports this with a nonzero exit code because the VPN is still unavailable.
5. After losing the observation socket, reconnect, subscribe and fetch a fresh snapshot. Never replay a command merely because its reply was lost.

For local diagnostics only, add `"diagnostics":true` to the hello request. The daemon includes a `diagnostics` object with `portal_count`, `xray_available` and `helper_available`. The daemon checks its configured executable without launching it. On the managed macOS socket it requests helper status with a two-second timeout. Standalone daemons skip the helper and send `null`. Ordinary handshakes perform neither check.

Only `tp daemon events` subscribes to broadcasts in the CLI. The menu observes state and notices on a separate connection. A delayed notice, a concurrent change or a scheduled probe cannot complete another request. Every Rust client reserves room for a recovered snapshot plus the daemon’s full backlog because subscriptions can change after the handshake.

The daemon assigns sequence numbers after filtering events for each client. Overflow in the shared buffer therefore leaves no sequence gap. If a subscriber to `state` missed the latest connection state, the daemon sends that snapshot before the retained events. All retained events keep their original order. Earlier lost transitions, logs, notices and probe results cannot be replayed.

During a manual switch the daemon reports `disconnecting` on the old node, then `connecting` on the replacement. It publishes `disconnected` after cancellation or failure once cleanup finishes. The disconnect reply also waits for cleanup. Disconnecting during a switch ends the switch request with a conflict. Losing the command socket leaves the outcome unknown. Check `status` before deciding whether to try again.

Notices are broadcasts and omit the originating request ID. The Swift client checks the capabilities required for portal changes. It does not check sequence gaps. The [Rust client](../crates/tp-ipc/src/lib.rs) checks event sequences.

A `datapath_unavailable` error with `detail.reason` set to `xray_unavailable` means the daemon could not find or use the Xray executable. Other datapath failures, such as a DNS lookup failure, do not imply a damaged installation.

## Portal latency

With `probe_cache`, send `{"op":"cached_probes","node_ids":["n1"]}` for up to 256 IDs per request while loading the picker. This returns measurements without changing the queue or contacting portals. Separate replies keep the catalog within the frame size limit.

The macOS menu reads a snapshot when the panel opens. With the `probe` capability, send `probe_nodes` to start a manual check. After `accepted`, expect one reply like `{"result":"probe","sample":{"node_id":"n1","ttfb_ms":12,"at_ms":123}}` per requested ID in completion order, followed by `{"result":"ok"}`. Each reply uses the original request ID. Individual measurement failures appear in `sample.error`. Observers still receive `probe` events from both scheduled and manual checks. Only the requester receives errors for unknown IDs. Closing the requesting socket cancels outstanding manual probes. Connection changes continue independently of the caller.

Every portal follows the same 24-hour interval, including failed probes. The background scheduler takes up to eight due portals per minute. It skips missed ticks after sleep. Opening or scrolling the picker leaves the schedule unchanged. Only an explicit probe can repeat a fresh measurement.

The daemon keeps results in memory. Restarting it clears all measurements. Changing a portal’s outbound configuration clears its previous result. Changing only the profile DNS policy keeps it because probes use the current system resolver.

Automatic probes pause during connection changes. While connected, Teleport binds the temporary Xray process’s portal connections to the physical interface selected during tunnel setup. This measures the direct path and exposes the uplink’s public IP to each portal provider, including providers you haven’t selected. Hostname resolution still uses the current resolver. During tunnel setup the helper requests default routes scoped to that physical interface. Other apps explicitly binding to that interface can also use it. Ordinary IPv4 and IPv6 traffic continues through the tunnel. If the bound route is unavailable, the daemon returns a local error without caching a portal failure, and the picker keeps the previous measurement.

Checks send an HTTP request through each portal to `http://cp.cloudflare.com/generate_204` by default. For offline tests use synthetic loopback portals and a local target such as `--probe-url http://127.0.0.1:8080/`.

## Kill switch

IPC v11 adds the macOS `kill_switch` capability. While disconnected and unblocked, send `{"op":"patch_settings","patch":{"kill_switch":true}}` to opt in. Send `false` to opt out. The preference in `get_settings` defaults to false. The daemon serializes changes with connection requests.

Read `kill_switch` from status and state events. An absent field means off. `enabled` is the saved preference without an active filter. `armed` means the helper confirmed the filter. Show the blocking warning when armed without a connected tunnel. `unknown` means Teleport cannot confirm the filter. Warn the user without claiming protection.

Use `connect` to retry. An explicit `disconnect` releases protection even if the tunnel has stopped. Wait for the final reply and confirm both `disconnected` and an absent or `enabled` kill switch. The daemon reports `unknown` while the helper releases the filter or rechecks it after an interrupted startup. A timeout does not establish that direct traffic is allowed.

## Tunnel recovery

IPC v7 adds two TUN stages. During `waiting_for_network` the Mac lacks a primary network path or macOS reports that [guest Wi-Fi sign-in](macos.md#guest-wi-fi) is pending. During `reconnecting` the daemon waits for changes to settle and rebuilds the tunnel. Both carry the intended `node_id` and accept `disconnect` and `switch_node`. A switch stops the old portal and replaces the recovery target. When the snapshot shows the new target, the picker can accept another change. Wait for `connected` on that target before showing the VPN as connected.

During a TUN session the daemon watches the primary interface and each family’s router and local addresses. It ignores IPv6 link-local addresses and address ordering. Once a second it checks the macOS wake timestamp so a wake on the same network also triggers recovery. It waits one second after the last change, up to four seconds per burst. Before creating a replacement tunnel it checks that the kernel defaults match the observed interface and both routers, including which families are available. It can retry DNS resolution and route discovery after two and five seconds. A failed startup ends in `disconnected` with `last_error` once cleanup succeeds. Proxy sessions and disconnected clients ignore these events. A failure with `last_error.detail.reason` set to `route_unavailable` refers to the local network route, even when the error code is `not_found`.

## Portal management

Teleport accepts an Xray JSON object with an outbound list or an array of independent profiles. Each array entry describes one proxy or one automatic group. Teleport uses `remarks` for the portal name, falling back to a useful tag or the endpoint. Teleport controls listeners and API routing. It uses [profile DNS](macos.md#profile-dns) when supplied and its default DNS behavior otherwise. Remote subscriptions can supply [provider TCP routing](#provider-tcp-routing).

In proxy mode, SOCKS and HTTP clients (including CONNECT) share `socks_listen`, which defaults to `127.0.0.1:1080`. Xray accepts both protocols on the same loopback port, with no authentication and UDP enabled for SOCKS. TUN mode opens no local proxy. Teleport assigns inbound tags (`socks` or `tun-in`), user level 0 and the local log level. Xray exposes `StatsService` and `RoutingService` on a Unix socket in a private per-session directory with mode `0700`. The API no longer uses the next TCP port. Keep it private because it can replace routing rules. Imported listener settings cannot override these choices. Teleport allocates any additional loopback ports for profile DNS.

Both modes use the destination profile's first SOCKS inbound for `sniffing.enabled` and HTTP/TLS entries in `destOverride`. Teleport disables sniffing when the policy uses nonstandard capitalization for these keys, requests metadata only or excludes domains or IPs. Without an explicit policy, TUN sniffs HTTP and TLS and proxy mode leaves sniffing off. Probes and the API never inherit sniffing.

When sniffing is enabled, Teleport forces `routeOnly: true` at startup, even with no rules or an explicit `false` in the profile. A live edit can add IP rules but can't change the inbound. Keeping the original destination lets Xray match both an IP and a detected HTTP Host or TLS server name. The tradeoff is that Xray no longer substitutes the detected name for the original dial target.

A group has one balancer and a final `tcp,udp` rule pointing to it. The picker shows one portal with protocol `balancer` and a server count. Xray chooses among up to 64 tagged proxies using `leastLoad`, `leastPing`, `random` or `roundRobin`. Prefix selectors, cost rules, fallback and observer settings stay local to the group. The daemon probes each group in its own Xray process. Teleport saves the burst `connectivity` URL but disables the direct network request at runtime. Member health checks still go through their respective proxies. A group ID uses the name and sorted member endpoints, so changing the member addresses can require selecting the updated portal again.

Before TUN setup the daemon resolves the group's hosts and prepares bypass routes for their IPv4 addresses. An unresolved member is excluded for this connection. If the named fallback cannot resolve, the first resolved member becomes the temporary fallback. Setup fails if no proxy resolves. Reconnecting retries the saved group.

An array import skips unsupported profiles as a unit, including every member of an unsupported group. Identical portals appear once. If different configurations share a protocol, endpoint and name, Teleport skips the conflicting entries to keep selection independent of array order. A successful partial import or refresh emits a warning notice with the count and first 20 skipped positions (one-based), also available through `tail_logs`. An invalid document or an array with no usable portals fails and leaves the previous subscription intact.

VLESS links follow the [Xray share link proposal](https://github.com/XTLS/Xray-core/discussions/716) for these options. Percent-encode JSON query values once.

- XHTTP `extra` accepts `xPaddingBytes` and an `xmux` object. Teleport preserves XMUX settings, including ranges and explicit zeros. Xray validates them when probing or connecting. Keep `host`, `path` and `mode` outside `extra`. Teleport limits link padding to 64 KiB to bound allocations per request.
- TLS `vcn` specifies certificate names independently of SNI. `pcs` supplies SHA-256 certificate pins. [Xray accepts a matching leaf pin without a separate name check](https://github.com/XTLS/Xray-core/blob/v26.11.9/transport/internet/tls/config.go#L294-L331). VLESS links cannot disable certificate verification.
- `fm` accepts one TCP `fragment` for `tlshello` with `length` and optional `delay` and `maxSplit`. XHTTP with only `h3` in ALPN uses UDP and cannot apply a TCP fragment. Unsupported fields in the fragment fail the link import. Use complete Xray JSON for other transport settings.

Use an Xray JSON profile for outbound Mux and XUDP. Teleport preserves the `mux` object on each outbound, including group members. VLESS links with Mux or XUDP query parameters fail import to avoid silently dropping a traffic policy.

Hysteria 2 imports accept Xray JSON with `protocol: hysteria`, flat `settings.address` and `settings.port`, version 2 in both `settings` and `streamSettings.hysteriaSettings`, and authentication in `hysteriaSettings.auth`. The transport must use Hysteria over TLS. Teleport preserves the outbound, including SNI, HTTP/3 ALPN, certificate pins and `finalmask.quicParams`. Xray 26.11.9 uses [Go TLS and QUIC](https://github.com/XTLS/Xray-core/blob/v26.11.9/transport/internet/hysteria/dialer.go) with Chrome QUIC emulation by default. A stored TLS fingerprint such as `firefox` does not select a TCP uTLS handshake for QUIC.

Single-port [Hysteria 2 links](https://v2.hysteria.network/docs/developers/URI-Scheme/) work standalone and in plain or Base64 lists. Both `hy2://` and `hysteria2://` default to port 443, the server hostname for SNI and `h3` ALPN. Use percent-encoded credentials or `user:password`. Links support `sni`, `pinSHA256`, `fp` and Salamander with `obfs-password`. Teleport rejects insecure TLS, port ranges and unknown link options. Clash YAML support is unchanged.

The `import_nodes` reply is `{"result":"nodes_imported","ids":["n1","n2"]}`. It lists only newly added standalone IDs in input order. A duplicate-only import with matching DNS policies returns an empty array. A different DNS policy for an existing manual ID rejects the entire import. The app applies a custom name when there is exactly one new ID.

The `add_subscription` reply is `{"result":"subscription_added","id":"1ac6d581-4eed-478a-983a-94b2666dd89d"}`, regardless of how many nodes it contains. The daemon generates a fresh UUID for each new subscription. If a previously unreadable file contains a routing approval, retry the import while disconnected. Otherwise the daemon returns `conflict` without writing the file. Use the returned ID for refresh and deletion. A refresh normally returns `ok`. See [live routing errors](#provider-tcp-routing) for changes saved before an error.

Each `list_subscriptions` entry can include an optional `announcement`. Display it as untrusted plain text. The daemon prefers the final response’s `announce` header and falls back to a `#announce:` line in a plain or Base64-encoded link list or a leading Clash YAML comment. Both accept UTF-8 text or a `base64:` value. Saving a refresh replaces the message or clears it if no valid notice remains. A failure before saving leaves the portals, metadata and last successful fetch time unchanged. The daemon ignores legacy subscription errors and drops them on the next successful write to the subscription file.

The optional `profile_title` field names the subscription as a whole. The daemon reads the final response’s `profile-title` header as plain UTF-8 or `base64:` text. Saving a refresh clears a missing or invalid title. A failure before saving preserves the last valid title.

The optional `support_url` and `profile_web_page_url` fields come from the final response’s `support-url` and `profile-web-page-url` headers. Each must be an absolute HTTP or HTTPS URL with a host, no embedded credentials and at most 4096 bytes. Saving a refresh clears each missing or invalid link independently. A failure before saving preserves both. Treat these links as private, untrusted input. Never log them or open them without an explicit user action.

The optional `usage` object reflects account-wide figures from the last successful fetch’s `subscription-userinfo` header. `used_bytes` sums upload and download when both are valid. A zero `total_bytes` means unlimited. A missing or null value means unknown. `expires_at_ms` converts positive Unix seconds to milliseconds. Invalid fields are ignored independently, and a successful refresh without data clears earlier figures.

The picker uses `list_nodes` without a `source` to show each destination once. Settings passes `"source":{"kind":"manual"}` to list standalone nodes. A source of `{"kind":"subscription","id":"1ac6d581-4eed-478a-983a-94b2666dd89d"}` selects one subscription. The daemon filters before deduplicating IDs, so a shared node appears in each source’s own list.

IPC v8 adds the `portal_sharing` capability. The standalone list includes `"shareable":true` for portals with a saved original link. It omits the redundant `source` field to stay within the frame limit. The unfiltered picker list keeps `source` and omits sharing hints. Only request the link when the user chooses Share. Send `{"op":"share_link","target":{"kind":"portal","id":"…"}}` for a standalone import or use `"kind":"subscription"` with a remote subscription ID for the entire provider URL. The daemon looks up standalone portals only in manual imports, even if a subscription contains the same node ID. Local files have no shareable subscription URL. The `{"result":"share_link","link":"…"}` response returns the original URL unchanged and can contain credentials. Keep it out of logs and persistent UI state.

Use `delete_node` with `node_id` for manual imports and `delete_subscription` with `id` for remote subscriptions. Both return `ok` on success. The CLI exposes them as `just cli portal delete <id>` and `just cli subscription delete <name-or-id>`. The daemon rejects deletion during connection changes or when the target supplies the active connection. The `local` subscription belongs to the external file and cannot be deleted through IPC.

### Provider TCP routing

In IPC v17 each routing request has its own capability named after its `op`. The daemon saves changes first. While connected, it replaces the running Xray policy if needed before returning `ok`. This includes changes caused by refreshing or deleting a subscription. New TCP connections use the new rules without a restart. Open connections can keep their previous route. The destination portal, DNS configuration and sniffing settings stay fixed for the session. The [daemon](../crates/tp-daemon/src/session/live.rs) sends the complete routing section through `xray api adrules` on stdin. It rebuilds from saved rules on startup rather than rewriting the running session's `xray.json`.

Read `get_routing` after an edit or a lost reply. Don't replay an edit just because the reply was lost.

- `conflict` with `detail.reason: "routing_busy"` means the session couldn't accept the operation during a connection change, another routing operation or a catalog or settings update. No routing edit was saved. Wait and retry.
- `datapath_unavailable` with `detail.reason: "routing_not_applied"` means the change **was saved** but the daemon couldn't confirm the active rules. Don't assume either policy is live. A check in the active mode also returns this error while the rules remain unconfirmed. Reconnect to load the saved policy.
- `get_routing` reports `unconfirmed: true` while a replacement is pending or couldn't be confirmed. The field is omitted when false. Show a warning next to the saved rules even if this client didn't make the edit. The flag survives truncation of the source list. A successful replacement or fresh connection clears the warning.

#### Routing operations

- `get_routing` returns `routing` with `local_rules` in insertion order and `sources` in subscription order. Each source has a `source` key, a `selected` boolean and a nullable `portal`. Use subscription names from `list_subscriptions`; append the first portal name only for a subscription with multiple distinct ordered policies. Two policies with identical rules but different sniffing settings count as distinct for approval. If the list exceeds the frame limit, `sources_omitted: true` means only the selected source, if any, and all local rules were returned.
- `list_provider_rules` takes the source and a zero-based row offset. The `provider_rules` response contains ordered `rules` with `kind`, `target`, `route` and a separate `total` row count. Kinds are `exact`, `subdomains`, `contains`, `geosite`, `geoip`, `ip`, `cidr` and `protocol`. For GeoSite and GeoIP rows, `target` contains just the group name. Increment the offset by the number returned. Listing rules is independent of selecting a set.
- `set_routing_source` replaces the global selection. Pass the exact source key, or explicit `null` to disable provider rules only. The one-based policy number is valid only for the indicated fetch. A stale preview or approval returns `conflict`. A missing GeoIP or GeoSite group returns `invalid_request` without changing the saved selection. Refresh carries approval forward by matching ordered policy and sniffing settings, never by position. A lost match clears approval with a warning. Deleting the provider clears approval as well. If the daemon couldn't read the saved subscriptions at startup, even Off returns an I/O error until the catalog loads successfully. An empty list in memory doesn't prove that a saved exception has been revoked.
- `add_local_rule` takes a row with `kind`, `target` and `route`. Local kinds are `exact`, `subdomains`, `ip`, `cidr`, `geosite` and `geoip`. The daemon converts international names to ASCII, folds case and strips a final dot. Supply bare GeoSite or GeoIP codes, an IPv4 or IPv6 address, or a network with a decimal prefix length (0–32 or 0–128). CIDRs must start on a network boundary. Mapped IPv6 addresses and zero-padded prefixes are invalid.
- A duplicate normalized kind and target returns `conflict` regardless of route. A single address and its /32 or /128 network also conflict. Adding an unavailable group returns `invalid_request` with `detail.reason: "missing_local_group"`, `kind` and `target`. Removing it still works. Local rules are limited to 4,096 rows and 512 KiB of compact JSON.
- `remove_local_rules` takes a nonempty `rules` array of distinct local rows, including their routes. If any row is missing or changed, the daemon returns `not_found` without removing any rules.
- Local match order is exact domain, longest domain suffix, single IP, longest CIDR prefix, GeoSite, then GeoIP. Within each group type, the first added match wins. Provider rules follow all local rules, in their original order.
- `check_domain` takes a bare domain and a `mode` of `tun` or `proxy`. It predicts HTTPS over TCP/443 without a DNS lookup or connection to the site. See [Route Check](#route-check) for the response.

```json
{"op":"get_routing"}
{"op":"add_local_rule","rule":{"kind":"geosite","target":"category-ru","route":"selected_proxy"}}
{"op":"add_local_rule","rule":{"kind":"geoip","target":"private","route":"block"}}
{"op":"list_provider_rules","source":{"id":"s1","fetched_at_ms":1800000000000,"policy":1},"offset":0}
{"op":"set_routing_source","source":{"id":"s1","fetched_at_ms":1800000000000,"policy":1}}
{"op":"set_routing_source","source":null}
{"op":"add_local_rule","rule":{"kind":"subdomains","target":"example.test","route":"block"}}
{"op":"check_domain","domain":"www.example.test","mode":"tun"}
{"op":"remove_local_rules","rules":[{"kind":"subdomains","target":"example.test","route":"block"},{"kind":"geoip","target":"private","route":"block"}]}
```

#### Route Check

If `mode` matches a connected session, the daemon checks confirmed active rules. A TUN session without TLS sniffing uses only IP rules and the fallback. Otherwise the daemon calls Xray's `TestRoute` for a single portal or evaluates automatic groups locally to avoid advancing the balancer. Without a matching session it uses saved rules locally.

TUN checks assume an unknown destination IP and, when TLS sniffing is available or the check is offline, a visible TLS name. Proxy checks always model a hostname-only request, even offline, so IP rules don't participate.

The `domain_check` reply contains a `decision`. Use `route` for the effective action after VPN kill switch remapping: `selected_proxy`, `direct`, `block` or `null` if undecided. Interpret `origin` separately:

- `xray` identifies a live Xray result. Xray returns an outbound, not a matching rule. Don't infer the source, match or kill switch state from this reply.
- `local`, `provider` and `default` identify a rule or fallback. Local evaluation can include a `source` key, `matched` target, `overrides` provider action and `protected: true` for a known Direct remap. Show a provider name only for a matching source key.
- `depends_on_ip` means a possible IP match could change the action. `route` is `null`.
- `unknown` can mean a GeoSite match is unresolved. If all possible matches yield the same action, `route` still reports it. Otherwise `route` is `null`.

See [the checker and its limits](domain-check.md) for examples. The CLI prints the `decision` object directly with `tp routing check --json`.

#### Provider rule formats

Teleport accepts up to 256 ordered rules per profile with a single proxy or automatic group. A TCP rule matches one of these fields:

- `domain`: exact names (`full:`), domains and subdomains (`domain:`), plain substrings or a bundled `geosite:` group. GeoSite attribute filters and provider-supplied regular expressions aren’t supported.
- `ip`: IPv4 or IPv6 addresses, CIDR ranges or a bundled `geoip:` group such as `geoip:private` or `geoip:ru`. Negated ranges, IPv4-mapped IPv6 addresses and external files aren’t supported. IP rules use the original destination address when available. They don’t force DNS resolution for a proxy client that supplied only a domain.
- `protocol`: BitTorrent.

Teleport accepts the default (omitted) routing strategy or `IPIfNonMatch`. Actions use the selected portal, Freedom with one resolution strategy (`AsIs` or `UseIP`) or Blackhole with no response or an HTTP response. Teleport builds these outbounds itself. Tunnel DNS interception takes precedence. Probes ignore split routing.

Teleport skips provider UDP-only rules. In TUN mode with at least one compiled TCP rule, Teleport adds its own silent UDP/443 block for the TUN inbound after DNS handling. Proxy mode and probes omit this block. Adding the first rule or removing the last updates the block for new flows. Xray can reuse an existing UDP route across edits or destinations, including for DNS.

Unsupported TCP conditions, unknown tags and conflicting policies for otherwise identical portals cause Teleport to discard the affected policy as a unit. The portal remains usable as a destination. See [settings and limitations](macos.md#provider-tcp-routing).

## CLI command changes

The CLI now groups portal, subscription, settings and daemon commands. Upgrade the daemon, CLI and app together for IPC version 17. Update scripts to use the commands below and review the JSON and exit code changes. The old command names have no aliases.

| Previous command | Current command |
| --- | --- |
| `tp connect "$id"` | `tp connect --id "$id"` |
| `tp switch "$id"` | `tp switch --id "$id"` |
| `tp nodes` | `tp portal list` |
| `tp import-nodes <payload>` | `tp portal add <payload>` |
| `tp probe <id>…` | `tp portal test --id <id>…` |
| `tp delete-node <id>` | `tp portal delete <id>` |
| `tp subscriptions` | `tp subscription list` |
| `tp add-subscription <url>` | `tp subscription add <url>` |
| `tp refresh-subscription <id>` | `tp subscription refresh --id <id>` |
| `tp delete-subscription <id>` | `tp subscription delete --id <id>` |
| `tp get-settings` | `tp settings get` |
| `tp patch-settings` | `tp settings set` |
| `tp hello` | `tp daemon info` |
| `tp tail-logs <lines>` | `tp daemon logs <lines>` |
| `tp events` | `tp daemon events` |

Both `add` commands accept `-` to read from stdin. The CLI rejects links, JSON objects and arrays, and multiline values in ID arguments. When a command fails to parse and contains one of these values, the CLI prints a generic usage hint and exits with 2. Text output shows subscription titles or hostnames. Read a URL from stdin with `tp subscription add - < subscription-url.txt` to keep it out of shell history.

`tp portal search <query>` matches a substring of the portal name or source, ignoring case. Search and list accept `--source` and `--protocol` for exact case-insensitive matches. A portal shared by several sources appears once. The source filter matches the source displayed in that row. Apply `--sort latency` (fastest first, missing and failed tests last) or `--sort name`, then `--limit <count>`. With no matches, JSON output is an empty array and the command succeeds. Search and source filters fail if subscription names cannot be loaded. Source lookups and text subscription listings set `summary: true` on `list_subscriptions` to omit announcements, provider links and usage. Full subscription JSON still needs to fit in one IPC frame. Search, list and show only read cached results.

`tp subscription show`, `refresh` and `delete` accept an exact name or ID. The name is the profile title, falling back to the hostname. Use `tp subscription list -v` and `--id <id>` to disambiguate. Scripts should pass IDs with `--id` so a stale ID cannot match a new title. Show reads cached details, including usage and UTC expiry when supplied. Refresh contacts the provider. Delete removes the subscription and its cached portals. If multiple saved entries share an ID, the daemon rejects sharing, refreshing or deleting that ID.

`tp portal show`, `tp connect`, `tp switch` and `tp portal test` accept case-sensitive portal names or IDs. If a name matches multiple portals or another portal’s ID, the CLI lists the candidates and stops. Scripts should pass `--id` to select by ID only. A stale positional ID can match the name of a different portal. For example, `tp portal test --id <id1> <id2>` tests two specific portals. Each resolved ID is tested once, even if supplied more than once. Deletion still takes a standalone portal ID. Connecting without an argument reads the saved ID from `get_settings`. Only the connected state confirms an active connection.

For `connect`, `switch`, `disconnect` and `portal test`, `--timeout-ms` covers the whole request, including the handshake, target lookup and final reply. When the CLI times out and closes the socket, outstanding manual tests are cancelled. Connection changes already submitted continue. Check `tp status` before retrying a connection change.

Human-readable output has changed. Use `tp portal list --verbose` for endpoints and IDs, `tp status --verbose` for connection details and `tp daemon info --verbose` for daemon capabilities. Scripts can read IDs from `tp --json portal list` and pass them to `tp connect --id <id>`. The text table gets latency from `cached_probes` when available. A dash means no sample is available and `Failed` means the last measurement failed.

`tp status` shows the session portal while connected and the target during recovery. When disconnected, “Next connection” names the saved portal for `tp connect`. The source comes from the current catalog and may change if a subscription refresh moves a portal. Use `tp status --verbose` for cached latency and sampled traffic totals when available. Reading status never starts a probe.

`tp status --quiet` (or `-q`) suppresses all output, including errors, and takes precedence over `--json` and `--verbose`. It exits with 0 for `stage == "connected"`, including proxy sessions, 1 for every other stage and 2 if the daemon cannot provide status within `--timeout-ms` (default 30000). Quiet mode skips portal, settings and latency lookups.

`tp doctor` checks daemon and IPC compatibility, local components, portal count and connection stage. It never tests a portal or changes the connection. A failed component check exits with 1. Disconnection, zero portals and skipped checks are informational. In JSON, `mode` distinguishes a local proxy from a VPN, `helper_available: null` means unchecked and `ok` indicates no reported failures. Failure to contact the daemon produces a command error. The overall check honors `--timeout-ms`.

Use `tp settings set --portal "New York"` to save a name or ID without changing the current tunnel. For duplicate names, use `tp settings set --selected-node <id>`. Listener and log level changes take effect on the next connection. If the optional portal lookup takes longer than one second, `tp settings get` shows the saved ID.

### JSON changes for scripts

- `tp status --json` retains the raw snapshot, including `stage`. While connected it adds `duration_seconds` and, when available, `portal`, `latency_ms` and `latency_tested_at_ms`. A saved selection while disconnected appears as `next_portal`. Other stages use `target_portal`. Portal details include ID, name, protocol, source and endpoint. These extra lookups have a one-second budget.
- `tp portal list --json` and `tp portal search --json <query>` return arrays of portal records. `tp portal show --json <name>` returns one record. Each adds `source_name`, `connected` (null if unavailable), `latency_ms` and `latency_tested_at_ms`. A timestamp with null latency means the last test failed.
- Subscription list and show JSON include `name` and omit `url`, `support_url` and `profile_web_page_url` by default. Scripts that need URLs must use `tp subscription list --json --include-urls`. Full URLs can contain access tokens. Subscription listings omit `last_error`, including when the daemon still sends it. The CLI omits raw input snippets (`detail.raw` and `detail.head`) and the submitted listener address from command errors. Treat provider metadata and logs as private even when the URL field is absent.
- On a partial Xray import, `tp portal add`, `tp subscription add` and `tp subscription refresh` save the usable profiles. Skipping invalid profiles alone does not cause a nonzero exit. They report the skipped positions on stderr in text mode or in the optional `warning` field of the JSON result. IPC replies carry the same field.
- `tp subscription refresh --json --id <id>` and `tp settings set --json …` now return `{"result":"ok"}` on success. If already disconnected with no outstanding kill switch, `tp disconnect --json` returns the current connection snapshot and sends no disconnect request.
- `tp daemon events --json` writes one compact JSON object per line. When the daemon disconnects, the CLI drains queued events and exits with an I/O error. `tp daemon logs` defaults to 50 lines. Use `--verbose` for epoch milliseconds in text logs. An unreadable or malformed local subscription file produces a startup warning without the file path or contents.
- `tp portal test` returns success once all requested measurements have results. Check each result’s `error` or `ttfb_ms` to distinguish a failed measurement from a successful one. A timeout or lost stream still fails the command.

## Shell completions

`tp completion generate <zsh|bash|fish>` prints a script without opening a socket. The script contains no portal or subscription data. At completion time it passes words through the cursor to `tp completion candidates` on stdin. The CLI uses its command definitions for commands, options and fixed values.

For portal names, protocols and IDs the CLI reads `list_nodes`. Portal deletion only suggests standalone IDs. Subscription names and IDs come from `list_subscriptions`. Refresh and delete omit the local file. Source suggestions use both lists. Ambiguous names still require `--id` when executing a command.

For a standalone daemon, put `--socket <path>` before the word being completed. A missing daemon or a lookup taking longer than 150 ms yields no live suggestions. Completion never probes a portal, contacts a provider, saves the catalog or changes a connection.

## Standalone mode

Run a separate daemon with an isolated state directory. The standalone socket defaults to `/tmp/teleport.sock` when omitted. Use a short private path for parallel instances.

```sh
state=$(mktemp -d /tmp/teleport.XXXXXXXX)
echo "$state/daemon.sock"
cargo run --locked -p tp-daemon -- --state-dir "$state" --socket "$state/daemon.sock"
```

In another terminal, run `tp status --socket <printed-path>` or set `TP_SOCKET` to the printed path and run `just cli status`. To run the menu without registering services, quit the existing menu and launch `macos/.build/Teleport.app/Contents/MacOS/TeleportMenuBar` with that environment variable set. Stop the standalone daemon with Ctrl-C.

[just test-integration](../macos/Tests/DaemonClient/DaemonIntegrationTests.swift) exercises this boundary with a fresh daemon and a local subscription fixture. It never sends Connect.
