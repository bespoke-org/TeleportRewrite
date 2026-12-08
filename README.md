# TeleportRewrite

TeleportRewrite starts with the Rust workspace from [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next). The native macOS client will use the same daemon protocol as the CLI.

| Path | Purpose |
| --- | --- |
| `Cargo.toml`, `crates/` | Rust workspace, including the daemon, CLI, IPC contract, Xray process manager and privileged helper. |
| `macos/Sources/App/` | Native SwiftUI application code will live here. |
| `macos/Sources/DaemonClient/` | Swift client for the Rust daemon's Unix socket. The wire types are defined in [xt-contract](crates/xt-contract/src/protocol.rs). |
| `macos/Tests/` | Tests for the macOS client. |
| `scripts/`, `packaging/`, `docs/` | Verification scripts, packaging resources and upstream documentation. |

Build the Rust workspace from the repository root with `cargo build --workspace --locked`. Running the daemon's real-Xray integration test also requires an Xray executable. Upstream used v26.3.27. Its release notes identify real-Mac TUN acceptance as outstanding. [Upstream release](https://github.com/harodggg/xrayTun/releases/tag/xraytun-next-v1.2.5)

The Rust crates come from the upstream `xraytun-next/` subtree at commit `2e990323f1badc9b2c43a6a90bf7f7ebe2faf158`. The [upstream README](docs/xraytun-next-upstream.md) is preserved as a historical document. Its relative paths refer to the original subtree root. The [MIT license](LICENSE) and [third-party notices](THIRD-PARTY.md) are copied from the same commit. Xray-core is a separate executable.
