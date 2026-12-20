# Architecture

The menu bar app and the CLI control the same user session. The daemon keeps that session alive independently of either client.

```text
TeleportMenuBar ─┐
                 ├── Unix socket ── tp-daemon ── child process ── Xray
tp ──────────────┘                       │
                                    Unix socket
                                         │
                                    tp-helperd ── macOS network settings
```

## Where to make changes

| Responsibility | Code |
| --- | --- |
| Menu, destination picker and settings | [MenuBar](../macos/Sources/App/MenuBar/), [Settings](../macos/Sources/App/Settings/) |
| User actions, selection, progress and error messages | [Connection](../macos/Sources/App/Connection/) |
| Pending commands and destination loading | [ConnectionCommand](../macos/Sources/App/Connection/ConnectionCommand.swift), [DestinationStore](../macos/Sources/App/Connection/DestinationCatalog.swift) |
| macOS service registration and approval | [Services](../macos/Sources/App/Services/) |
| Daemon requests, replies and events | [DaemonClient](../macos/Sources/DaemonClient/), [tp-cli](../crates/tp-cli/), tp-contract, tp-ipc, tp-bus |
| Session ownership and transitions | [Session task](../crates/tp-daemon/src/session/mod.rs), [tp-state](../crates/tp-state/src/lib.rs) |
| Settings, imported nodes and subscriptions | [Catalog](../crates/tp-daemon/src/catalog.rs), [storage](../crates/tp-daemon/src/storage.rs), tp-settings, tp-subs |
| Xray configuration, process management, traffic and probes | tp-xrayconf, [tp-xray](../crates/tp-xray/src/) |
| Privileged operations | tp-helperproto, tp-helperd, tp-macosnet |

Swift owns presentation and registration. The daemon starts Xray as the user. Only the helper changes routes, interfaces and DNS. The helper accepts a closed set of commands and verifies the daemon's identity.

The [Unix request loop](../crates/tp-helperd/src/lib.rs) and [TUN session](../crates/tp-helperd/src/dispatch.rs) are shared by macOS and Linux. The helper keeps one descriptor until teardown and hands the daemon a copy once via [SCM_RIGHTS](../crates/tp-helperproto/src/fd.rs). The platform layer authenticates the peer before dispatch, creates the interface and restores network settings from its rollback snapshot. Only macOS has a working privileged service today. Linux builds and tests the common code with network operations disabled.

## Inside the daemon

[Bootstrap](../crates/tp-daemon/src/lib.rs) locks the state directory and finishes any recorded TUN cleanup before accepting clients. A single Tokio task then owns the connection state, Xray child, log forwarding task, statistics and TUN cleanup record. [Probes](../crates/tp-daemon/src/probe.rs) run in a separate process and leave the session alone. Both use [tp-xray](../crates/tp-xray/src/process.rs) to launch Xray and check every required listener independently of log output. Probe configurations go through stdin and probe diagnostics stay out of the session logs.

[IPC handlers](../crates/tp-daemon/src/ipc.rs) send commands over a bounded channel. The session task checks each connect or switch against its current state and saves the selection before acknowledging it. It rejects overlapping starts, except that a switch can change the destination during [tunnel recovery](ipc.md#tunnel-recovery). Clients can still read the latest connection view from a watch channel. Only proxy mode asks the session to sample traffic on a status request.

`tp-state` computes the next state from observed signals. The session task performs [startup](../crates/tp-daemon/src/session/connect.rs) and [teardown](../crates/tp-daemon/src/session/cleanup.rs). The [event bus](../crates/tp-bus/src/lib.rs) updates the watch channel as it broadcasts each state and uses the latest view to catch up slow subscribers. A separate shutdown signal can interrupt startup or wake a cleanup retry even when the command queue is full.

The daemon keeps the saved destination in `tp-settings`. The catalog resolves node IDs against the current sources. If a refresh removes the saved destination, its ID stays in settings and the daemon never substitutes another node.

The [catalog](../crates/tp-daemon/src/catalog/nodes.rs) owns each subscription's nodes and metadata under one lock. It keeps lookup order separate from the subscription list. On startup the local file takes precedence, followed by saved remote subscriptions and manual imports. New sources join the end of the lookup order. If sources assign different DNS policies to the same portal ID, the daemon rejects connection attempts until the conflict is resolved. This also applies when only one source specifies DNS. Refresh fetches outside the lock, rechecks the subscription ID and saves before exposing the new nodes.

## Connection rules

- The Mac app requests TUN. The CLI requests TUN by default and a local SOCKS5 and HTTP proxy with `--proxy`. Linux supports only the proxy. A failed TUN connection must never silently start a proxy or select a different node.
- The menu shows Connected only for an established TUN. Switching from the menu requires a connected or recovering VPN and stops the previous tunnel if it is still running. During a manual switch the picker follows the daemon directly from the old node in `disconnecting` to the new node in `connecting`.
- Disconnect during a switch cancels the replacement. The daemon finishes any teardown already in progress. If startup has begun, the daemon interrupts it and releases any resources it acquired.
- The menu waits for the terminal reply on the command socket while a separate socket reports live state. During startup the power button becomes Cancel Connection. Cancelling while waiting for helper approval only stops the local request. Cancelling a startup or switch in progress sends Disconnect to the daemon.
- Opening the panel refreshes the subscription and status snapshot. If a command is still unconfirmed after 30 seconds, the menu does the same check without replaying the command. It continues checking while the daemon reports work in progress. While following a change after a lost reply, the menu restarts that interval when the replacement starts.
- After losing a command reply, the menu checks a fresh snapshot. Losing the observation socket alone leaves command delivery intact. Error notices can belong to an earlier attempt, so the client uses them only to refresh the snapshot. If Cancel fails while a switch is stopping the old tunnel, the menu warns the user and offers Cancel again while the switch is still in progress.
- A command acknowledgement alone cannot prove that a tunnel is ready. The daemon must receive confirmation that routes were installed. See the [transition tests](../crates/tp-state/tests/transitions.rs) and [Swift tests](../macos/Tests/App/ConnectionModelTests.swift).
- If Xray exits unexpectedly, the daemon restores the recorded network settings before reporting the failure or continuing a pending recovery. After sleep or an uplink change, the daemon reconnects an active VPN when the network returns. Restarting the daemon or refreshing subscriptions never starts a VPN connection. With **Connect on launch** enabled, the menu app makes one attempt when it first sees a disconnected daemon and a valid saved destination. An existing or transitioning session cancels the attempt.

See [IPC](ipc.md) for the client contract and [macOS](macos.md) for the TUN lifecycle.
