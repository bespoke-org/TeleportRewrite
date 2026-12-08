# xraytun-next v1.0.0 · macOS universal core (proxy mode)

The macOS command-line package for xraytun-next contains the daemon and headless client as universal binaries for Apple Silicon and Intel.

This version supports SOCKS proxy connections, disconnection, switching nodes and traffic statistics. TUN and the menu bar app are scheduled for a later stage (see `docs/design/MACOS-APP-PLAN.md`).

## Package contents

```
bin/xt-daemon   Control plane: state machine, settings, subscription parsing, Xray processes and statistics
bin/xt-cli      Headless client using the same AF_UNIX length-prefixed JSON protocol as the GUI
LICENSE         MIT
```

## Requirements

* macOS 13 or later. The universal build supports arm64 and x86_64.
* Supply a macOS Xray executable from XTLS/Xray-core (`Xray-macos-arm64-v8a.zip` or `Xray-macos-64.zip`), or combine the architectures with `lipo`. This third-party binary is tens of megabytes and is distributed separately. Tested with `26.3.27`.
* Supply a local subscription file (`--subscription-file`). This version does not fetch HTTP(S) subscriptions.

## Gatekeeper on first launch

This package has not been notarized by Apple. Browser downloads acquire a quarantine attribute that may prevent the tools from running. To remove it:

```bash
xattr -dr com.apple.quarantine ./bin/xt-daemon ./bin/xt-cli
```

Command-line tools usually do not show a dialog. Use the command above if they are blocked. Production distribution should use signing and notarization.

## Running the client

```bash
mkdir -p /tmp/xt/state
printf 'vless://<uuid>@<host>:<port>?encryption=none&type=tcp&security=none#node1\n' \
  > /tmp/xt/state/subscription.txt

./bin/xt-daemon --socket /tmp/xt/daemon.sock --state-dir /tmp/xt/state \
  --xray /path/to/xray --log-level info

# In a second terminal:
./bin/xt-cli --socket /tmp/xt/daemon.sock hello
./bin/xt-cli --socket /tmp/xt/daemon.sock nodes
./bin/xt-cli --socket /tmp/xt/daemon.sock connect <node-id> --timeout-ms 15000
./bin/xt-cli --socket /tmp/xt/daemon.sock status      # Actual StatsService samples
./bin/xt-cli --socket /tmp/xt/daemon.sock disconnect
```

SOCKS listens on `127.0.0.1:1080` by default. Change it with
`xt-cli patch-settings --socks-listen 127.0.0.1:11080`.

## Scope of this version

| Available | Unavailable |
| --- | --- |
| Proxy connect, disconnect, node switching and measured traffic statistics | System-wide TUN, privileged helper and menu bar UI |
| Real processes, byte transfers and event-driven readiness without sleeps or polling | Remote subscription fetching, signing and notarization |
| Report failures without fallback, automatic reconnection or retry | — |

## Verify checksums

```bash
shasum -a 256 -c SHA256SUMS.txt 2>/dev/null || shasum -a 256 -c ../SHA256SUMS-macos.txt
```
