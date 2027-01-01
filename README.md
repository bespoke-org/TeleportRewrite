<h3 align="center">
  <img src="macos/Resources/Icons/Ice.png" alt="" width="128" height="128"><br>
  Teleport
</h3>

<p align="center">A native Xray client for the desktop and command line.</p>

> [!NOTE]
> Teleport is in very early development and isn't ready for use yet.

## Install with Homebrew

For a first install on an Apple Silicon Mac running macOS 26 or later:

```sh
brew install --cask bespoke-org/tap/teleport-app
```

Homebrew installs `/Applications/Teleport.app` and links `tp` by default. Open Teleport from Applications and follow the [setup guide](docs/macos.md#first-launch) before using `tp`.

The app isn't notarized. If macOS blocks it and you trust the release, choose **System Settings → Privacy & Security → Open Anyway**.

To update a release build, disconnect and use **Settings → About → Check for Updates** instead of `brew upgrade`. See the [Homebrew tap](https://github.com/bespoke-org/homebrew-tap) for removal instructions.

## Development builds

Sign in to GitHub and open the [latest successful builds from main](https://github.com/bespoke-org/TeleportRewrite/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush+is%3Asuccess). Choose the newest run and download either the DMG or the ZIP under **Artifacts**. Both contain the same app. The filenames include the version, Mac architecture and commit.

Starting with 0.10.3, these builds offer official releases in **Settings → About**, not other development builds. Automatic checks are opt-in.

For a first install on macOS 26+, open the DMG, drag Teleport to Applications and eject the disk image. If you chose the ZIP, unzip it and move Teleport to Applications. Open Teleport from Applications. These builds use ad-hoc signing and aren't notarized, so macOS may block them.

If Teleport is already installed, disconnect first and follow the [reinstall instructions](docs/macos.md#existing-installations). Replacing the app in Finder skips tunnel cleanup checks and service restarts.

## Quick start

To build from source, you need macOS 26+, Xcode 26+ with Swift 6.2+, Rust 1.89+ with Cargo, and [just](https://just.systems/).

```sh
just build
```

The build downloads and verifies [Xray-core](https://github.com/XTLS/Xray-core) and bundles it in `macos/.build/Teleport.app`. It doesn't launch the app or register background services.

1. Open Teleport with `just run` and [allow background activity](docs/macos.md#service-ownership) if prompted.
2. Paste a portal link or subscription URL during setup, or use **Settings → Portals → + Add** later.
3. Choose a portal in the menu bar and click the power button to connect.

Quitting the app leaves the tunnel open. Click the power button again to disconnect.

## Command line

Homebrew users can skip CLI setup. For other macOS installs, [install `tp`](docs/macos.md#command-line-tool) in **Settings → About**.

The app and CLI share one session. Replace Berlin and Paris with the exact names from `tp portal list`, not nicknames from the app.

```sh
tp portal list
tp connect Berlin
tp status
tp disconnect
```

Run `tp connect` without a name to reuse the saved portal. Use `tp switch Paris` to change portals. A failed switch can leave you disconnected.

For a local SOCKS5 and HTTP proxy, disconnect the VPN and run `tp connect --proxy Berlin`. Only apps configured to use the proxy send traffic through it. The default listener at `127.0.0.1:1080` accepts connections from any local user without authentication.

Run `tp --help` to list commands and `tp <command> --help` for options and examples. See [IPC](docs/ipc.md#cli-scripts) for JSON output and exit codes.

## Linux

Full Linux support is planned. For now, only the CLI's local proxy mode is available, and it's experimental.

## Development

Run `just` to list commands. See [Contributing](.github/CONTRIBUTING.md) for checks and isolated testing.

[macOS guide](docs/macos.md) · [Architecture](docs/architecture.md) · [IPC](docs/ipc.md)

## License

[GPL-3.0-or-later](LICENSE). The Rust workspace is based on [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next). See [third-party notices](THIRD-PARTY.md).
