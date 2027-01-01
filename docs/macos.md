# macOS

## First launch

Choose an icon, then paste a single portal link or subscription URL. **Add Portal** saves the link immediately in a private, unencrypted file. Teleport downloads subscriptions and may probe servers while disconnected. **Add Later in Settings** skips the link, not routing. Closing the window keeps the icon and any saved portals. You can change the icon, portals and routing later in **Settings**.

**No extra rules** leaves routing unchanged. **Russia** adds `geosite:category-ru → Direct`, **China** adds `geosite:cn → Direct`. These groups match destination sites, not exit servers. Direct exposes your IP to matching sites. The VPN kill switch overrides Direct. Review or remove the local rule in **Settings → Routing**.

**Teleport** saves the selected rule and closes setup. Choose a portal and connect from the menu bar. Upgrades skip setup. If Teleport detects the original app’s data, it offers migration instead.

## Import from the original Teleport

Disconnect, finish any network recovery and quit the original app (`dev.x.teleport`) before replacing it. Keep a copy of that app and its Keychain item. The installed menu app looks for the original encrypted snapshot. Choose **Import** on first launch or retry under **Settings → Portals**. **Not Now** leaves the snapshot and key alone.

Import uses Keychain, downloads subscriptions again and may probe servers while disconnected. The new app stores links unencrypted in private files. It copies compatible standalone portals and names. It does not copy cached subscription members, routing, protection, the selected server or automatic connections. Review these settings before connecting.

Migrated VLESS and Trojan portals require TLS or Reality, including on subscription refresh. Retries skip existing portals and subscription URLs. Check the original app for skipped items; refresh partial subscriptions before retrying. Keep the originals until you verify the result. Removing the old v13 network helper is a separate administrator decision. If Teleport cannot verify the installation or sees recovery records, resolve them in the original app first.

## Existing installations

For a newer official release, use **Settings → About → Check for Updates**. This also works in CI builds from `main` starting with 0.10.3. Automatic checks are opt-in. Disconnect and finish any tunnel or kill switch recovery before clicking **Install Update**. The download pauses background services. Choose **Install and Relaunch**. Teleport keeps your portals and settings and skips Connect on launch once. The app and its parent folder must be writable by the owner. Sparkle won’t elevate or clear quarantine.

