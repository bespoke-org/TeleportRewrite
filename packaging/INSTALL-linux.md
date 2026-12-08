# xraytun-next v1.0.0 · Linux x86_64 core (proxy mode)

This package contains the control daemon and headless client built and tested on the development machine for the xraytun-next rewrite. It provides neither a macOS app nor TUN.

## Package contents

```
bin/xt-daemon   Control plane: state machine, settings, subscription parsing, Xray processes and statistics
bin/xt-cli      Headless client using the same AF_UNIX length-prefixed JSON protocol as the GUI
LICENSE         MIT
```

## Requirements

* Linux x86_64 with glibc.
* Supply an Xray binary. This package omits the third-party executable, which is tens of megabytes. Tested with `Xray 26.3.27 linux/amd64`. Set `--xray /path/to/xray` or `XT_XRAY_BIN`.
* Supply a local subscription file (`--subscription-file`). This version does not implement or advertise remote HTTP(S) fetching.

## Running the client

```bash
# 1. Put the subscription body in the state directory (base64, URI list or Clash YAML).
mkdir -p /tmp/xt/state
printf 'vless://<uuid>@<host>:<port>?encryption=none&type=tcp&security=none#node1\n' \
  > /tmp/xt/state/subscription.txt

# 2. Start the control daemon.
./bin/xt-daemon \
  --socket /tmp/xt/daemon.sock \
  --state-dir /tmp/xt/state \
  --xray /path/to/xray \
  --log-level info

# 3. In a second terminal, drive the daemon using the same protocol as the UI.
./bin/xt-cli --socket /tmp/xt/daemon.sock hello
./bin/xt-cli --socket /tmp/xt/daemon.sock nodes
./bin/xt-cli --socket /tmp/xt/daemon.sock connect <node-id> --timeout-ms 15000
./bin/xt-cli --socket /tmp/xt/daemon.sock status      # Actual StatsService samples
./bin/xt-cli --socket /tmp/xt/daemon.sock disconnect
./bin/xt-cli --socket /tmp/xt/daemon.sock events      # Stream events until Ctrl-C.
```

SOCKS listens on `127.0.0.1:1080` by default. Change it with
`xt-cli patch-settings --socks-listen 127.0.0.1:11080`.

## Scope of this version

| Available | Unavailable |
| --- | --- |
| Proxy connect, disconnect, node switching and measured traffic statistics | macOS TUN and privileged helper |
| Real processes, byte transfers and event-driven readiness without sleeps or polling | Remote subscription fetching and Tauri GUI |
| Report failures without fallback, automatic reconnection or retry | macOS binaries (this package is linux-x86_64 only) |

* Selecting a node switches to it. If it fails, the client reports why and stays in the failed state.
* Before a sample exists, `stats` is `null`. The CLI and UI show “Not sampled” instead of zero.

## Verify checksums

```bash
sha256sum -c SHA256SUMS.txt
```
