# Third-party components

Teleport includes Rust code derived from the `xraytun-next/` subtree of [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next), commit `2e990323f1badc9b2c43a6a90bf7f7ebe2faf158`. The [original MIT notice](LICENSES/XrayTun-MIT.txt) applies to the upstream code. Teleport contributors modified that code and added a native macOS app. As of December 14, 2026, Teleport as a whole is licensed under [GPL-3.0-or-later](LICENSE).

[Xray-core](https://github.com/XTLS/Xray-core) runs as a separate executable under its own MPL-2.0 license. The build script `macos/build.sh` packages the Swift app, tp, tp-daemon and tp-helperd. It does not copy Xray, geoip.dat or geosite.dat into the bundle.

The source tree’s `Cargo.lock` records the versions of the Rust dependencies. Each dependency retains its own license.
