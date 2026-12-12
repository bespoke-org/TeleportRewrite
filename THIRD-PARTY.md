# Third-party components

Teleport includes Rust code derived from the `xraytun-next/` subtree of [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next), commit `2e990323f1badc9b2c43a6a90bf7f7ebe2faf158`. The original copyright notice and MIT terms are in [LICENSE](LICENSE).

[Xray-core](https://github.com/XTLS/Xray-core) runs as a separate executable under its own MPL-2.0 license. The current [app build](macos/build.sh) packages the Swift app, tp-daemon and tp-helperd. It does not copy Xray, geoip.dat or geosite.dat into the bundle.

[Cargo.lock](Cargo.lock) records the versions of the Rust dependencies. Each dependency retains its own license.
