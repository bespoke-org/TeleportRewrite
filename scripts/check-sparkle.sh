#!/bin/sh
# Same invariants after building, archiving and fetching the public disk image.
set -eu
app=$1
mac=$app/Contents/MacOS
resources=$app/Contents/Resources
plist=$app/Contents/Info.plist
codesign --verify --deep --strict "$app"
test ! -e "$app/Contents/Frameworks/Sparkle.framework"
for target in "$mac/TeleportMenuBar" "$mac/Autoupdate" "$mac/Updater.app/Contents/MacOS/Updater"; do
    test -x "$target"
    test ! -L "$target"
    signature=$(codesign -dv "$target" 2>&1)
    printf '%s\n' "$signature" | grep -E '^CodeDirectory .*flags=.*[(,]runtime[,)]' >/dev/null
    entitlements=$(codesign -d --entitlements - "$target")
    case $entitlements in *disable-library-validation*|*get-task-allow*) exit 1 ;; esac
    libraries=$(otool -L "$target")
    case $libraries in *Sparkle.framework*) exit 1 ;; esac
done
nm "$mac/TeleportMenuBar" | grep -E ' [DS] _OBJC_CLASS_\$_SPUUpdater$' >/dev/null
test "$(plutil -extract CFBundleDevelopmentRegion raw "$plist")" = en
for nib in "$resources/"*.nib; do test ! -e "$nib"; done
for file in Sparkle-LICENSE Sparkle/SUUpdateAlert.nib Sparkle/SUUpdatePermissionPrompt.nib Base.lproj/Sparkle.strings ReleaseNotesColorStyle.css; do
    test -s "$resources/$file"
done
for key in SUVerifyUpdateBeforeExtraction SURequireSignedFeed SURequireFeedBundleIdentifier; do
    test "$(plutil -extract "$key" raw "$plist")" = true
done
test "$(plutil -extract SUSignedFeedFailureExpirationInterval raw "$plist")" = 0
for key in SUAllowsPackageUpdates SUEnableAutomaticChecks SUAllowsAutomaticUpdates; do
    test "$(plutil -extract "$key" raw "$plist")" = false
done
