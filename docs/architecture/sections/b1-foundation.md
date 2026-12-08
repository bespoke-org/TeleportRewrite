# B1 · Transport and state (tp-ipc / tp-bus / tp-state)

## Why length-prefixed JSON for IPC?

The local UI and CLI are the only peers. They need no generated cross-language SDK, cross-machine deployment or evolving schema. gRPC would add a compiler, code generation and compatibility rules. Length-prefixed JSON is easy to inspect with `nc` and in logs. Easy diagnosis matters more here than encoding speed. The four-byte big-endian length is capped at 1 MiB. Oversized frames get `invalid_request`. Fragmentation would require extra state and make partial failures difficult to diagnose.

## Why a pure state machine?

`apply(&State, Signal, now_ms)` lets tests exhaust the transition matrix without processes, sockets or a clock. Tests assert the state and actions for each legal transition. Illegal transitions return `conflict`. The view derives only from `State -> ConnectionView`, preventing the UI from reporting Connected after an early exit. `connected_since_ms` comes from the supplied clock (`at_ms` in CoreReady or `now_ms` when routes commit). Failures yield `Disconnected + last_error`.

## Why enter intents explicitly (`begin_connect` / `begin_switch`)?

Signals report observed facts: configuration ready, core started, listening, routes committed or core exited. They carry neither `node_id` nor `mode`. Allowing `ConfigReady` alone to trigger `Disconnected -> Connecting` would invent a connection without a selected node. `begin_connect` accepts only `Disconnected`, and `begin_switch` accepts only `Connected`. Switching produces `[StopCore, PrepareConfig, ...]`. A failed switch ends at `Disconnected + last_error`, with no return to the old node.

## Why an event bus?

Callbacks bind publishers to consumers and make publication wait for each callback. The daemon must send the same update to IPC, CLI and local subscribers. Adding callback parameters for every subscriber would tie the control plane to its slowest consumer. Broadcast isolates slow consumers: they lose their own frames without blocking publication. The IPC client checks `Event.seq` and emits a Notice on a gap without fabricating missing frames. `watch` retains the latest connection view for clients that need current state.

## `Connection::next_frame` must be cancellation-safe

The daemon uses one task with `select!` to receive requests and send events. If an event wins, the `next_frame` future is dropped. Read with cancellation-safe `read`, immediately buffering bytes on the connection itself. A partial frame can never be mistaken for the next length prefix. The regression test sends part of a frame, cancels one read, sends the remaining bytes and verifies that the next read decodes the whole frame. See [`next_frame_is_cancel_safe_across_select_branches`](../../../crates/tp-ipc/tests/e2e.rs).
