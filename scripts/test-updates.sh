#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
bash scripts/test-reinstall.sh
work=$(mktemp -d /private/tmp/teleport-updates.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
plist=$work/Info.plist
export TP_UPDATE_FEED_URL=https://example.invalid/arm64/appcast.xml
TP_UPDATE_PUBLIC_KEY=$(openssl rand -base64 32)
export TP_UPDATE_PUBLIC_KEY
cp macos/Resources/Info.plist "$plist"
if TP_UPDATE_FEED_URL=http://example.invalid/appcast.xml ./scripts/configure-updates.sh "$plist"; then exit 1; fi
if TP_UPDATE_PUBLIC_KEY=invalid ./scripts/configure-updates.sh "$plist"; then exit 1; fi
if TP_UPDATE_FEED_URL='' ./macos/build.sh; then exit 1; fi
if TP_UPDATE_PUBLIC_KEY='' ./macos/build.sh; then exit 1; fi
./scripts/configure-updates.sh "$plist"
for key in SUVerifyUpdateBeforeExtraction SURequireSignedFeed SURequireFeedBundleIdentifier; do
    test "$(plutil -extract "$key" raw "$plist")" = true
done
test "$(plutil -extract SUSignedFeedFailureExpirationInterval raw "$plist")" = 0
for key in SUAllowsPackageUpdates SUEnableAutomaticChecks SUAllowsAutomaticUpdates; do
    test "$(plutil -extract "$key" raw "$plist")" = false
done

# Simulate a second login with no receipt of its own, before and after the menu exits.
app=$work/Teleport.app
new=$work/new.app
receipt=$work/receipt
mkdir "$app" "$new"
touch "$app/old" "$new/new"
swiftc -warnings-as-errors macos/Resources/InstalledApp.swift -o "$work/swap"
original=$("$work/swap" "$app" "$receipt")
reject_swap() {
    if "$work/swap" "$app" "$receipt" "$original" "$new"; then exit 1; fi
    test -f "$app/old"
    test -f "$new/new"
}
lockf -kn -t 0 "$app" sh -c 'if "$@"; then exit 1; fi' sh "$work/swap" "$app" "$receipt" "$original" "$new"
xattr -w dev.bespoke.teleport.updating "$(uuidgen)" "$app"
if "$work/swap" "$app" "$receipt"; then exit 1; fi
reject_swap
xattr -d dev.bespoke.teleport.updating "$app"
touch "$receipt"
reject_swap
rm "$receipt"
"$work/swap" "$app" "$receipt" "$original" "$new"
test -f "$app/new"
test -f "$new/old"
# Do not swap an already replaced copy back with an obsolete snapshot.
if "$work/swap" "$app" "$receipt" "$original" "$new"; then exit 1; fi

# Compile and exercise the opt-in code without signing or launching the app.
macos/Sparkle/build.sh "$work/sparkle"
export TP_SPARKLE_DIR="$work/sparkle/products"
swift test --package-path macos -Xswiftc -warnings-as-errors --filter 'AppUpdatesTests|UpdateTransactionTests|InstalledServicesTests'
