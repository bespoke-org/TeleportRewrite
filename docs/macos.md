# macOS app

## Build and install

[build.sh](../macos/build.sh) builds the Swift executable, `tp`, `tp-daemon` and `tp-helperd`. It signs the daemon first and embeds its designated requirement in the helper. Keep the whole bundle together when updating, especially with ad-hoc signatures.

[fetch-xray.sh](../macos/fetch-xray.sh) downloads the official Xray archive for the daemon’s architecture and caches it under `macos/.build/xray`. Every build verifies the archive’s SHA-256 and checks that the extracted Xray supports the daemon’s architecture before signing it. To upgrade, update the version and both archive hashes in [xray-release.json](../macos/xray-release.json), then run the [checks](../.github/CONTRIBUTING.md). The build uses this version for the source link in the bundled third-party notices.

- `just build` creates `macos/.build/Teleport.app`. `just run` opens that development bundle.
- `just install` installs and opens `/Applications/Teleport.app`. It refuses to overwrite an existing app.
- `just reinstall` replaces the installed copy, restarts registered jobs and opens the updated menu. Disconnect Teleport first. The installer checks the connection again after any sudo prompt and after quitting the menu. It locks the installed app and checks for a pending in-app update, even one started by another login, before swapping the two copies. If a service restart fails, it still attempts the other service and opens the menu before returning an error.
- `just uninstall` quits the menu, unregisters the agent and helper, and moves Teleport to the Trash. It removes stale sockets, the generated `xray.json`, app caches and the empty helper directory. Disconnect Teleport first. Uninstall stops if tunnel recovery is pending. It can ask for sudo to clean up the system helper's files.
- Pick one location for registration. If you have been running the installed copy, use `just reinstall` to test an update. Opening a second development bundle does not replace running services.

Run `just version` to see the Teleport version, build number, commit and channel for the current checkout. The app, `tp`, `tp-daemon` and `tp-helperd` use `workspace.package.version` in [Cargo.toml](../Cargo.toml). Each bundled Rust tool reports it with `--version` without starting a service. Xray and the IPC protocol keep their own versions.

Local and CI builds use the number of commits reachable from `HEAD` as `CFBundleVersion`. Development builds from a shallow clone or a source archive default to build 1. Set `BUILD_NUMBER` to override the development build number.

Builds default to `development`, even at a tag. To mark a build as `release`, use `RELEASE_TAG=v0.8.0 just build` for version `0.8.0`. This requires a clean checkout with full history, the matching tag at `HEAD`, a zero patch and no build number override. This only sets build metadata. It does not publish, notarize or change the signing identity.

New builds default to ad-hoc signing. For local Apple Development signing use `CODE_SIGN_IDENTITY="Apple Development" just install`. When the installed app or its registered services specify a signing team, `just reinstall` defaults to Apple Development and verifies that the app, CLI, daemon, helper and Xray match that team before replacing anything. Set `CODE_SIGN_IDENTITY` explicitly to select a particular certificate. Ad-hoc releases have no Apple signing team or notarization. Sparkle verifies updates with a separate public key.

If an earlier reinstall left the menu on **Checking connection…** because macOS rejected the services at launch, run `just reinstall` again. For a job that failed to spawn with exit 78 and has no process, the installer checks for outstanding tunnel cleanup and asks the newly installed app to renew that registration. If macOS removes the old job but rejects the replacement, the installer retries once. The menu can still open while the helper needs approval. In **System Settings → General → Login Items**, enable **Teleport.app** under Background Activity. If helper setup is still incomplete, open the Teleport menu and try connecting again.

### Disk image

Run `just dmg` on macOS to build the app and create `macos/.build/Teleport-<version>-<arch>.dmg`. Packaging requires `uv` (`brew install uv`). Only this step uses `uvx` to run a pinned version of `dmgbuild`. The [Finder layout](../macos/DMG/settings.py) uses a 600 × 320 pt background and its `@2x` counterpart. The app and Applications folder are real Finder items, not part of the artwork.

[Packaging](../macos/dmg.sh) verifies the image checksum, mounts it read-only without opening Finder, checks the app signature, Applications link and layout files, then ejects it. CI verifies both formats on pull requests and uploads the DMG and ZIP as separate artifacts on pushes to `main`.

For a first install, drag Teleport to Applications. If you double-click the app on the image instead, choose **Move to Applications** or **Quit**. Teleport verifies the copy and reveals it in Finder without launching it. Eject the image and open Teleport from Applications.

