#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
plist=$work/Info.plist
export TP_UPDATE_FEED_URL=https://example.invalid/arm64/appcast.xml
export TP_UPDATE_PUBLIC_KEY=$(openssl rand -base64 32)
cp macos/Resources/Info.plist "$plist"
if TP_UPDATE_FEED_URL=http://example.invalid/appcast.xml ./scripts/configure-updates.sh "$plist"; then exit 1; fi
if TP_UPDATE_PUBLIC_KEY=invalid ./scripts/configure-updates.sh "$plist"; then exit 1; fi
if CODE_SIGN_IDENTITY=- ./macos/build.sh; then exit 1; fi
./scripts/configure-updates.sh "$plist"
for key in SUVerifyUpdateBeforeExtraction SURequireSignedFeed SURequireFeedBundleIdentifier; do
    test "$(plutil -extract "$key" raw "$plist")" = true
done
test "$(plutil -extract SUSignedFeedFailureExpirationInterval raw "$plist")" = 0
for key in SUAllowsPackageUpdates SUAllowsKeyRotationBeforeExtraction SUEnableAutomaticChecks SUAllowsAutomaticUpdates; do
    test "$(plutil -extract "$key" raw "$plist")" = false
done
# Compile and exercise the opt-in code without signing or launching the app.
TP_ENABLE_SPARKLE=1 swift test --package-path macos -Xswiftc -warnings-as-errors --filter 'AppUpdatesTests|UpdateTransactionTests|InstalledServicesTests|preparingAnUpdate'
