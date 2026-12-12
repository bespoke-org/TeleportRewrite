# Architecture

The menu bar app and the CLI control the same user session. The daemon keeps that session alive independently of either client.

```text
TeleportMenuBar ─┐
                 ├── Unix socket ── tp-daemon ── child process ── Xray
tp-cli ──────────┘                       │
                                    Unix socket
                                         │
                                    tp-helperd ── macOS network settings
```

## Where to make changes

| Responsibility | Code |
| --- | --- |
| Menu, destination picker and settings | [MenuBar](../macos/Sources/App/MenuBar/), [Settings](../macos/Sources/App/Settings/) |
| User actions, selection, progress and error messages | [Connection](../macos/Sources/App/Connection/) |
| macOS service registration and approval | [Services](../macos/Sources/App/Services/) |
| Daemon requests, replies and events | [DaemonClient](../macos/Sources/DaemonClient/), [tp-cli](../crates/tp-cli/), tp-contract, tp-ipc, tp-bus |
| Session ownership and transitions | [tp-daemon](../crates/tp-daemon/src/), [tp-state](../crates/tp-state/) |
| Settings, imported nodes and subscriptions | tp-settings, tp-nodes, tp-subs |
| Xray configuration, process management, traffic and probes | tp-xrayconf, tp-datapath, tp-stats, tp-probe |
| Privileged operations | tp-helperproto, tp-helperd, tp-macosnet |

Swift owns presentation and registration. The [daemon](../crates/tp-daemon/src/flow.rs) serializes changes to the session, starts Xray as the user and reports the observed state. Only the helper changes routes, interfaces and DNS. The helper accepts a closed set of commands and verifies the daemon's identity.

## Connection rules

- The app and CLI request TUN. The internal SOCKS mode supports loopback tests. A failed TUN connection must never silently start a proxy or select a different node.
- The menu shows Connected only for an established TUN. Switching requires an active session and stops the previous connection first. The picker keeps the chosen destination visible during the intermediate disconnected state.
- A command acknowledgement alone cannot prove that a tunnel is ready. The daemon must receive confirmation that routes were installed. See the [transition tests](../crates/tp-state/tests/transitions.rs) and [Swift tests](../macos/Tests/App/ConnectionModelTests.swift).
- If Xray exits unexpectedly, the daemon restores the recorded network settings before reporting the failure. Reattaching a client to the daemon and completing interrupted cleanup never initiate a new VPN connection.

See [IPC](ipc.md) for the client contract and [macOS](macos.md) for the TUN lifecycle.
