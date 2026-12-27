# Third-party components

Teleport includes Rust code derived from the `xraytun-next/` subtree of [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next), commit `2e990323f1badc9b2c43a6a90bf7f7ebe2faf158`. The [original MIT notice](#xraytun-next) applies to the upstream code. Teleport contributors modified that code and added a native macOS app. As of December 14, 2026, Teleport as a whole is licensed under [GPL-3.0-or-later](LICENSE).

The macOS app includes [Xray-core](https://github.com/XTLS/Xray-core) from the official macOS release archives. Teleport signs the executable and runs it as a separate process. Xray-core is available under the Mozilla Public License 2.0, included in the app as `Contents/Resources/Xray-LICENSE`. The app also includes `geosite.dat` and `geoip.dat` from the same archive for provider TCP routing. See [XTLS/Xray-rules-dat](https://github.com/XTLS/Xray-rules-dat) for the data sources and GPL-3.0 license.

Builds with in-app updates statically link [Sparkle 2.11.1](https://github.com/sparkle-project/Sparkle/tree/2.11.1) with [local changes](https://github.com/bespoke-org/TeleportRewrite/blob/main/macos/Sparkle/teleport.patch) to resource lookup and installation. The app includes [Sparkle’s MIT license and the notices for its bundled components](https://github.com/sparkle-project/Sparkle/blob/2.11.1/LICENSE) in `Contents/Resources/Sparkle-LICENSE`.

The source tree’s `Cargo.lock` records the versions of the Rust dependencies. The macOS build collects license and notice files from the resolved Rust dependencies, including nested notices for bundled code and data, in `Contents/Resources/Rust-Notices.txt`. The macOS helper uses `security-framework` and `security-framework-sys` (MIT OR Apache-2.0) for code signing checks.

Profile DNS uses `domain` (BSD-3-Clause) for DNS wire messages, `reqwest` (MIT OR Apache-2.0) with rustls (Apache-2.0 OR ISC OR MIT) for HTTPS, `rustls-pki-types` (MIT OR Apache-2.0) for server names, and `tempfile` (MIT OR Apache-2.0) for private socket directories. The loopback tests use `rcgen` and `tokio-rustls` (both MIT OR Apache-2.0) to serve synthetic HTTPS responses.

## XrayTun Next

```text
MIT License

Copyright (c) 2026 harodggg

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
