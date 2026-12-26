<h3 align="center">
  <img src="macos/Resources/Icons/Ice.png" alt="" width="128" height="128"><br>
  Teleport
</h3>

<p align="center">A native Xray client for the desktop and command line.</p>

> [!NOTE]
> Teleport is in very early development and isn't ready for use yet.

On macOS, the menu bar app and `tp` control a system-wide VPN. For individual apps, `tp` can start a [local SOCKS5 and HTTP proxy](#local-proxy-on-macos-and-linux) on macOS and [Linux](#linux).

## Development builds

Sign in to GitHub and open the [latest successful builds from main](https://github.com/bespoke-org/TeleportRewrite/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush+is%3Asuccess). Choose the newest run and download the Teleport ZIP under **Artifacts**. The filename includes the Mac architecture and commit.

For a first install on macOS 26+, unzip the app and move it to Applications before opening it. These builds use ad-hoc signing and aren't notarized, so macOS may block them.

If Teleport is already installed, disconnect first and follow the [reinstall instructions](docs/macos.md#existing-installations). Replacing the app in Finder skips tunnel cleanup checks and service restarts.

## Quick start

To build from source, you need macOS 26+, Xcode 26+ with Swift 6.2+, Rust 1.89+ with Cargo, and [just](https://just.systems/).

```sh
just build
```

The build downloads and verifies [Xray-core](https://github.com/XTLS/Xray-core) and bundles it in `macos/.build/Teleport.app`. It doesn't launch the app or register background services.

1. Open Teleport with `just run` and [allow background activity](docs/macos.md#service-ownership) if prompted.
2. In **Settings → Portals**, click **+** and add a share link or subscription URL.
3. Choose a portal in the menu bar and click the power button to connect.

Quitting the app leaves the tunnel open. Click the power button again to disconnect.

## Command line

On macOS, [install `tp`](docs/macos.md#command-line-tool) in **Settings → General → Command Line**. The app and CLI share one session. Replace Berlin and Paris with the exact names from `tp portal list`, not nicknames from the app.

```sh
tp portal list
tp connect Berlin
tp status
tp disconnect
```

Run `tp connect` without a name to reuse the saved portal. Use `tp switch Paris` to change portals. A failed switch can leave you disconnected.

Run `tp --help` to list commands and `tp <command> --help` for options and examples. See [IPC](docs/ipc.md#cli-command-changes) for JSON output and exit codes.

## Local proxy on macOS and Linux

Only apps configured to use the proxy send traffic through Teleport. The proxy leaves system routes and DNS unchanged and has no kill switch. By default, SOCKS5 and HTTP share `127.0.0.1:1080` without authentication. Other local users can use it too.

On macOS, disconnect the VPN first, then run `tp connect --proxy Berlin`. Use `tp switch --proxy Paris` to switch portals. The proxy and VPN share the same saved portal.

### Linux

Linux supports proxy mode only. You need Rust 1.89+ with Cargo, [Xray-core](https://github.com/XTLS/Xray-core/releases/tag/v26.11.9) as `xray` on your PATH, `/bin/sh` for cleanup and `/usr/bin/curl` for remote subscriptions.

Run these commands as your regular user from the repository root. If `XDG_RUNTIME_DIR` is unset, set it to the same private directory in both terminals.

```sh
cargo build --locked -p tp-daemon -p tp-cli
target/debug/tp-daemon --socket "${XDG_RUNTIME_DIR:?}/teleport.sock"
```

Leave the daemon running. In a second terminal, import your links from `portals.txt` and replace Berlin with a portal name.

```sh
export PATH="$PWD/target/debug:$PATH"
export TP_SOCKET="${XDG_RUNTIME_DIR:?}/teleport.sock"
tp --socket "$TP_SOCKET" portal add - < portals.txt
tp --socket "$TP_SOCKET" connect --proxy Berlin
```

Pass `--socket` with every command and `--proxy` with `connect` and `switch`. To stop, run `tp --socket "$TP_SOCKET" disconnect`, then press Ctrl-C in the first terminal.

## Privacy and security

- The [kill switch](docs/macos.md#kill-switch) is off by default. When it's off, direct traffic can resume while Teleport reconnects.
- The [network helper](docs/macos.md#tunnel-setup-and-recovery) runs as root to change routes and DNS.
- Teleport stores credentials and subscription URLs [locally](docs/macos.md#local-files). Uninstalling keeps this data.
- [Latency checks](docs/ipc.md#portal-latency) send a request through each tested portal to Cloudflare by default.

[Report security issues privately](.github/SECURITY.md).

## Development

Run `just` to list commands. See [Contributing](.github/CONTRIBUTING.md) for checks and isolated testing.

[macOS guide](docs/macos.md) · [Architecture](docs/architecture.md) · [IPC](docs/ipc.md)

## License

[GPL-3.0-or-later](LICENSE). The Rust workspace is based on [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next). See [third-party notices](THIRD-PARTY.md).
