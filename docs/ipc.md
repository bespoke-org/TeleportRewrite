# Local IPC

## Standalone mode

Use synthetic loopback portals. The probe URL sets the test destination, not the portal address. A private daemon isolates files and sockets, **not system routes, DNS or the kill switch**. Don't connect a VPN during offline tests.

```sh
state=$(mktemp -d /tmp/teleport.XXXXXXXX) || exit 1
echo "$state/daemon.sock"
cargo run --locked -p tp-daemon -- --state-dir "$state" --socket "$state/daemon.sock" \
  --probe-url http://127.0.0.1:8080/
```

In another terminal, substitute the printed path:

```sh
export TP_SOCKET=/tmp/teleport.XXXXXXXX/daemon.sock
just cli status
```

The installed CLI ignores `TP_SOCKET`. Pass `--socket "$TP_SOCKET"` on every command, e.g. `tp --socket "$TP_SOCKET" status`. For UI tests, use a separate macOS account and launch `macos/.build/Teleport.app/Contents/MacOS/TeleportMenuBar` with `TP_SOCKET` set. This skips service registration but still uses that account's preferences. Stop the daemon with Ctrl-C.

## CLI scripts

- Read IDs from `tp --json portal list`. Use `tp connect --id "$id"` so a stale ID can't match another portal's name.
- `tp status --quiet` exits 0 when connected, **including proxy mode**, 1 for other stages and 2 if status is unavailable. For VPN checks, require `stage: connected` and `mode: tun` in `tp --json status`.
- Use `tp subscription add - < subscription-url.txt` to keep credentials out of shell history. Imports can succeed with skipped profiles. Check the JSON `warning`. For `tp portal test`, inspect each result's `error`.

## Client connections

The macOS agent listens at `$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock`. Prefix each UTF-8 JSON frame with its byte count as a four-byte unsigned big-endian integer. Limit payloads to 1 MiB. Start every connection with:

```json
{"kind":"request","id":1,"request":{"op":"hello","client_version":"development","protocol_version":19}}
```

Check capabilities per operation against the [wire types](../crates/tp-contract/src/protocol.rs). Subscribe to `state` and `notice` before fetching `status`. Refresh the snapshot after reconnecting or missing events. Never replay a command just because its reply timed out. Connection changes can continue after the socket closes.

Keep IDs unique until the final reply. For `connect`, `switch_node` and `disconnect`, `accepted` is provisional. Wait for `status` or an error on the same ID. Verify stage, mode and target. A switch during recovery can change the target without connecting.

`probe_nodes` streams a result per ID, then `ok`. Closing the request socket cancels pending manual probes. `cached_probes` reads results without network traffic.

`import_link_if_missing` takes one `link` and a `kind` of `portal` or `subscription`. Only `subscription` fetches a URL. Setup uses the same transport defaults as Settings but rejects conflicting portal IDs and skips duplicate links on retry. Check for `nodes_imported`, `subscription_added` or `subscription_already_present` and any `warning`.

`import_legacy_portal` takes one `payload` and returns `nodes_imported` with only new IDs. `import_subscription_if_missing` takes a `url` and returns `subscription_added` or `subscription_already_present`. Check each capability independently and inspect `warning` even for duplicates. These migration operations reject ambiguous transport settings and conflicting IDs.

For breaking changes, bump the protocol in [Rust](../crates/tp-contract/src/) and [Swift](../macos/Sources/DaemonClient/DaemonProtocol.swift) together. Run the [integration tests](../macos/Tests/DaemonClient/DaemonIntegrationTests.swift).
