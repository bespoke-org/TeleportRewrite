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
| Session ownership and transitions | [Session task](../crates/tp-daemon/src/session/mod.rs), [tp-state](../crates/tp-state/src/lib.rs) |
| Settings, imported nodes and subscriptions | [Catalog](../crates/tp-daemon/src/catalog.rs), [storage](../crates/tp-daemon/src/storage.rs), tp-settings, tp-nodes, tp-subs |
| Xray configuration, process management, traffic and probes | tp-xrayconf, tp-datapath, tp-stats, tp-probe |
| Privileged operations | tp-helperproto, tp-helperd, tp-macosnet |

Swift owns presentation and registration. The daemon starts Xray as the user. Only the helper changes routes, interfaces and DNS. The helper accepts a closed set of commands and verifies the daemon's identity.

## Inside the daemon

[Bootstrap](../crates/tp-daemon/src/lib.rs) locks the state directory and finishes any recorded TUN cleanup before accepting clients. A single Tokio task then owns the connection state, Xray child, log forwarding task, statistics and TUN cleanup record. [Probes](../crates/tp-daemon/src/probe.rs) run in a separate process and leave the session alone.

[IPC handlers](../crates/tp-daemon/src/ipc.rs) send commands over a bounded channel. The session task checks each connect or switch against its current state and saves the selection before acknowledging it. While a change is in progress it rejects overlapping starts. Clients can still read the latest connection view from a watch channel. Only the internal proxy mode asks the session to sample traffic on a status request.

`tp-state` computes the next state from observed signals. The session task performs [startup](../crates/tp-daemon/src/session/connect.rs) and [teardown](../crates/tp-daemon/src/session/cleanup.rs), updates the watch channel and broadcasts state events. A separate shutdown signal can interrupt startup or wake a cleanup retry even when the command queue is full.

## Connection rules

- The app and CLI request TUN. The internal SOCKS mode supports loopback tests. A failed TUN connection must never silently start a proxy or select a different node.
- The menu shows Connected only for an established TUN. Switching requires an active session and stops the previous connection first. The picker keeps the chosen destination visible during the intermediate disconnected state.
- Disconnect during a switch cancels the replacement. The daemon finishes any teardown already in progress. If startup has begun, the daemon interrupts it and releases any resources it acquired.
- A command acknowledgement alone cannot prove that a tunnel is ready. The daemon must receive confirmation that routes were installed. See the [transition tests](../crates/tp-state/tests/transitions.rs) and [Swift tests](../macos/Tests/App/ConnectionModelTests.swift).
- If Xray exits unexpectedly, the daemon restores the recorded network settings before reporting the failure. Reattaching a client to the daemon and completing interrupted cleanup never initiate a new VPN connection.

See [IPC](ipc.md) for the client contract and [macOS](macos.md) for the TUN lifecycle.
