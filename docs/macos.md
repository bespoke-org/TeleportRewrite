# macOS app

## Build and install

[build.sh](../macos/build.sh) builds the Swift executable, tp-daemon and tp-helperd. It signs the daemon first and embeds its designated requirement in the helper. Keep the three components together when updating, especially with ad-hoc signatures.

- `just build` creates `macos/.build/Teleport.app`. `just run` opens that development bundle.
- `just install` installs and opens `/Applications/TeleportRewrite.app`. It refuses to overwrite an existing app. This path keeps a separate `/Applications/Teleport.app` untouched.
- `just reinstall` replaces the installed copy, restarts registered jobs and opens the updated menu. Disconnect Rewrite first. The installer checks the managed daemon's status and asks for sudo if the system helper is registered. It preserves subscriptions, settings and service registrations.
- Pick one location for registration. If you have been running the installed copy, use `just reinstall` to test an update. Opening a second development bundle does not replace running services.

The short version comes from `workspace.package.version` in [Cargo.toml](../Cargo.toml). Regenerate Cargo.lock after a version bump. The build number defaults to the current Git commit count, or 1 outside Git. Set `BUILD_NUMBER` to supply a specific number, especially with shallow history.

The default signature is ad hoc. For local Apple Development signing use `CODE_SIGN_IDENTITY="Apple Development" just build`. For distribution, use a Developer ID Application identity and notarize and staple separately. The script verifies signatures and stops before distribution.

## Service ownership

The app registers the [LaunchAgent](../macos/LaunchAgents/dev.bespoke.teleport.daemon.plist) using SMAppService. The agent runs as the logged-in user. Its PATH includes /opt/homebrew/bin and /usr/local/bin for an externally installed Xray. Use `TP_XRAY_BIN` or `--xray` when launching the daemon manually.

On first Connect, the app registers the [LaunchDaemon](../macos/LaunchDaemons/dev.bespoke.teleport.helper.plist). You can also register it in Teleport Settings under Permissions if startup recovery needs the helper. Click the permission message to open **System Settings → General → Login Items & Extensions**. Enable Teleport under **Background App Activity**. The app checks for approval while permission is pending. The helper runs as root and restricts its socket to root and the admin group.

If the daemon becomes unavailable, **Check Again** reopens the status connection. **Reset Connection** re-registers the user agent and can interrupt a running tunnel. Quitting the menu leaves the agent and any active connection running.

## Tunnel setup and recovery

1. The helper restores outstanding network changes before serving requests. Once it binds `/var/run/teleport-helper.sock` and sets permissions, it posts a [Darwin notification](../crates/tp-helperproto/src/ready.rs). When opening a new tunnel the daemon can wait up to ten seconds for this signal. It repeats only the socket open. The helper still [verifies the peer](../crates/tp-helperd/src/trust.rs) using its audit token and the embedded signing requirement.
2. The daemon checks the independent [helper protocol](../crates/tp-helperproto/src/lib.rs) with Status and discovers the physical uplink. TunUp creates the interface. TakeTunFd transfers the descriptor with SCM_RIGHTS. Closing the socket discards an unclaimed session.
3. [tp-datapath](../crates/tp-datapath/src/lib.rs) makes the descriptor inheritable by Xray. Xray validates the TUN configuration during startup. Only after readiness does the daemon request CommitRoutes. The helper installs bypass routes before the default routes and records the previous DNS configuration. The current resolver is 1.1.1.1 through the selected node.
4. During disconnect the daemon stops Xray and asks the helper to undo that session's changes. It stays in Disconnecting until cleanup succeeds. If interrupted, the daemon finishes cleanup on its next launch before accepting requests. See [session cleanup](../crates/tp-daemon/src/session/cleanup.rs) and [rollback](../crates/tp-macosnet/src/imp/mod.rs).

The daemon gives Xray five seconds to exit after SIGTERM and another three after SIGKILL. If it cannot confirm exit, it attempts network rollback and exits with an error. It keeps the session record if the helper cannot confirm cleanup.

## Local files

The user daemon owns `$XDG_DATA_HOME/teleport` or `~/.local/share/teleport`. A standalone instance can override this with `--state-dir`. Only one daemon may own a state directory.

- `settings.json`, `subscriptions.json`, `imported-nodes.json` and optional `subscription.txt` contain settings or provider data.
- `xray.json` is the generated connection configuration. Probe configurations go over stdin.
- `tun-session.json` identifies a session whose teardown must be confirmed. The helper keeps the system rollback snapshot in `/Library/Application Support/Teleport/helper-session.json`.

Treat provider data and generated configurations as sensitive. Do not delete session records to resolve an outstanding disconnect.
