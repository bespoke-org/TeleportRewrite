# Local IPC

The [Rust protocol](../crates/tp-contract/src/protocol.rs) defines the wire format. Update the [Swift codec](../macos/Sources/DaemonClient/DaemonProtocol.swift) and [protocol tests](../macos/Tests/DaemonClient/DaemonProtocolTests.swift) together when changing a shared operation.

## Client connections

On macOS, open Teleport to start the LaunchAgent (`tp-daemon --user-service`). The menu bar app and `tp` use the same socket at `$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock`. After [installing the command line tool](macos.md#command-line-tool), run `tp status` or `tp nodes` without specifying a socket.

For a standalone daemon, pass `--socket` before or after the command. The CLI only tries the specified path. Other platforms require this option. The Swift app and `just cli` also accept `TP_SOCKET`. An explicit `--socket` takes precedence in `just cli`.

Each Unix stream carries UTF-8 JSON frames prefixed by a four-byte unsigned big-endian payload length. The maximum payload is 1 MiB. The first request on every connection must be a hello.

```json
{"kind":"request","id":1,"request":{"op":"hello","client_version":"development","protocol_version":5}}
```

1. Match each response to its request ID. A protocol version mismatch ends the connection. The hello response advertises capabilities. Clients should offer only supported operations.
2. Subscribe to `state` and `notice` before requesting `status`. The initial snapshot supersedes earlier state frames. Event sequence numbers start at 1 per connection. A gap means the client should report missing events and refresh its snapshot.
3. Read `list_nodes` and `get_settings` for the picker. Use node IDs because display names can repeat. For remote subscriptions, the picker also reads `list_subscriptions` and keeps only the host for display. Subscription URLs can contain credentials. A successful `patch_settings` confirms a saved selection immediately.
4. For `connect`, `switch_node` and `disconnect`, an `accepted` reply starts the wait for completion. Swift sends commands on separate connections, so the matching state can arrive first. Confirm the desired node and TUN mode for connect and switch.
5. After losing the observation socket, reconnect, subscribe and fetch a fresh snapshot. Never replay a command merely because its reply was lost.

Notices are broadcasts and omit the originating request ID. The Swift client checks the capabilities required for portal changes. It does not check sequence gaps. The [Rust client](../crates/tp-ipc/src/lib.rs) checks event sequences.

## Portal latency

With `probe_cache`, send `{"op":"cached_probes","node_ids":["n1"]}` for up to 256 IDs per request while loading the picker. This returns measurements without changing the queue or contacting portals. Separate replies keep the catalog within the frame size limit.

When the daemon advertises `probe_refresh`, subscribe to `probe` events and send `{"op":"refresh_probes","node_ids":["n1"]}` for visible rows. The reply contains cached results for up to 16 IDs. Each result includes the node ID, measurement time in Unix milliseconds and either HTTP time to first byte or an error. The daemon prioritizes visible rows that have no measurement or are due for their daily check.

For an explicit measurement like `tp probe`, use the `probe` capability and `probe_nodes`. Events are shared and arrive in completion order. Match them by node ID.

Every portal follows the same 24-hour interval, including failed probes. The background scheduler takes up to eight due portals per minute. It skips missed ticks after sleep. Opening the picker can bring due portals forward. Only an explicit probe can repeat a fresh measurement.

On clean shutdown the daemon saves a private `probes.json` cache of configuration fingerprints, timestamps and measurements. Failed checks store an error code. Older failures without a code are discarded because they may reflect a missing local route. On startup only unchanged configurations with a result under 24 hours old reuse that result. A crash or missing cache can cause an earlier check.

Automatic probes pause during connection changes. While connected, Teleport binds the temporary Xray process’s portal connections to the physical interface selected during tunnel setup. This measures the direct path and exposes the uplink’s public IP to each portal provider, including providers you haven’t selected. Hostname resolution still uses the current resolver. During tunnel setup the helper adds one default route scoped to that physical interface. Other apps explicitly binding to that interface can also use it. Ordinary IPv4 traffic continues through the tunnel. If the bound route is unavailable, the daemon returns a local error without caching a portal failure, and the picker keeps the previous measurement.

Checks send an HTTP request through each portal to `http://cp.cloudflare.com/generate_204` by default. For offline tests use synthetic loopback portals and a local target such as `--probe-url http://127.0.0.1:8080/`.

## Portal management

The `import_nodes` reply is `{"result":"nodes_imported","ids":["n1","n2"]}`. It lists only newly added standalone IDs in input order. A duplicate-only import returns an empty array. The app applies a custom name when there is exactly one new ID.

The `add_subscription` reply is `{"result":"subscription_added","id":"1ac6d581-4eed-478a-983a-94b2666dd89d"}`, regardless of how many nodes it contains. The daemon generates a fresh UUID for each new subscription. Use the returned ID for refresh and deletion. Refreshing a subscription returns `ok`.

The picker uses `list_nodes` without a `source` to show each destination once. Settings passes `"source":{"kind":"manual"}` to list standalone nodes. A source of `{"kind":"subscription","id":"1ac6d581-4eed-478a-983a-94b2666dd89d"}` selects one subscription. The daemon filters before deduplicating IDs, so a shared node appears in each source’s own list.

Use `delete_node` with `node_id` for manual imports and `delete_subscription` with `id` for remote subscriptions. Both return `ok` after saving. The CLI exposes them as `just cli delete-node <id>` and `just cli delete-subscription <id>`. The daemon rejects deletion during connection changes or when the target supplies the active connection. The `local` subscription belongs to the external file and cannot be deleted through IPC.

## Standalone mode

Run a separate daemon with an isolated state directory. The standalone socket defaults to `/tmp/teleport.sock` when omitted. Use a short private path for parallel instances.

```sh
state=$(mktemp -d /tmp/teleport.XXXXXXXX)
echo "$state/daemon.sock"
cargo run --locked -p tp-daemon -- --state-dir "$state" --socket "$state/daemon.sock"
```

In another terminal, run `tp status --socket <printed-path>` or set `TP_SOCKET` to the printed path and run `just cli status`. To run the menu without registering services, quit the existing menu and launch `macos/.build/Teleport.app/Contents/MacOS/TeleportMenuBar` with that environment variable set. Stop the standalone daemon with Ctrl-C.

[just test-integration](../macos/Tests/DaemonClient/DaemonIntegrationTests.swift) exercises this boundary with a fresh daemon and a local subscription fixture. It never sends Connect.
