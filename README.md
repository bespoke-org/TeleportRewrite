# Teleport

Teleport is a native macOS menu bar app for connecting to a VPN through Xray. A per-user Rust daemon owns the connection. Quitting the menu bar app leaves an active tunnel running.

## Quick start

Use macOS 26+, Swift 6.2+, Rust 1.89+ with Cargo, and [just](https://just.systems/). The workspace uses the stable Rust toolchain. Install [Xray-core](https://github.com/XTLS/Xray-core) separately before connecting. The background daemon searches Homebrew and system directories.

```sh
just run
```

To build without opening the app or registering services, use `just build`. Local builds use ad-hoc signing by default.

On first launch, click the permission message if macOS asks for approval. Enable Teleport under **System Settings → General → Login Items & Extensions → Background App Activity**. On the first connection, macOS may also ask for administrator approval for the network helper.

Open **Settings → Portals** and click **+** beside Standalone to paste a share link or beside Subscriptions to add a provider URL. Select a destination from the menu bar. You can also import from the CLI.

```sh
just cli import-nodes - < links.txt
just cli add-subscription "$SUBSCRIPTION_URL"
just cli nodes
just cli status
just logs 50
```

Selecting a destination while disconnected saves it for the next connection. Selecting one while connected switches the tunnel.

After sleep or a network change, Teleport waits for a network and reconnects to the same destination, even with the menu closed. Use the power button to cancel or choose another destination. Traffic may go directly over the network while the tunnel is being rebuilt. Teleport has no kill switch.

To run `tp status` and `tp nodes` directly in Terminal, open the copy of Teleport in Applications, go to **Settings → General → Command Line** and click **Install**. The [bundled CLI](docs/macos.md#command-line-tool) automatically uses the menu bar app’s daemon. For a standalone daemon, pass [`--socket <path>`](docs/ipc.md#standalone-mode).

## Privacy and security

Teleport saves subscription URLs, imported credentials and generated Xray configurations in [local files](docs/macos.md#local-files). Uninstalling the app keeps your data. Use only providers you trust. Keep links, configs and logs private.

The [network helper](docs/macos.md#tunnel-setup-and-recovery) runs as root to change routes and DNS. [Portal checks](docs/ipc.md#portal-latency) send an HTTP request through each tested portal to Cloudflare by default. [Report security issues privately](SECURITY.md).

## Development

See [Contributing](CONTRIBUTING.md) for isolated testing and pull requests. [CI](.github/workflows/ci.yml) runs `just lint`, `just test`, `just test-xray` and `just build` on macOS. A separate Linux job tests the Rust workspace with the minimum supported Rust version.

The daemon uses `/usr/bin/curl` 7.84 or later to read subscription headers from the final HTTP response.

Run `just` to list the commands. Run them from the checkout or any subdirectory.

| Command | Purpose |
| --- | --- |
| `just build` / `just run` | Build the signed development bundle at `macos/.build/Teleport.app`, optionally opening it. |
| `just install` / `just reinstall` | Install `/Applications/Teleport.app` or update an [existing installation](docs/macos.md#existing-installations) in place. |
| `just uninstall` | Unregister both services and remove Teleport. Keep settings, subscriptions and destinations for the next install. |
| `just cli <command>` | Run a command against the user daemon. See [IPC](docs/ipc.md) for socket options. |
| `just logs [lines]` | Show the most recent daemon logs. Defaults to 100 lines. |
| `just test` | Run the Rust workspace, Swift tests and a Swift-to-Rust integration test without Xray. |
| `just test-xray` | Validate generated configs, probe diagnostics and a loopback data transfer with real Xray. Set `TP_XRAY_BIN` or put `xray` on PATH. |
| `just fmt` | Format both the Rust workspace and the macOS package. |
| `just lint` | Check formatting, run Clippy and compile the Swift app and tests with warnings treated as errors. |

Swift uses Xcode’s `swift-format` with [100 columns and four-space indentation](macos/.swift-format). Rust uses the default workspace settings for `rustfmt`.

To run one suite, use `just test-rust`, `just test-swift` or `just test-integration`. These commands are omitted from the default list. The Rust suite also runs on Linux.

The tests use temporary state and local sockets. They do not establish a system VPN. For manual daemon development see [standalone mode](docs/ipc.md#standalone-mode).

## Code and documentation

- [Architecture](docs/architecture.md) covers the [Rust workspace](crates/) and [Swift app](macos/Sources/App/).
- [IPC](docs/ipc.md) describes the protocol used by the [Swift client](macos/Sources/DaemonClient/) and [CLI](crates/tp-cli/).
- [macOS](docs/macos.md) covers service registration, signing, versioning, networking and recovery.

## License

Teleport is free software. You can redistribute it and modify it under the [GNU General Public License](LICENSE) as published by the Free Software Foundation, either version 3 or, at your option, any later version (`GPL-3.0-or-later`). It comes without warranty, including any implied warranty of merchantability or fitness for a particular purpose.

The Rust workspace is based on [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next). Its original code remains available under the [upstream MIT license](LICENSES/XrayTun-MIT.txt). See [third-party notices](THIRD-PARTY.md).
