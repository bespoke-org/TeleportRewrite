<h3 align="center">
  <img src="macos/Resources/Icons/Ice.png" alt="" width="128" height="128"><br>
  Teleport
</h3>

<p align="center">A native Xray client for the desktop and command line.</p>

> [!NOTE]
> Teleport is in very early development and isn’t ready for use yet.

## Development builds

Sign in to GitHub and open the [latest successful builds from main](https://github.com/bespoke-org/TeleportRewrite/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush+is%3Asuccess). Choose the newest run and download the Teleport ZIP under **Artifacts**. The filename includes the Mac architecture and commit.

For a first install, unzip and move Teleport to Applications before opening it. These macOS 26+ builds use ad-hoc signing and haven’t been notarized by Apple. macOS may block them from opening.

If Teleport is already installed, disconnect first and follow the [reinstall instructions](docs/macos.md#build-and-install). Replacing the app in Finder skips tunnel cleanup checks and service restarts.

## Quick start

To build from source, you need macOS 26+, Xcode 26+ with Swift 6.2+, Rust 1.89+ with Cargo, and [just](https://just.systems/).

```sh
just build
```

This creates `macos/.build/Teleport.app` without launching it or registering background services. Use `just run` to open the development build.

The build downloads and verifies [Xray-core](https://github.com/XTLS/Xray-core) and includes it in the app. To test a connection, [allow background activity](docs/macos.md#service-ownership) if prompted. Add a share link or subscription URL in **Settings → Portals**, then choose a destination and click the power button in the menu bar.

Quitting the app leaves the tunnel open. Use the power button to disconnect.

## Local proxy on macOS and Linux

Use `--proxy` to start a local SOCKS5 and HTTP proxy. Only apps configured to use it send traffic through Teleport. System routes and DNS stay unchanged, and the proxy doesn’t arm the VPN kill switch.

Configure your apps to use `127.0.0.1:1080`. Both protocols share one unauthenticated loopback port that other local users can also access. Check the configured address with `tp settings get`. Changes apply on the next connection.

On macOS, use `tp connect --proxy Berlin` and `tp switch --proxy Paris`. The menu shows **Proxy only**. The app and CLI share one session and one saved portal, so your choice also becomes the default for the next VPN connection, including on launch. Plain `tp connect` and `tp switch` still request a VPN. Disconnect before changing modes. A switch in the wrong mode leaves the current session and saved portal unchanged.

### Linux

Run the daemon and CLI as your regular user. You need Rust 1.89+ with Cargo, `/bin/sh` for proxy cleanup, a Linux [Xray-core](https://github.com/XTLS/Xray-core/releases/tag/v26.11.9) executable named `xray` on your PATH, and `/usr/bin/curl` for remote subscriptions. Build from the repository root and leave the daemon running in the foreground. If `XDG_RUNTIME_DIR` is unset, substitute the same private directory in both terminals.

```sh
cargo build --locked -p tp-daemon -p tp-cli
target/debug/tp-daemon --socket "${XDG_RUNTIME_DIR:?}/teleport.sock"
```

Once the daemon reports that it’s listening, open a second terminal in the repository root. Import your portals and substitute their names for Berlin and Paris.

```sh
export PATH="$PWD/target/debug:$PATH"
export TP_SOCKET="${XDG_RUNTIME_DIR:?}/teleport.sock"
tp --socket "$TP_SOCKET" portal add - < portals.txt
tp --socket "$TP_SOCKET" connect --proxy Berlin
tp --socket "$TP_SOCKET" status
tp --socket "$TP_SOCKET" switch --proxy Paris
```

Linux requires `--socket` on each command and `--proxy` on both connect and switch. Omit the portal name on connect to reuse the saved selection. There’s no VPN or kill switch on Linux.

When you’re done, run `tp --socket "$TP_SOCKET" disconnect` and press Ctrl-C in the first terminal to stop the daemon.

## Command line

The examples below use the macOS service. On Linux, pass `--socket` with each command and add `--proxy` to connect and switch as shown [above](#linux).

After [installing `tp`](docs/macos.md#command-line-tool), use `tp portal list` to see portal names, protocols, sources and cached latency. A dot marks the connected portal. Listing portals never starts a latency test.

```sh
tp portal add - < portals.txt
tp subscription add - < subscription-url.txt
tp portal search ber --sort latency --limit 5
tp portal show Berlin
tp connect Berlin
tp switch "New York"
tp status
tp disconnect
```

`portal add` saves standalone portals from links or configuration text. `subscription add` fetches a remote subscription from a single URL.

For [provider TCP routing](docs/macos.md#provider-tcp-routing), review possible direct connections with `tp subscription show Personal`. Direct connections expose your IP address. Use the displayed revision in `tp subscription routing Personal --tcp on --revision <revision>`. Turn it off with `tp subscription routing Personal --tcp off`. Changes apply on the next connection. UDP is unchanged.

If an import or refresh skips invalid Xray profiles, Teleport saves the usable ones and reports the skipped positions. Check `warning` in the JSON result when scripting these commands.

Search matches part of a portal name or source, ignoring case. Use `--source Personal`, `--protocol vless`, `--sort name|latency` and `--limit 5` with either `portal list` or `portal search`. Use `tp portal show Berlin` to see the full endpoint, connection state and age of the last test.

Use the exact name shown by the CLI for commands that select a portal. Mac app nicknames are local to the app. If names repeat, use `tp portal list --verbose` to find the ID, then `tp connect --id <id>`. Run `tp connect` alone to use the saved selection from `tp settings get`. Use `tp settings set --portal Berlin` to save a destination without switching the current tunnel. A failed `tp switch` can leave you disconnected. Use `tp switch --proxy` to switch an active local proxy.

When [updating scripts](docs/ipc.md#cli-command-changes), use `tp connect --id "$id"` and `tp switch --id "$id"`. A positional argument also matches names, so an outdated ID could select a different portal.

Use `tp status -v` for cached latency, endpoint and technical details. When disconnected, `tp status` shows where `tp connect` will go if a saved portal is available. For scripts, `tp status -q` prints nothing and exits with 0 for an active VPN or proxy, 1 when disconnected or in transition, and 2 when the status is unavailable. Scripts that require a VPN should check for both `"stage": "connected"` and `"mode": "tun"` in `tp status --json`.

`tp portal test Berlin` starts a [new latency check](docs/ipc.md#portal-latency). It contacts the portal directly, even with the VPN connected.

Use `tp subscription list` to find a name. Run `tp subscription show Personal` to see cached usage and expiry when available. `tp subscription refresh Personal` contacts the provider and replaces its cached portals. If names repeat, use `tp subscription list -v` and select with `--id <id>`. JSON output omits subscription URLs by default because they can contain credentials.

For automation, `tp status --json` includes the current portal, duration and cached latency when available. `tp portal list --json` includes each portal’s source name, connection state and cached latency.

Run `tp doctor` to check the local daemon, protocol, Xray executable and network helper. It reports the portal count and connection state without contacting providers or changing your connection.

Use `tp daemon info` to check the background service, `tp daemon logs` to read the last 50 lines and `tp daemon events --json` to stream one JSON event per line. See the [command changes](docs/ipc.md#cli-command-changes) when updating scripts.

### Shell completions

Generate a script for your shell. Each command writes to stdout and leaves your shell configuration alone.

```sh
tp completion generate zsh
tp completion generate bash
tp completion generate fish
```

To try completions in the current Zsh session with `compinit` enabled, run `source <(tp completion generate zsh)`. For Bash use `source /dev/stdin <<<"$(tp completion generate bash)"`. In Fish use `tp completion generate fish | source`. Keep the same version of `tp` on your PATH.

Press Tab after `tp connect `, `tp subscription show ` or `tp portal list --source ` for live suggestions. The [completion scripts](docs/ipc.md#shell-completions) read the local catalog on demand. Commands, flags and fixed values like `--sort latency` work even when the daemon is offline.

## Privacy and security

- The [kill switch](docs/macos.md#kill-switch) is off by default. When it’s off, direct traffic can resume while Teleport reconnects.
- The [network helper](docs/macos.md#tunnel-setup-and-recovery) runs as root to change routes and DNS.
- Teleport stores credentials and subscription URLs [locally](docs/macos.md#local-files). Uninstalling keeps this data.
- [Latency checks](docs/ipc.md#portal-latency) send a request through each tested portal to Cloudflare by default.

[Report security issues privately](.github/SECURITY.md).

## Development

The desktop app and system VPN require macOS. The Linux daemon and CLI support a [local proxy](#linux).

Run `just` to list commands. See [Contributing](.github/CONTRIBUTING.md) for checks and isolated testing.

[macOS guide](docs/macos.md) · [Command line](docs/macos.md#command-line-tool) · [Architecture](docs/architecture.md) · [IPC](docs/ipc.md)

## License

[GPL-3.0-or-later](LICENSE). The Rust workspace is based on [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next). See [third-party notices](THIRD-PARTY.md).
