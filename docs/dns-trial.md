# Temporary tunnel DNS on macOS

**Decision for [#92](https://github.com/bespoke-org/TeleportRewrite/issues/92)**

Keep the service override and its recovery record in ordinary builds. The prototype requests a supplemental resolver without writing Wi-Fi preferences. We have no live evidence yet that macOS will use it exclusively, especially on timeout. A public lookup reaching a physical DNS server would rule out this approach.

## What changes in the trial

Build the whole app with `TP_DNS_TRIAL=1 just build` in a dedicated lab checkout. This is a compile-time choice for both the daemon and the helper. Keep the signed bundle together. Run `just build` without the variable to return to the ordinary build. Building alone does not register services.

The daemon still resolves portal hostnames before setup. After Xray is ready and the helper installs the tunnel host route, the [helper](../crates/tp-macosnet/src/temporary_dns.rs) adds one temporary `State:/Network/Service/<fresh UUID>/DNS` key. It uses the same numeric destination as the ordinary build, an empty match domain and a trial order of 1000. Apple's [resolver configuration code](https://github.com/apple-oss-distributions/configd/blob/585b7f2fca293f4642d21d15c5daf187f63c4796/Plugins/IPMonitor/dns-configuration.c#L240-L318) explains how these fields become a supplemental default. The route carries traffic to utun. The resolver is tied to the session lifetime and has no interface scope. Registration failure aborts setup without switching to persistent DNS.

The [active session](../crates/tp-helperd/src/dispatch.rs) retains the store. Failed setup drops the new owner. Matching teardown releases it before removing routes. A stale teardown for a reused utun has a different session ID. [SCDynamicStoreAddTemporaryValue](https://developer.apple.com/documentation/systemconfiguration/scdynamicstoreaddtemporaryvalue(_:_:_:)) rejects collisions and removes the entry when its store closes unless another writer has updated it. Teleport never deletes a key by name. Both builds still restore service backups from older sessions.

The trial daemon watches the helper connection even with protection off. Helper loss ends the tunnel and starts cleanup. A daemon crash can leave the helper holding DNS until the daemon restarts and requests teardown. Loss of the key while the helper survives, including a possible configd restart, is undetected. Before adoption, the helper must detect that loss and invalidate the affected session.

## Isolated evidence

On macOS 27.3 (26C62, arm64) with Xray 26.11.9, the prototype at `f4e29c8` built and passed signature verification. Tests constructed the native dictionaries for both IPv4 destinations and the IPv6 destination, verified distinct keys and rejected invalid input. The following suite uses a simulated helper, socket pairs in place of utun and synthetic network changes.

```sh
TP_DNS_TRIAL=1 cargo test --locked -p tp-helperd -p tp-macosnet -p tp-daemon --lib
```

The trial passed 155 library tests, including 35 session tests covering unprotected helper loss, interrupted commit, guest sign-in, IPv6 recovery and protected switching. No DNS key was published. Loopback Xray tests exercise forwarding downstream of macOS resolver selection.

## Pending live checks

Use a separately authorized lab on macOS 26 and 27. Compare the ordinary build with the trial on the same commit, starting with the [guest Wi-Fi baseline](https://github.com/bespoke-org/TeleportRewrite/issues/20). Record the OS build, commit, Xray version and redacted results. Use synthetic portals, controlled resolvers with distinguishable answers and fresh names.

- Compare saved DHCP and manual DNS before, during and after each trial. Check that the original physical resolvers remain discoverable for [#81](https://github.com/bespoke-org/TeleportRewrite/issues/81). For the ordinary build, edit DNS while connected and verify disconnect preserves the edit.
- Exercise IPv4, dual stack and IPv6-only. Use getaddrinfo and DNSServiceQueryRecord for A, AAAA, TXT and HTTPS. Observe both resolvers and physical egress. Try success, NXDOMAIN, SERVFAIL and silent drops with protection off and on. Check scoped queries and competing suffixes separately.
- Start with a hostname portal, switch to a group, change uplinks and enter guest sign-in. Verify teardown before login, successful reconnect, a second change during login and cancellation during login. Repeat the [kill switch checks](macos.md#live-verification-checklist).
- Fail setup before and after registration. Terminate Xray, the daemon and helper separately. Interrupt recovery and test configd restart. Verify resolver lifetime, routes, PF, pending cleanup and recovery of old snapshots. Retry an old teardown after a new session reuses the interface.

Keep the trial disabled if any lookup reaches an unintended resolver, saved settings change, ownership is lost silently or recovery leaves stale state.
