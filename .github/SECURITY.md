# Reporting a vulnerability

Use **Security → Advisories → Report a vulnerability** in this repository to send a private report to the maintainers. If the button is missing, open an issue asking us to enable private reporting. Leave all details of the vulnerability out of that issue.

Please include the affected commit or app version, macOS and Xray versions, the expected and actual behavior, and steps to reproduce with synthetic data. Describe any impact on credentials, local permissions, traffic routing or recovery after a disconnect.

Even in a private report, omit real subscription URLs, share links, credentials, generated configurations and raw logs. If a credential was exposed, revoke or rotate it with the provider.

See [local files](../docs/macos.md#local-files) for sensitive data locations and [tunnel recovery](../docs/macos.md#tunnel-setup-and-recovery) for how Teleport restores network settings.