The app checks for a read-only volume before migrating preferences, managing services or starting the menu. It also refuses maintenance commands from the image. Writable development builds such as `just run` still work. The move never replaces `Teleport.app` or `TeleportRewrite.app`. For upgrades, see [Existing installations](#existing-installations).

### Release drafts

Before pushing a tag, configure [the public update key and signing policy](#publishing-the-signed-feed). Tag CI will not create a manual-only release. A release PR increments the minor version and resets the patch to zero. Once it merges, fetch `origin/main`, check the merge commit and push its matching `v<version>` tag. Tag the merge commit on `main`, not the PR branch. The tag and CI run are public. The DMG is available as an Actions artifact even while the GitHub Release is a draft.

[CI](../.github/workflows/ci.yml) checks the tag and version, reruns the macOS and Linux checks on that commit and builds the release-channel app for Apple silicon. It attaches `Teleport-v<version>-arm64.dmg` and `SHA256SUMS` to the draft, downloads both and verifies them. To check a download locally, run `shasum -a 256 -c SHA256SUMS` beside the DMG.

GitHub generates the initial notes from merged PR titles and links since the previous release. Review them in [Releases](https://github.com/bespoke-org/TeleportRewrite/releases). Summarize user-visible changes and any upgrade instructions first. For the first release, replace the project history with a short introduction. No separate changelog is required.

If a step fails, check for a partial draft. CI won't overwrite an existing release or draft. Save any edits, remove only the incomplete draft and rerun the failed job without moving the tag.

**Keep `v0.8.0` in draft.** It has no updater. Use a new release tag for the first public build. Ad-hoc signing is not notarization. macOS may block the app. Test first launch, upgrading and service recovery on a disposable Mac before publishing ([#52](https://github.com/bespoke-org/TeleportRewrite/issues/52)).

### In-app updates

Open **Settings → About** to see the installed version. In builds with Sparkle, click **Check for Updates** below the version. Automatic checks are off by default. Turning them on lets Sparkle look for releases while Teleport is running. When an update is available, Sparkle opens a separate window with the release notes. A background check can open this window behind other apps. Teleport still asks before downloading and installing. Builds without a feed, copies outside `/Applications/Teleport.app` and sessions with `TP_SOCKET` show **Manual updates only**.

You can check while connected. To install, disconnect first and finish any pending tunnel or kill switch recovery. Teleport won’t disconnect for you. If another operation or a latency probe is running, wait for it to finish and try again. Once you choose to install, the background services pause during the download. Use **Show Update** to return to the progress window. When the update is ready, choose **Install and Relaunch**.

Teleport checks the daemon’s version, executable path and current status. It checks the helper through the daemon if the helper was registered. An exclusive lock on the bundle prevents a new session or probe from racing the checks. The old bundle carries a `dev.bespoke.teleport.updating` extended attribute so the services also refuse new work between the menu exiting and Sparkle replacing the bundle. The user must own the app and have write access to it and its parent folder. Sparkle won’t elevate or clear quarantine. The installer replaces the whole app, including Xray, the CLI and both services.

Before unregistering the agent and then the helper, Teleport records whether the helper was enabled in `~/Library/Application Support/dev.bespoke.teleport.update.json`. Cancellation or relaunch restores the helper if needed, then the agent. Teleport checks that the services respond and the bundled Xray is executable. Teleport leaves the login item, settings and saved portals alone. **Connect on launch** skips the recovery launch without changing your preference.

On macOS 27, a service can still be registered against the previous ad-hoc signature. Allow about 15 seconds for the menu to return. Teleport retries registration once for its own enabled jobs only if launchd reports a failed spawn (exit 78) with no process, the bundle lock is available and no tunnel cleanup is pending. A slow response alone never triggers a restart.

A failed DMG signature check rejects the update and restores services without a reboot. If Sparkle loses contact with the installer, Teleport keeps services paused and warns that quitting may finish the installation. If the menu quits and the old app is still marked for replacement, let Sparkle finish. If installation failed, restart your Mac and reopen Teleport. The marker identifies the boot session: an old copy cannot restart services while the installer might still replace it. A normal update or cancellation needs no reboot.

If Teleport can’t read the update record, it offers to start the agent without changing the helper. If macOS needs approval, enable Teleport in **System Settings → General → Login Items & Extensions** and reopen the app. **Continue Without Retrying** stops automatic repair and lets you use the available services or uninstall. It discards only the update receipt, never tunnel recovery records. If the receipt can’t be removed, check that your account can access the file and write to its parent folder, then retry.

#### Building with Sparkle

Set both variables for `just build` or `just dmg`:

- `TP_UPDATE_FEED_URL`: the public HTTPS address of the signed appcast for this architecture.
- `TP_UPDATE_PUBLIC_KEY`: the base64-encoded 32-byte Sparkle EdDSA **public** key. Keep the private key out of the app and the repository.

The feed must identify `dev.bespoke.teleport.menubar` and offer a signed, full HTTPS DMG with a higher `CFBundleVersion`. Teleport rejects unsigned feeds, delta updates and installer packages. Sparkle verifies the archive before extraction. `sh scripts/test-updates.sh` exercises the build settings and enabled Swift code without an identity, app launch or live services.

[The build](../macos/Sparkle/build.sh) checks a pinned source archive and links Sparkle statically so the ad-hoc app can retain Hardened Runtime and library validation. The [local patch](../macos/Sparkle/teleport.patch) loads the app’s strings and keeps Sparkle windows out of the main interface, limits replacement to a containing bundle, cancels privileged installs and leaves any quarantine attributes intact. `CODE_SIGN_IDENTITY` is optional. Recheck these changes with each Sparkle upgrade.

#### Publishing the signed feed

The [appcast workflow](../.github/workflows/appcast.yml) is **off by default**. Before enabling it, use a disposable Mac and a test feed. Install the quarantined download through Finder. Check that the first build discovers a signed second build, launches both installer tools, replaces the app and restores registered services. Without quitting the new app, confirm that the menu shows the live connection state and check for updates again. Test cancellation and recovery if macOS refuses to launch the replacement.

1. Reserve this repository's GitHub Pages site for the feed. Select GitHub Actions as its source. Each deployment replaces the entire site with `appcast.xml`. Tag CI embeds `https://bespoke-org.github.io/TeleportRewrite/appcast.xml`.
2. Restrict release tags to trusted maintainers. Protect both `sparkle-signing` and `github-pages` environments with approval and release-tag rules. A tag selects the workflow revision. The signing job checks out the publishing scripts from `main`.
3. Generate one EdDSA key pair with Sparkle's `generate_keys` on a trusted Mac. Back up the private key offline. Store the single-line base64 export only as the `TP_UPDATE_PRIVATE_KEY` secret in `sparkle-signing`. Before tagging, set repository variables `TP_UPDATE_PUBLIC_KEY` to the corresponding public key and `TP_ADHOC_UPDATES` to `true`. Leave `TP_UPDATE_TEAM_ID` unset. Keep the same key across releases.
4. **Before publishing each draft**, download its exact DMG on a trusted Mac. Verify `SHA256SUMS` and compare the DMG digest with the tag CI artifact. In a private directory, put just the versioned DMG and its matching `.md` notes in `archives/`. Pipe the intended private key from secure storage to `scripts/appcast.sh "$PWD/tools/bin" "$PWD/archives" "$PWD/site" "v<version>"` with the [pinned tools](../scripts/sparkle-tools.sh). Require both DMG and feed verification to pass. A wrong embedded key can strand users on that build. Do not publish if the rehearsal fails.
5. Set the repository variable `TP_APPCAST_ENABLED` to `true` last. Review the Markdown in the release draft before publishing. The workflow embeds it in the signed feed. Drafts and prereleases do not trigger deployment.

Publish a stable release as **Latest** after its tag CI succeeds. For ad-hoc builds, the public DMG must match the unexpired, unarchived artifact digest of the successful tag run. The workflow checks the checksum, nested signatures and update settings. The separate Developer ID verification path still requires a team, stapled ticket and Gatekeeper assessment. Sparkle signs the exact DMG and a one-item appcast for Apple silicon. Pages hosts only the XML. The DMG stays on GitHub Releases. CI verifies both signatures, rechecks the release, notes and DMG digest before deployment, then compares the public feed with the signed bytes.

If verification fails, inspect the failed step before retrying. A failed post-deployment check does not undo a deployment. Never move a tag or replace an update in place. Ship a higher build for corrections. Run `sh scripts/test-appcast.sh` locally to check signing, key mismatch and tampering with a disposable fixture.

### Existing installations

The app ID changed from `dev.bespoke.teleport.rewrite.menubar` to `dev.bespoke.teleport.menubar`. The old app can be named `Teleport.app` or `TeleportRewrite.app`. Check its ID with `plutil -extract CFBundleIdentifier raw /Applications/Teleport.app/Contents/Info.plist`, substituting the installed path. For the new ID, disconnect and use `just reinstall`. For the old ID, follow the steps below. Don't rename the registered bundle or replace it in Finder.

### Upgrading to IPC v17

Disconnect in the old app. Turn off **Connect on launch** first if you don't want the new app to connect as soon as it opens.

If you registered the old services from **`just run`** rather than an installed copy, quit the disconnected menu and run `macos/.build/Teleport.app/Contents/MacOS/TeleportMenuBar --unregister-services` from that checkout before rebuilding. The build preserves an old development bundle while the previous jobs are loaded. Don't use another copy to unregister them. If you only need a build for testing, use a fresh worktree and [standalone mode](ipc.md#standalone-mode).

For an **installed copy**, check that no unrelated app occupies `/Applications/Teleport.app`. From the current checkout, use a CLI matching the installed daemon for the uninstall checks. For IPC v11:

```sh
previous=$(mktemp -d)
git archive 655cce2 | tar -x -C "$previous"
TP_CLI_MANIFEST="$previous/Cargo.toml" just uninstall && just install
```

For another version, replace `655cce2` with the installed commit. For IPC v12 use `eb1fa5f`, for v10 use `0165625`, for v9 use `72e0a1c`, for v8 use `a8f3e00`, for v7 use `7f31d24`, for v6 use `39f82e2`, for v2 use `c32d8e9`, and for v1 use `4d77ead`. The override only changes the CLI used for status checks. If the app already has the **new** ID but an older protocol, use the same override with `just reinstall` instead. Discard the temporary directory after the upgrade.

The old app unregisters its services and login item. The new app keeps the daemon's existing data. On its first normal launch after the old services are removed, it copies missing preferences for favorites, custom names, app icon, menu animation, last Settings page and **Connect on launch**. Existing values in the new app take precedence. The old preferences are left intact. Re-enable **Launch at login** in **Settings → General** and [reinstall the CLI link](#command-line-tool) if you used them.

### Installing again after uninstall

`just install` reuses your settings, selected destination, imported nodes and subscriptions. Uninstall saves the signing team in the app preferences so the next install can verify the same team unless you override `CODE_SIGN_IDENTITY`. macOS may ask you to approve background activity again when the services register. The helper registers on demand.

If the installed version predates `just uninstall`, first update it from a checkout with the same app ID that supports uninstall. Never bypass a failed disconnect or recovery check.

## App icon

While Settings is open, Teleport appears in the Dock and the ⌘Tab app switcher. When Settings has focus, the app menu is named **Teleport**. Closing Settings with the red button or ⌘W returns Teleport to the menu bar and leaves the connection running.

In **Settings → General → Appearance**, choose a color and set **Icon style**. The menu bar symbol stays the same.

- **Auto** follows **System Settings → Appearance → Icon & widget style**. Default uses light artwork even in Dark Mode. Dark uses the dark artwork, or follows the Mac’s appearance if you choose Auto in System Settings. Clear and Tinted temporarily use the native icon. Teleport remembers your color and restores it when you leave those styles.
- **Light** and **Dark** keep the chosen color and appearance for all six icons, including Ice.

Ice with Auto uses the bundled icon. For the other colors, Teleport reads the undocumented `AppleIconAppearanceTheme` preference. A missing or unrecognized value uses light artwork. Teleport checks for changes while System Settings is active and catches up on launch if it was closed.

Changing a Finder icon requires write access to the app and affects everyone using that copy. Teleport remembers the color in your preferences and reapplies it to a replacement bundle on launch. Teleport skips appearance changes for custom icons set manually in Finder. To reset permanently, select Ice and Auto in Teleport. Removing the Finder icon alone looks like an update, so Teleport restores your saved color on the next launch.

Finder adds metadata to a customized bundle. Standard signature verification passes, but `codesign --verify --deep --strict` rejects that metadata. Choose Ice and Auto to remove it. The build clears any custom Finder icon from its own output before signing. Installation verifies the fresh bundle before replacing the old copy.

The build compiles [Ice](../macos/Resources/AppIcon.icon) with Xcode’s `actool` and copies the [picker previews and Finder images](../macos/Resources/Icons). To edit the artwork, change [RenderIcon.swift](../macos/Resources/RenderIcon.swift) or the Icon Composer layer settings. Regenerate and commit the PNGs from the repository root with this command.

```sh
swift macos/Resources/RenderIcon.swift "$(xcode-select -p)/../Applications/Icon Composer.app/Contents/Executables/ictool"
```

## Command line tool

The app includes a signed CLI at `Contents/MacOS/tp`. Open Teleport from `/Applications`. In **Settings → About**, click **Install** to link `/usr/local/bin/tp` to this copy of Teleport for all users. macOS may ask for administrator approval. Run `tp status` in Terminal to check the connection. If your shell doesn’t search `/usr/local/bin`, use `/usr/local/bin/tp status`.

Replacing the app at the same path updates the CLI. Click **Uninstall** before moving the app or dragging it to the Trash. This removes only the link to this copy. `just uninstall` also removes the matching link. Teleport leaves existing files and links to other tools alone.

For development, `just cli status` works without installing the link. You can also build `target/debug/tp` with `cargo build --locked -p tp-cli`.

## Startup

In **Settings → General**, **Launch at login** opens the menu bar app when you sign in. The switch reflects the macOS login item and is independent of permission to run the background services.

**Connect on launch** takes effect the next time the menu bar app starts. It attempts one VPN connection using the selected portal if the daemon is disconnected and the portal is still available. It leaves an existing session alone. Disconnecting later keeps the VPN off until you connect again or relaunch the app.

## Portals

Open **Settings → Portals** or choose **Add a Portal…** from the menu bar if you have no destinations. Click **+ Add** next to **Standalone** for a server link or **Subscriptions** for a subscription URL.

Leave the name blank to use the imported portal name or the subscription’s provider title. If the provider supplies no title, Teleport uses the subscription hostname. Custom names survive refreshes. They are local to the Mac app and leave the daemon’s node IDs, CLI names and connection selection intact.

Click **Share** beside the sliders to show a QR code. **Copy Link** puts the same link on the clipboard, even when it’s too long for a QR code. Anyone who has the link or code can use the portal or the entire remote subscription. Local subscription files have no Share button.

Share uses the original provider URL or the exact link you pasted for a standalone portal. Local names stay on this Mac. You can also paste supported Xray JSON or Clash YAML into the **Link** field under **Standalone → + Add**. These portals have settings but no Share button because they have no original link.

The VPN can use an Xray profile’s [HTTP and TLS sniffing settings](ipc.md#portal-management) to identify the requested host. Importing a profile never opens its SOCKS or HTTP ports on your Mac. Teleport controls local access and logging so a provider can’t expose a proxy to your network or turn on debug logging.

To rename a standalone portal or subscription, click its sliders, then click the name or pencil in the popover. Press Return or click the checkmark to save, or press Escape to cancel. Clear the name to restore the imported portal name, provider title or hostname. If you click outside while adding or renaming an item, reopen the same popover to resume your draft. Drafts stay in memory while the Portals tab is open.

Each subscription shows its full portal count. The menu lists a shared destination only once. Subscription details show the last update and any announcement, usage, quota and expiration the provider supplies. Hover over the expiration date for the exact local time. If the provider supplies links, click **Support** or **Account** to open that subscription’s help or account page in your browser. Click **Refresh** to fetch the latest subscription data. A local subscription file reloads when the daemon starts.

To remove a standalone portal or remote subscription, click the trash button and confirm **Delete**. Deleting a subscription removes its cached portals. Shared destinations remain available through their other sources. If the last copy of your selected portal is removed, choose another in the menu before connecting. Switch destinations or disconnect before removing an active portal or its subscription.

### Choosing a server from the menu bar

Open the destination list and hover over a subscription to browse its servers. Right-click a row or click **•••** beside the latency or server count to open its actions. These actions leave the selected server unchanged.

- **Add to Favourites** puts a shortcut at the top of the list. **Remove from Favourites** removes only the shortcut. Teleport remembers favourites on this Mac in the order you added them. If a server disappears, its shortcut stays hidden until the same server ID returns.
- **Check Latency** requests a fresh measurement. To check a whole group, open the actions for **Favourites** or a subscription and choose **Check All Latencies**. You can click or right-click **Favourites**, or focus the heading with Tab and press Space or Return. [Latency checks](ipc.md#portal-latency) contact each server directly, even when the VPN is connected.
- **Copy Address** copies the server host and port. Groups with multiple endpoints have no single address to copy.
- **Refresh Subscription** retrieves the latest list from a remote subscription.

## Provider TCP routing

In **Settings → Routing**, choose a source from **Provider Rules** below the **Rules** table. Teleport saves the selection immediately for every portal, including standalone proxies and portals from another subscription. If a subscription supplies several sets, each appears once with the name of its first portal. Refresh older Xray subscriptions in **Portals** if no rules appear. Older per-subscription approvals do not enable global routing.

By default, the **Rules** table shows your own rules first, followed by the selected provider’s rules in their original order. The **Source** column identifies each row as **Local** or **Provider**. Provider rows are read-only. Switching providers replaces just those rows. Choosing **Off** leaves your local rules in place.

Click **Target**, **Route** or **Source** to sort the table. Click the same heading again to reverse the order. Sorting doesn't change which rule wins. Sorting by **Source** with **Local** first restores the original order.

**Target** shows internationalized domain names in Unicode. Hover over the name to see its Punycode spelling. This only changes how the domain is displayed. `*.example.com` means both `example.com` and its subdomains. The prefixes `geosite:` and `geoip:` identify database groups. Provider rules can also use `keyword:` for a name containing a string or `protocol:` for a protocol match.

Click **Add Rule** in the empty table or **+** below it. Choose a **Match** type, enter the **Target**, then select **Selected Proxy**, **Direct** or **Block**. Click **Add** to save. Drag across rows or Shift-click to select a range. Command-click to add or remove individual rows from the selection. Click **−** to remove all selected local rules at once. Provider rules stay in place. To change a rule, remove it and add the replacement. Existing domain rules keep their scope and route after an upgrade.

- **Exact Domain** matches just the name. **With Subdomains** also matches its descendants.
- **IP Address** matches one IPv4 or IPv6 address. **CIDR** matches a network. Enter its first address and prefix, for example `192.0.2.0/24` or `2001:db8::/32`.
- **GeoSite** matches a list of domain names. **GeoIP** matches a group of IP ranges. Enter the group name in **Target** without the `geosite:` or `geoip:` prefix. Teleport checks it against the installed data when you click **Add**. For example, `category-ru` is a GeoSite list and `ru` is a GeoIP group. Selecting one doesn’t add the other.

When you change a rule or switch providers, new TCP connections use the changes immediately. You don't need to restart the VPN or local proxy. A browser can reuse an open connection and keep its old route. If **Active rules unconfirmed** appears beside **Rules**, the table shows what Teleport saved. Reconnect to apply those rules rather than repeating the edit.

After Teleport's DNS handling, the first match wins: exact local name, most specific domain suffix, individual IP address, most specific CIDR range, GeoSite, GeoIP, then provider rules in their original order. If several local GeoSite groups match, the first one added wins. The same applies to GeoIP. Unmatched TCP uses the selected proxy or group. Direct exposes your IP address. When the [kill switch](#kill-switch) protects a VPN connection, Direct matches use the tunnel instead. Proxy mode has no kill switch.

The destination portal controls DNS and whether Xray can read HTTP or TLS names. Selecting another provider's rules doesn't change those settings. When sniffing is enabled, Teleport sets `routeOnly: true` even before you add a rule. Xray can match a detected name but still connects to the original destination. This keeps the IP available for rules you add later, at the cost of ignoring any profile request to replace the destination with the detected name. A proxy client that supplies only a hostname provides no IP to match. Teleport doesn't look one up for routing.

The app includes `geosite.dat` and `geoip.dat` from its Xray release. Available groups can change with app updates. Standalone users should place the matching files next to Xray or set `XRAY_LOCATION_ASSET` and restart the daemon after replacing them. If a group is missing, Teleport rejects the selection without changing your previous rules. If an update removes a group used by a saved rule, Teleport stops the connection rather than silently skipping the rule. Remove the affected local rule or change the provider selection before reconnecting.

A refresh keeps the selected set if its ordered rules and sniffing settings still match. Otherwise, provider rules turn off until you select a set again. Removing the subscription also turns provider rules off. Neither action removes local rules. [Unsupported sets](ipc.md#provider-tcp-routing) are not offered.

With any local or provider rules active, VPN mode blocks UDP port 443 for all destinations, including those outside the rules. Browsers can then retry HTTP/3 requests over TCP, where domain rules apply. Apps that require UDP/443 may stop working. Turning off provider rules and removing all local rules lifts the block for new flows. Local proxy mode is unaffected.

TCP rules don't otherwise control UDP. When an app reuses a UDP socket, Xray can [reuse the first route](https://github.com/bespoke-org/TeleportRewrite/issues/99) across edits and destination ports. Traffic to port 443 can then get through, traffic to another port can be dropped, or a DNS query can [bypass profile DoH](#profile-dns). Don't rely on this block for UDP isolation.

### Route Check

In **Settings → Routing → Route Check**, type a domain such as `example.com`, without a URL or wildcard. Hover over the result or warning for details. Teleport predicts the route for a new HTTPS connection over TCP/443. It uses the current mode and active rules when connected, or saved VPN rules when disconnected. It doesn't look up the domain, contact the site or inspect browser traffic.

In VPN mode the check assumes a visible TLS name unless the active portal disables TLS sniffing. In that case only IP rules and the default route can apply. **Depends on IP** means the destination address could change the result. In local proxy mode the check assumes the app supplied a hostname alone. A client that sends an IP instead can get a different route.

For a single connected portal, Xray can report the route but not the exact rule. Teleport checks automatic groups locally so it won't advance the group's server selection. The local checker also handles disconnected checks. It can show **Unknown** when it can't resolve a GeoSite match. See [how Route Check works](domain-check.md) for examples and limitations.

## Service ownership

Before registering either service, the app checks for the previous LaunchAgent and helper, including when launched with `just run`. If either old job is still registered, [uninstall the previous app](#upgrading-to-ipc-v17) first. Use [standalone mode](ipc.md#standalone-mode) to test without registering services.

The app registers the [LaunchAgent](../macos/Resources/dev.bespoke.teleport.daemon.plist) using SMAppService. The agent runs as the logged-in user and uses `Contents/MacOS/xray` inside the app for both connections and latency checks. A standalone daemon still accepts `--xray` or `TP_XRAY_BIN` and otherwise looks up `xray` on PATH.

On first Connect, the app registers the [LaunchDaemon](../macos/Resources/dev.bespoke.teleport.helper.plist). If startup recovery needs the helper before the daemon is available, click **Set Up Connection…** in the Teleport menu. Click the permission message to open **System Settings → General → Login Items & Extensions**. Enable Teleport under **Background App Activity**. The app checks for approval while permission is pending. The helper runs as root and restricts its socket to root and the admin group.

If the daemon becomes unavailable, **Check Again** in the Teleport menu reopens the status connection. **Reset Connection** re-registers the user agent and can interrupt a running tunnel. Quitting the menu leaves the agent and any active connection running.

## Kill switch

The kill switch is off by default. Disconnect before changing **Settings → General → Connection → Kill Switch**. The preference applies to the next VPN session, including connections started from the CLI. Merely enabling it leaves ordinary internet access available. Quitting the menu leaves the session running.

A crossed-out portal in the menu bar means the kill switch needs attention. **Internet blocked** means Teleport is blocking direct traffic during a switch, outage or failed startup after protection was armed. Network recovery still runs automatically. After a failure choose **Retry Connection** or run `tp connect`. **Kill switch unconfirmed** means Teleport cannot verify enforcement. Do not rely on protection in this state.

Choose **Allow Direct Traffic** or run `tp disconnect` to stop recovery and release the block. Deliberately disconnecting a working VPN also releases it. The preference stays on for the next connection. To sign in to guest Wi-Fi, allow direct traffic, sign in, then reconnect. All apps can use the regular network during this time. Release waits for the helper to finish restoring routes and DNS. If cleanup keeps failing, restarting the Mac clears this session’s filter. The kill switch does not provide boot-time protection.

### Enforcement and limitations

The root helper uses its own PF anchor under the default macOS wildcard and holds one enable reference. It rejects pre-existing PF states because established flows can bypass new filter rules. It never resets the global state table. Custom firewalls and other VPNs may prevent setup. [Apple considers PF an implementation detail](https://developer.apple.com/documentation/technotes/tn3165-packet-filter-is-not-api). External changes to PF can invalidate protection between checks. Reserve the `com.apple/000.Teleport` anchor for Teleport. During cleanup the helper treats rules with Teleport’s expected shape and labels in that anchor as its own. Live testing so far covers macOS 27.3 with the built-in firewall and a separate PF rule. Compatibility with third-party firewalls remains unverified.

The helper permits loopback, DHCP, IPv6 neighbor discovery, the current tunnel and the portal addresses, ports and transports needed by Xray. PF matches these endpoints system-wide. Other apps can reach the same endpoint, including a shared host on port 443. Local network access and unrelated direct latency checks can fail. A peer on port 53 is unsupported.

The initial portal hostname lookup precedes protection. A protected switch resolves the next portal through the old VPN before teardown. Recovery reuses pinned addresses from the private `kill-switch.json` record. When no known address works, retry with a known address or explicitly release protection before resolving again. The helper keeps its owner and PF token in `/var/run/teleport-kill-switch`. It checks the full rule list when arming, after route commit and after teardown. It removes peer and tunnel exceptions during teardown and checks ownership before release. Never delete recovery records to bypass an installation check.

### Live verification checklist

On an authorized test Mac, use synthetic portals and controlled IPv4, IPv6 and DNS destinations. Establish direct controls before and after each run. Capture the physical interface separately from tunnel traffic. Exercise both existing and new flows while switching portals, losing Wi-Fi, waking from sleep, terminating Xray and restarting the helper. Force a failed reconnect and a successful retry. Check the warning after reopening the menu and verify that only the documented exceptions reach the physical interface. Confirm that intentional disconnect restores both automatic and manual DNS, that unrelated PF rules and enable references survive, and that the preference remains enabled.

## Guest Wi-Fi

When the network drops or macOS checks the new Wi-Fi for a login page, Teleport stops the old tunnel and restores the network service’s previous DNS settings. With automatic DNS, this lets macOS use the guest network’s resolver. Teleport preserves any manually configured DNS servers, which some guest networks may block.

With the kill switch off, sign in through macOS while Teleport shows **Waiting for network**. Apps can use the network directly during this time. Teleport watches the primary interface’s `CaptiveNetwork` status in SystemConfiguration. When sign-in finishes, it can reconnect even if the IP address and router stay the same. If macOS provides no recognized sign-in status, the usual [network recovery](ipc.md#tunnel-recovery) rules apply. Disconnect to cancel recovery.

With the [kill switch](#kill-switch) active, Teleport keeps direct traffic blocked. Choose **Allow Direct Traffic**, sign in and reconnect.

## Tunnel setup and recovery

1. The helper locks the system tunnel directory (`/Library/Application Support/Teleport`) and claims `/var/run/teleport-helper.sock` before recovering network settings. The helper won't replace a live listener. Only the user daemon accepts `--state-dir`. Changing the helper socket cannot isolate system routes or the kill switch. After recovery it starts serving requests and posts a [Darwin notification](../crates/tp-helperproto/src/ready.rs). When opening a new tunnel the daemon can wait up to ten seconds for this signal. It repeats only the socket open. The helper still [verifies the peer](../crates/tp-helperd/src/trust.rs) using its audit token and the embedded signing requirement.
2. Before accepting a tunnel connection or switch, the daemon checks that each proxy has one dial destination. This includes switches during network recovery. It rejects chained proxies, conflicting addresses, separate downloads on active XHTTP transports, XDrive storage endpoints and UDP masks that contact additional servers (XDNS and Realm). Hostname endpoints with TXT or SRV overrides and TLS connections that fetch ECH settings from a URL can trigger DNS lookups before the proxy is ready. Teleport rejects these profiles. Static ECH data is supported, and the ECH check skips inactive TLS settings. For literal IP addresses, the temporary tunnel configuration omits the unused TXT/SRV override. Saving a destination while disconnected checks that it exists. DNS checks run when connecting or switching.
3. At startup the daemon checks the latest profile again and resolves each server hostname once before changing routes or DNS. Names that differ only in ASCII case share a lookup. Xray uses the resolved addresses for the session and retains the original hostname for TLS and REALITY. The daemon checks the [helper protocol](../crates/tp-helperproto/src/lib.rs) with Status and discovers the physical uplink. TunUp checks that the interface and both default routers still match discovery before creating the tunnel. TakeTunFd transfers the descriptor with SCM_RIGHTS. Closing the socket discards an unclaimed session.
4. [tp-xray](../crates/tp-xray/src/process.rs) makes the descriptor inheritable by Xray. Xray validates the TUN configuration during startup. Only after readiness does the daemon request CommitRoutes. The helper checks for more-specific unscoped routes into `2000::/3`, allowing local traffic and directly connected LANs. A conflict stops setup before any route or DNS changes. Otherwise the helper routes both IPv4 and IPv6 through utun using two /1 routes per family. IPv4 host routes and an interface-scoped IPv6 default keep Xray connected to the portal. The helper also requests a scoped IPv4 default for probes. It records the routes it adds and the previous DNS settings for teardown.
5. The helper installs a tunnel host route for the resolver so a more specific subnet cannot divert DNS. An existing conflicting host route stops setup. On IPv6-only uplinks, macOS ignores IPv4 resolvers even when the tunnel can reach them, so Teleport gives macOS `2606:4700:4700::1111`. Without profile DNS, Xray still sends queries through the portal to `1.1.1.1` so portals with IPv4-only egress can resolve names. With an IPv4 gateway, the helper sets the service’s DNS server to `1.1.1.1`, or `1.0.0.1` if an endpoint needs a physical route to `1.1.1.1`. When the current IPv4 gateway is known, Teleport rejects a switch to a group containing both literal addresses before stopping the old VPN. Conflicts that depend on hostname resolution or a changed uplink are checked during startup.
6. [Xray](../crates/tp-xrayconf/src/lib.rs) intercepts TCP and UDP queries from the tunnel to port 53 of the chosen resolver. Apps asking for an active proxy’s hostname receive its pinned startup addresses. Teleport refreshes those addresses on reconnect unless the kill switch requires pinned addresses. [Profiles with DNS over HTTPS](#profile-dns) send the remaining queries to the daemon. With default DNS, Xray caches address lookups and sends them upstream over TCP. Other record types keep the app’s transport unless a proxy uses HTTP CONNECT or SOCKS, in which case Xray uses TCP. Both paths use the selected server or group. Apps using their own encrypted DNS choose their own resolver.
7. During disconnect the daemon stops Xray and asks the helper to undo that session's changes. It stays in Disconnecting until cleanup succeeds. If interrupted, the daemon finishes cleanup on its next launch before accepting requests. See [session cleanup](../crates/tp-daemon/src/session/cleanup.rs) and [rollback](../crates/tp-macosnet/src/imp/mod.rs).

On disconnect or crash recovery, the helper restores the saved DNS settings only if the service still has the full resolver list Teleport installed. If the read fails, cleanup stays pending. The helper cannot detect an identical replacement or protect an edit made between the read and write. See the [temporary DNS investigation](dns-trial.md).

At the default Info level, Teleport keeps its own status messages and limits tunnel Xray logs to warnings and errors. This keeps routine DNS queries and answers out of log history. Debug enables detailed Xray output and access logs, which can include domain names and IP addresses.

The daemon gives Xray five seconds to exit after SIGTERM and another three after SIGKILL. If it cannot confirm exit, it attempts network rollback and exits with an error. It keeps the session record if the helper cannot confirm cleanup.

## Profile DNS

Teleport accepts one or two ordered HTTPS resolvers and the `UseIP` query strategy in Xray JSON. This strategy allows both IPv4 and IPv6 answers. A server can be a URL or an object containing only `address`. Omit `queryStrategy` to use `UseIP`. Unsupported DNS policies follow the same import rules as other unsupported profiles. Refresh subscriptions imported with earlier builds to pick up their DNS settings. Repeated DNS fields invalidate a profile. Duplicate manual imports keep the existing record. If its DNS settings differ from the incoming profile, Teleport rejects the entire import. Remove the saved copy first to replace it. Resolver hostnames must be valid TLS server names, with at most 63 bytes per label. Each normalized resolver URL can use up to 8192 bytes. For a profile that expands into multiple portals, all copies of the URLs together can use up to 5 MiB.

If two sources give the same portal ID different DNS settings, Teleport refuses to connect, including on restart. This includes a profile with DoH and one without. Refresh or remove the conflicting source to use that portal.

```json
{
  "dns": {
    "servers": ["https://one.test/dns-query", "https://two.test/dns-query"],
    "queryStrategy": "UseIP"
  }
}
```

The [daemon](../crates/tp-daemon/src/session/doh.rs) starts a DNS forwarder for the active profile in proxy and tunnel modes. Proxy mode leaves system DNS alone. Xray uses the forwarder for internal lookups. Route Check does not query it. In tunnel mode the same forwarder also handles system queries, including TXT and HTTPS records. The address shown in Wi-Fi settings is the destination Xray intercepts. The profile chooses the upstream resolvers.

Xray 26.11.9 chooses a tunnel UDP route on the first packet from a source address and port. If an app reuses that port for DNS while an ordinary UDP flow is active, the query can go through the portal to the original DNS destination, bypassing profile DoH. This limitation does not affect TCP DNS or fresh UDP flows.

Both proxy and tunnel modes pin the endpoints of proxies that use profile DNS. During import and refresh, Teleport checks every group member, including the fallback, against the [tunnel endpoint requirements](#tunnel-setup-and-recovery). If no usable profiles remain, refresh keeps the previous subscription.

For profiles with DoH, omit outbound `targetStrategy` or set it to `AsIs` on every proxy, including group fallbacks. This applies even when all resolver URLs use IP addresses. Teleport rejects other strategies during import, refresh, switching and startup. The DNS setting `queryStrategy: UseIP` still allows both IPv4 and IPv6 answers.

With `AsIs`, Xray passes SOCKS destination hostnames to the portal. A local lookup could depend on the very resolver it needs to reach, and Xray can skip that lookup on a reused SOCKS UDP association. If a SOCKS portal supplies a hostname for its own UDP relay, Xray resolves that hostname through profile DNS.

Xray opens a loopback TCP connection per internal lookup. It relays tunnel questions over two loopback UDP ports, one for each original transport, so idle flows do not occupy TCP connection slots. For UDP clients, including those asking for a pinned portal address, the daemon respects the advertised EDNS buffer size, with a default and minimum of 512 bytes. If an answer exceeds that limit, it sets the truncation flag so the client can retry over TCP. The relay supports messages up to Xray’s 8192-byte limit.

Each resolver has a private Unix socket to an Xray inbound that can only reach that resolver through the selected portal or group. Before committing tunnel routes or reporting a connection, the daemon waits for Xray to create all the private sockets. If a DNS listener stops during startup or route installation, the daemon cancels the connection and rolls back any network changes. It verifies the HTTPS certificate against the URL host when making a request. Xray needs only the destination host and port. Bootstrapping the portal itself still uses the endpoint lookup and pinning described above.

The forwarder tries the next configured resolver on timeout, transport failure, HTTP error, invalid response or SERVFAIL. For A and AAAA queries, address records in the answer must match the requested type, class and name after following CNAMEs. It accepts NXDOMAIN and empty successful answers. If both attempts fail, it returns SERVFAIL. Teleport disables Xray’s internal DNS cache for these profiles so a temporary failure does not block the next lookup for five minutes. Applications and macOS can still cache answers. The forwarder never follows redirects or adds the system resolver to the list. Switching portals or disconnecting stops the old forwarder and removes its sockets.

## Local files

The user daemon owns `$XDG_DATA_HOME/teleport` or `~/.local/share/teleport`. A standalone instance can override this with `--state-dir`. Only one daemon may own a state directory.

- `settings.json`, `subscriptions.json`, `imported-nodes.json` and optional `subscription.txt` contain settings or provider data. Standalone imports and cached subscriptions retain original portal links when available.
- `xray.json` records the configuration at connection startup. Live rule changes do not rewrite it. Use `tp routing get` to see the saved rules and any warning about the active rules. Probe configurations go over stdin.
- `tun-session.json` identifies a session whose teardown must be confirmed. The helper keeps the system rollback snapshot in `/Library/Application Support/Teleport/helper-session.json`.

Teleport creates new state directories with mode `0700` and replaces each JSON file atomically using a new `0600` temporary file. The data remains unencrypted. Startup leaves existing permissions unchanged. Keep your state directory and any local subscription files private.

Treat provider data and generated configurations as sensitive. Do not delete session records to resolve an outstanding disconnect.
