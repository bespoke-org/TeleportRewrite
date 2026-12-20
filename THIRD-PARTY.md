# Third-party components

Teleport includes Rust code derived from the `xraytun-next/` subtree of [XrayTun Next v1.2.5](https://github.com/harodggg/xrayTun/tree/2e990323f1badc9b2c43a6a90bf7f7ebe2faf158/xraytun-next), commit `2e990323f1badc9b2c43a6a90bf7f7ebe2faf158`. The [original MIT notice](#xraytun-next) applies to the upstream code. Teleport contributors modified that code and added a native macOS app. As of December 14, 2026, Teleport as a whole is licensed under [GPL-3.0-or-later](LICENSE).

The macOS app includes [Xray-core](https://github.com/XTLS/Xray-core) built from the pinned upstream source with a change to isolate UDP DNS flows. The app includes the modified file `udp_fullcone.go` and `xray-dns.patch` in `Contents/Resources`. Teleport signs the executable and runs it as a separate process. Xray-core is available under the Mozilla Public License 2.0, included in the app as `Contents/Resources/Xray-LICENSE`. The app omits geoip.dat and geosite.dat.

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

## domain

```text
Copyright (c) 2018-2025, NLnet Labs. All rights reserved.

This software is open source.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

Redistributions of source code must retain the above copyright notice,
this list of conditions and the following disclaimer.

Redistributions in binary form must reproduce the above copyright notice,
this list of conditions and the following disclaimer in the documentation
and/or other materials provided with the distribution.

Neither the name of the copyright holder nor the names of its contributors
may be used to endorse or promote products derived from this software
without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```
