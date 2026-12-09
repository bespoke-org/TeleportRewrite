# Teleport

Teleport starts with the Rust workspace from [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next). The native Swift menu bar app monitors the daemon’s connection status.

| Path | Purpose |
| --- | --- |
| `Cargo.toml`, `crates/` | Rust workspace, including the daemon, CLI, IPC contract, Xray process manager and privileged helper. |
| `macos/Sources/App/` | Native SwiftUI menu bar app and Settings window. |
| `macos/Sources/DaemonClient/` | Read-only Swift client for the Rust daemon's Unix socket. The wire types are defined in [tp-contract](crates/tp-contract/src/protocol.rs). |
| `macos/Tests/` | Tests for the macOS client. |
| `scripts/` | Rust verification scripts. |
| `docs/` | [Upstream architecture](docs/architecture/ARCHITECTURE.md), [macOS helper and rollback notes](docs/design/MACOS-APP-PLAN.md), and [historical upstream verification records](docs/verification/). |

## Run the macOS app

On macOS 26 or later with Swift 6.2 or later, run this from the repository root:

```sh
./macos/build.sh --open
```

The script builds and signs `macos/.build/Teleport.app`. Click the portal icon to see the connection status and browse destinations reported by the daemon. A checkmark identifies the connected destination. The app reads the initial status from `/tmp/teleport.sock`, subscribes to state changes and reconnects when the daemon restarts. To observe a different daemon, launch its executable with `TP_SOCKET=/path/to/socket macos/.build/Teleport.app/Contents/MacOS/TeleportMenuBar`. Use `tp-cli` to connect or disconnect.

## Run the Rust workspace

Build the Rust workspace from the repository root with `cargo build --workspace --locked`. Running the daemon's real-Xray integration test also requires an Xray executable. Upstream used v26.3.27. Its release notes identify real-Mac TUN acceptance as outstanding. [Upstream release](https://github.com/harodggg/xrayTun/releases/tag/xraytun-next-v1.2.5)

Start `./target/debug/tp-daemon`, then run `./target/debug/tp-cli --socket /tmp/teleport.sock status` in another terminal. Use `TP_XRAY_BIN` to select an Xray executable. The daemon stores settings and subscriptions in `$XDG_DATA_HOME/teleport` or `~/.local/share/teleport`. To reuse existing settings, pass the previous directory with `--state-dir`.

The Rust crates come from the upstream `xraytun-next/` subtree at commit `2e990323f1badc9b2c43a6a90bf7f7ebe2faf158`. The English translations of the upstream app plans, installation guides and release notes are available in local commit `93917b7`. The [MIT license](LICENSE) and [third-party notices](THIRD-PARTY.md) are copied from the same commit. Xray-core is a separate executable.
