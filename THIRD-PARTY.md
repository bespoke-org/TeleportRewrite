# Third-party components

The MIT [license](LICENSE) covers the source in this repository, including Rust, TypeScript, configuration and scripts.

Release DMGs and ZIPs also distribute the following components under their own licenses.

| Component | Location | License | Notes |
|---|---|---|---|
| **Xray-core** | `Contents/Resources/xray` | **MPL-2.0** | Invoked as an independent process. Upstream treats this as separate distribution rather than a derivative work. See the [Xray-core repository](https://github.com/XTLS/Xray-core). |
| `geoip.dat` / `geosite.dat` | `Contents/Resources/` | Distributed with Xray-core | See above. |

## Why this notice has its own file

Adding these notices to `LICENSE` caused GitHub to report `{"key":"other"}` for `gh repo view --json licenseInfo`. Keeping the MIT text in `LICENSE` allows GitHub to recognize it while keeping the third-party notices available separately.

## License wording in the UI and on the website

State both licenses when describing distribution:

* Repository source is **MIT**.
* Bundled **Xray-core is MPL-2.0** and runs as an independent process.

Avoid implying that the entire release is MIT-licensed.
