# Temporary DNS on macOS

Keep the service override and crash recovery for now. [Issue #92](https://github.com/bespoke-org/TeleportRewrite/issues/92) remains open because we haven't verified which resolver macOS uses when the tunnel resolver times out.

## Prototype and evidence

Check out the [prototype at `9df2fbc`](https://github.com/bespoke-org/TeleportRewrite/tree/9df2fbc43221b836f9c29f4498d7da7c3fd5c2de) in a dedicated lab. Use `just build` for the baseline and `TP_DNS_TRIAL=1 just build` for the experiment. Keep each signed bundle together. The current build has no trial switch.

The [trial helper](https://github.com/bespoke-org/TeleportRewrite/blob/9df2fbc43221b836f9c29f4498d7da7c3fd5c2de/crates/tp-macosnet/src/temporary_dns.rs) registers a temporary supplemental resolver after installing routes. It skips the Wi-Fi preference write and releases the registration before removing routes. The daemon detects helper loss, but the helper cannot detect a lost registration while it stays alive. Adoption would require handling that failure.

On macOS 27.3 (26C62, arm64) with Xray 26.11.9, each build passed 155 library tests. Five Xray loopback tests passed. These checks exercised helper recovery and DNS forwarding without publishing a resolver or opening a tunnel. They cannot establish whether macOS falls back to Wi-Fi DNS.

## Pending live checks

Use a separately authorized lab on macOS 26 and 27. Start with the [guest Wi-Fi baseline](https://github.com/bespoke-org/TeleportRewrite/issues/20). Record the OS build, commit, Xray version and redacted results. Use synthetic portals, controlled resolvers with distinguishable answers and fresh names.

- On the current build, connect and disconnect with both DHCP and manual DNS. Confirm cleanup restores the original settings. Repeat with an edit while connected and verify it survives disconnect and interrupted recovery.
- Compare both builds of `9df2fbc`. Check saved DHCP and manual DNS before, during and after each trial. Confirm that the original physical resolvers remain discoverable for [#81](https://github.com/bespoke-org/TeleportRewrite/issues/81).
- Exercise IPv4, dual stack and IPv6-only. Use getaddrinfo and DNSServiceQueryRecord for A, AAAA, TXT and HTTPS. Observe both resolvers and physical egress. Try success, NXDOMAIN, SERVFAIL and silent drops with protection off and on. Check scoped queries and competing suffixes separately.
- Start with a hostname portal, switch to a group, change uplinks and enter guest sign-in. Verify teardown before login, successful reconnect, a second change during login and cancellation during login. Repeat the [kill switch checks](macos.md#live-verification-checklist).
- Fail setup before and after registration. Terminate Xray, the daemon and helper separately. Interrupt recovery and test configd restart. Verify resolver lifetime, routes, PF, pending cleanup and recovery of old snapshots. Retry an old teardown after a new session reuses the interface.

Do not adopt the prototype if any lookup reaches an unintended resolver, saved settings change, ownership is lost silently or recovery leaves stale state.
