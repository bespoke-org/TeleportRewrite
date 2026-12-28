#!/bin/sh
# Check the final download before giving Sparkle access to the signing key.
set -eu
dmg=$1
team=${TP_UPDATE_TEAM_ID:-}
if [ "${TP_ADHOC_UPDATES:-}" = true ]; then
    test -z "$team"
    # CI uploads the raw DMG. Authenticate it before mounting, independently of SHA256SUMS.
    hash=$(shasum -a 256 "$dmg")
    jq -e --arg name "${dmg##*/}" --arg digest "sha256:${hash%% *}" '
        .total_count == (.artifacts | length) and
        ([.artifacts[] | select(.name == $name)] |
            length == 1 and .[0].expired == false and .[0].digest == $digest)
    ' "${RUNNER_TEMP:?}/ci-artifacts.json" >/dev/null || {
        echo 'DMG does not match the release tag CI artifact.' >&2
        exit 1
    }
else
    test "${#team}" -eq 10
    case "$team" in *[!A-Z0-9]*) exit 1 ;; esac
    requirement="anchor apple generic and certificate leaf[subject.OU] = \"$team\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
    codesign --verify --strict -R="$requirement" "$dmg"
    xcrun stapler validate "$dmg"
fi

volume=$(mktemp -d)
diskutil image attach --readOnly --nobrowse --mountPoint "$volume" "$dmg"
trap 'diskutil eject "$volume" && rmdir "$volume"' EXIT
app=$volume/Teleport.app
test ! -L "$app"
scripts/check-sparkle.sh "$app"
for target in "$app" "$app/Contents/MacOS/Autoupdate" "$app/Contents/MacOS/Updater.app"; do
    if [ -n "$team" ]; then
        codesign --verify --deep --strict -R="$requirement" "$target"
    else
        signature=$(codesign -dv "$target" 2>&1)
        printf '%s\n' "$signature" | grep -Fx 'Signature=adhoc'
    fi
done
if [ -n "$team" ]; then spctl --assess --type execute "$app"; fi
test "$(lipo -archs "$app/Contents/MacOS/TeleportMenuBar")" = arm64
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