If About says **Manual updates only**, the installed copy needs a manual replacement before it can check for releases. `just reinstall` builds from source and leaves updates off unless you set [both update variables](#release-builds). Disconnect and wait for cleanup first. Disable Connect on launch if you want to stay offline. Run `just reinstall` from the repository root to replace `/Applications/Teleport.app` and restart its services. Don't overwrite a registered bundle in Finder. `just uninstall` keeps settings, portals and subscriptions.

Before reopening the app, `just reinstall` waits for the installed daemon to respond and checks the network helper if it was registered before replacement. If service setup fails, the new app remains installed but closed. Check **System Settings → General → Login Items & Extensions → Background App Activity**, then open Teleport and [retry setup](#setup-incomplete-after-reinstalling).

For a protocol mismatch, use the installed commit's CLI for the installer's status check. Replace `INSTALLED_COMMIT` with that commit:

```sh
previous=$(mktemp -d) &&
git archive -o "$previous/source.tar" INSTALLED_COMMIT &&
tar -xf "$previous/source.tar" -C "$previous" &&
TP_CLI_MANIFEST="$previous/Cargo.toml" just reinstall
```

For the old bundle ID `dev.bespoke.teleport.rewrite.menubar`, use `just uninstall && just install` instead of `just reinstall`, keeping the CLI override on uninstall. Check the ID with `plutil -extract CFBundleIdentifier raw /Applications/Teleport.app/Contents/Info.plist`. Older copies may be named `TeleportRewrite.app`.

If the old services belong to a `just run` build, disconnect, quit and run `macos/.build/Teleport.app/Contents/MacOS/TeleportMenuBar --unregister-services` from that checkout before rebuilding.

After an update, click **Open Login Items**, allow Teleport under **Background App Activity** and click **Check Again** in Teleport. **Not Now → Quit Teleport** keeps the repair pending. **Open Without Repair** discards the update receipt, not tunnel recovery records. In 0.9.0, choose **Quit**, allow background activity and reopen Teleport. You may need to reopen it twice.

If a Sparkle installation stalls, let the installer finish. If it failed and services remain paused, restart the Mac and reopen Teleport. Never bypass a failed recovery check.

### Setup incomplete after reinstalling

For **Permission needed**, allow Teleport under **Background App Activity**. If the menu offers **Check Again**, try that first. **Reset Connection** can restart a stalled service but may disconnect an active session.

If **Retry background service setup** keeps failing after replacing a development build, macOS may still associate Teleport with the old copy. Try these steps only if you can identify the retired app in the Trash and Teleport isn't already listed under **Open at Login**.

1. Confirm Teleport is disconnected, **Connect on launch** is off and no recovery is pending. If unsure, stop. Quit Teleport and System Settings.
2. Save a ZIP of the retired app outside the Trash. Verify the archive before removing only that old app. Keep `/Applications/Teleport.app` and your data. Don't empty the Trash.
3. In **System Settings → General → Login Items & Extensions → Open at Login**, add `/Applications/Teleport.app` before opening it. Check that the entry points to the installed app.
4. Open Teleport and check for **Disconnected**. Remove only the temporary login item you added. If setup still fails, ask for help rather than resetting other apps’ permissions.

## Service ownership

Allow Teleport under System Settings → General → Login Items & Extensions → Background App Activity. The LaunchAgent runs `tp-daemon` and Xray as the user. On first VPN use, Teleport registers the root helper. If recovery needs it earlier, use Set Up Connection in the menu.

Only the helper changes routes, DNS and PF. It [checks the caller's audit token and code signature](../crates/tp-helperd/src/trust.rs) against the bundled daemon's signing requirement. Keep the bundle together and register services from one location only. Use [standalone mode](ipc.md#standalone-mode) for other checkouts.

## Command line tool

In **Settings → About**, click **Install** to link `/usr/local/bin/tp` to the bundled `Contents/MacOS/tp` for all users. `just uninstall` removes the matching link. `just cli status` needs no link. `tp doctor` checks local components without contacting portals.

## Tunnel setup and recovery

The daemon resolves portal addresses before changing routes. The helper creates the tunnel and passes its descriptor to the daemon. The helper commits routes and DNS only after the daemon confirms Xray is ready. On disconnect or crash, [rollback](../crates/tp-macosnet/src/imp/mod.rs) restores previous DNS only if the service still has Teleport's resolver list.

After wake or an uplink change, Teleport retries the VPN when the network returns. Without a kill switch, apps can connect directly during recovery, including guest Wi-Fi sign-in. `tp disconnect` cancels recovery. If cleanup stalls, check helper approval and retry. Never delete [session records](#local-files).

## Kill switch

Off by default. `enabled` is a preference, `armed` confirms the filter, and `unknown` means you can't rely on protection. Once armed, the filter can block direct traffic even after the tunnel fails.

- After a protected connection fails, `tp connect` retries with pinned addresses.
- **Allow Direct Traffic** in the menu or `tp disconnect` releases the block **for all apps**. Confirm `disconnected` and an absent or `enabled` kill switch in `tp --json status`. For guest Wi-Fi, sign in and reconnect. Reboot clears the session filter. There's no boot protection.

Initial hostname resolution precedes protection. PF permits loopback, DHCP, IPv6 neighbor discovery, tunnel traffic and portal endpoints. Other apps can reach the same endpoints. Pre-existing PF states can prevent setup. External PF changes can invalidate protection. Reserve `com.apple/000.Teleport` for Teleport.

## Profile DNS

The destination portal controls DNS, independent of [routing rules](architecture.md#routing). Proxy mode leaves system DNS alone. In VPN mode the helper changes the network service's DNS. By default Xray forwards intercepted queries through the portal to `1.1.1.1` or `1.0.0.1`.

Xray profiles can specify one or two HTTPS resolvers in `dns.servers` with `queryStrategy: UseIP`. Omit outbound `targetStrategy` or use `AsIs` for every group member and fallback.

The [forwarder](../crates/tp-daemon/src/session/doh.rs) tries the next resolver on failure, never the system resolver. Apps can use their own DNS. The [temporary resolver experiment](https://github.com/bespoke-org/TeleportRewrite/issues/92) did not verify macOS fallback on timeout.

## Local files

Keep `$XDG_DATA_HOME/teleport` or `~/.local/share/teleport` private. Settings, cached subscriptions, imported links and startup `xray.json` are unencrypted. Treat subscription URLs and QR codes as credentials. Debug logs can reveal domains and IPs. Automatic latency probes can expose your physical IP to unselected providers even during a VPN session.

Recovery uses `tun-session.json` and `kill-switch.json` in that directory, `/Library/Application Support/Teleport/helper-session.json` and `/var/run/teleport-kill-switch`.

## Release builds

Keep `v0.8.0` in draft: it lacks an updater. Public builds are ad-hoc signed, not notarized. [Static Sparkle](../macos/Sparkle/build.sh) preserves Hardened Runtime and library validation. Review [the patch](../macos/Sparkle/teleport.patch) when upgrading Sparkle.

- Protect release tags. Require approval and restrict `sparkle-signing` and `github-pages` to release tags. Reserve Pages for the [feed workflow](../.github/workflows/appcast.yml), which replaces the entire site.
- Keep the original EdDSA key backed up offline. Store `TP_UPDATE_PRIVATE_KEY` only in `sparkle-signing`. Set repository variables `TP_UPDATE_PUBLIC_KEY` and `TP_ADHOC_UPDATES=true`, leave `TP_UPDATE_TEAM_ID` unset. CI for `main` and release tags embeds `https://bespoke-org.github.io/TeleportRewrite/appcast.xml`. For local builds set `TP_UPDATE_FEED_URL` and `TP_UPDATE_PUBLIC_KEY` together.
- Tag the merged release commit on `main` as `v0.X.0`. [CI](../.github/workflows/ci.yml) creates a draft. Before publishing, verify `shasum -a 256 -c SHA256SUMS` and match the DMG digest to the unexpired artifact from the successful tag run. Put only that DMG and matching `.md` notes in a private `archives/` directory. With [pinned tools](../scripts/sparkle-tools.sh), pipe the key from secure storage to `scripts/appcast.sh "$PWD/tools/bin" "$PWD/archives" "$PWD/site" "v0.X.0"`. Stop if either signature fails. Test installation, upgrade, cancellation and service recovery on a disposable Mac.
- With `TP_APPCAST_ENABLED=true`, publish as **Latest**. Verify the signed feed and release before approving Pages. Never move a tag or change published assets or signed notes. Ship a higher build.

## Icon previews

Regenerate from the repository root:

```sh
swift macos/Resources/RenderIcon.swift "$(xcode-select -p)/../Applications/Icon Composer.app/Contents/Executables/ictool"
```
