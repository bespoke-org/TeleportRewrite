#!/bin/sh
# Check the final download before giving Sparkle access to the signing key.
set -eu
dmg=$1
team=${TP_UPDATE_TEAM_ID:?}
test "${#team}" -eq 10
case "$team" in *[!A-Z0-9]*) exit 1 ;; esac
requirement="anchor apple generic and certificate leaf[subject.OU] = \"$team\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
codesign --verify --strict -R="$requirement" "$dmg"
xcrun stapler validate "$dmg"

volume=$(mktemp -d)
diskutil image attach --readOnly --nobrowse --mountPoint "$volume" "$dmg"
trap 'diskutil eject "$volume" && rmdir "$volume"' EXIT
app=$volume/Teleport.app
test ! -L "$app"
codesign --verify --deep --strict -R="$requirement" "$app"
spctl --assess --type execute "$app"
test "$(lipo -archs "$app/Contents/MacOS/TeleportMenuBar")" = arm64
codesign --verify --strict -R="$requirement" "$app/Contents/Frameworks/Sparkle.framework"
check() {
    test "$(plutil -extract "$1" raw "$app/Contents/Info.plist")" = "$2" || {
        echo "Unexpected $1 in Teleport.app" >&2
        exit 1
    }
}
check CFBundleIdentifier dev.bespoke.teleport.menubar
check CFBundleShortVersionString "${GITHUB_REF_NAME#v}"
check CFBundleVersion "$(git rev-list --count "$GITHUB_SHA")"
check TeleportCommit "$(git rev-parse --short=8 "$GITHUB_SHA")"
check TeleportBuildChannel release
check SUFeedURL "${TP_UPDATE_FEED_URL:?}"
check SUPublicEDKey "${TP_UPDATE_PUBLIC_KEY:?}"
check SURequireSignedFeed true
check SURequireFeedBundleIdentifier true
check SUVerifyUpdateBeforeExtraction true
check SUSignedFeedFailureExpirationInterval 0
check SUAllowsPackageUpdates false
check SUAllowsAutomaticUpdates false
check SUEnableAutomaticChecks false
