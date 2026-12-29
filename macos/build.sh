#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

[ "$#" -eq 0 ] || { echo "Usage: $0" >&2; exit 2; }

. ./scripts/version.sh
cd macos
bundle="$PWD/.build/Teleport.app"
contents="$bundle/Contents"
identity=${CODE_SIGN_IDENTITY:--}

# A previous just run may have registered services from this exact path.
# Keep the signed owner intact so it can still unregister its jobs.
if [ -f "$contents/Info.plist" ] &&
    [ "$(plutil -extract CFBundleIdentifier raw "$contents/Info.plist")" = dev.bespoke.teleport.rewrite.menubar ]; then
    for job in "gui/$(id -u)/dev.bespoke.teleport.daemon" system/dev.bespoke.teleport.helper; do
        status=0
        launchctl print "$job" >/dev/null 2>&1 || status=$?
        if [ "$status" -ne 113 ]; then
            echo "Keeping the previous development bundle until its services are removed. See docs/macos.md." >&2
            exit 1
        fi
    done
fi

unset TP_SPARKLE_DIR
signing_team=
sign() {
    target=$1
    shift
    codesign --force --options runtime --sign "$identity" "$@" "$target"
    if [ -n "${TP_SPARKLE_DIR:-}" ] && [ "$identity" != - ]; then
        team=$(codesign -dv "$target" 2>&1 | sed -nE 's/^TeamIdentifier=([[:alnum:]]+)$/\1/p')
        if [ -z "$team" ] || [ "$team" != "${signing_team:-$team}" ]; then
            echo "Missing or mismatched signing team for $target." >&2
            exit 1
        fi
        signing_team=$team
    fi
}

# Replace the executable's inode so a running process can finish normally.
sign_staged() {
    sign "$1.new" --identifier "$2"
    mv -f "$1.new" "$1"
}

install_signed() {
    install -m 755 "$1" "$2.new"
    sign_staged "$2" "$3"
}

mkdir -p .build
stage=$(mktemp -d /private/tmp/teleport-build.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
# An Info.plist above DerivedData makes Xcode fail to write its build database.
plist="$stage/Teleport.plist"
cp Resources/Info.plist "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$build_number" "$plist"
plutil -insert TeleportBuildChannel -string "$channel" "$plist"
plutil -insert TeleportCommit -string "$commit" "$plist"
if [ -n "${TP_UPDATE_FEED_URL:-}${TP_UPDATE_PUBLIC_KEY:-}" ]; then
    ../scripts/configure-updates.sh "$plist"
    ./Sparkle/build.sh "$stage/sparkle"
    export TP_SPARKLE_DIR="$stage/sparkle/products"
    framework="$TP_SPARKLE_DIR/Sparkle.framework/Versions/Current"
    sign "$framework/Autoupdate"
    sign "$framework/Updater.app"
fi

swift build -c release --product TeleportMenuBar
swift_bin=$(swift build -c release --show-bin-path)

cargo build --release --locked -p tp-daemon -p tp-cli
rust_target=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract target_directory raw -o - -- -)

arch=$(lipo -archs "$rust_target/release/tp-daemon")
archive=$(./fetch-xray.sh "$arch")

mkdir -p "$contents/Resources" "$contents/MacOS" \
    "$contents/Library/LaunchAgents" "$contents/Library/LaunchDaemons"
mv -f "$plist" "$contents/Info.plist"
plist="$contents/Info.plist"
# A manual build may reuse the output of an updater build or the old dynamic build.
rm -rf "$contents/Frameworks/Sparkle.framework" "$contents/MacOS/Updater.app" "$contents/Resources/Sparkle"
rm -f "$contents/MacOS/Autoupdate" "$contents/Resources/Sparkle-LICENSE" \
    "$contents/Resources/"*.lproj/Sparkle.strings "$contents/Resources/ReleaseNotesColorStyle.css" \
    "$contents/Resources/SUUpdateAlert.nib" "$contents/Resources/SUUpdatePermissionPrompt.nib"
for localization in "$contents/Resources/"*.lproj; do
    if [ -d "$localization" ]; then rmdir "$localization" 2>/dev/null || :; fi
done
if [ -n "${TP_SPARKLE_DIR:-}" ]; then
    # Sparkle's classes now live in Bundle.main. Keep its tools and UI there too.
    mv "$framework/Autoupdate" "$framework/Updater.app" "$contents/MacOS/"
    cp "$stage/sparkle/source/LICENSE" "$contents/Resources/Sparkle-LICENSE"
    # NSApplicationMain can pick a top-level nib as the SwiftUI app's main interface.
    mkdir "$contents/Resources/Sparkle"
    cp "$framework/Resources/"*.nib "$contents/Resources/Sparkle/"
    cp -R "$framework/Resources/"*.lproj \
        "$framework/Resources/ReleaseNotesColorStyle.css" "$contents/Resources/"
fi
rm -rf "$stage"
trap - EXIT

xray="$contents/MacOS/xray"
trap 'rm "$xray.new"' EXIT
unzip -p "$archive" xray > "$xray.new"
lipo -verify_arch "$arch" "$xray.new" || {
    echo "The Xray executable in $archive does not support $arch." >&2
    exit 1
}
chmod 755 "$xray.new"
sign_staged "$xray" dev.bespoke.teleport.xray
trap - EXIT
for data in geosite.dat geoip.dat; do
    unzip -p "$archive" "$data" > "$contents/Resources/$data"
done
unzip -p "$archive" LICENSE > "$contents/Resources/Xray-LICENSE"

cp Resources/dev.bespoke.teleport.daemon.plist "$contents/Library/LaunchAgents/"
cp Resources/dev.bespoke.teleport.helper.plist "$contents/Library/LaunchDaemons/"
cp ../LICENSE ../THIRD-PARTY.md "$contents/Resources/"
cargo metadata --locked --format-version 1 --filter-platform "$(rustc --print host-tuple)" |
    swift Resources/RustNotices.swift > "$contents/Resources/Rust-Notices.txt"
xray_version=$(plutil -extract version raw xray-release.json)
printf '\n[Xray-core %s source](https://github.com/XTLS/Xray-core/tree/%s)\n' \
    "$xray_version" "$xray_version" >> "$contents/Resources/THIRD-PARTY.md"
cp -R Resources/Icons "$contents/Resources/"
cp Resources/AppIcon.icon/Assets/Portal.png Resources/Onboarding/Turn.png "$contents/Resources/"

# A local run can leave a Finder icon on the build output. Clear it before signing.
if [ -f "$bundle/$(printf 'Icon\r')" ]; then
    swift -e 'import AppKit; _ = NSWorkspace.shared.setIcon(nil, forFile: CommandLine.arguments[1], options: [])' "$bundle"
fi

min_macos=$(plutil -extract LSMinimumSystemVersion raw "$plist")
xcrun actool "$PWD/Resources/AppIcon.icon" --compile "$contents/Resources" \
    --platform macosx --minimum-deployment-target "$min_macos" --app-icon AppIcon \
    --output-partial-info-plist "$PWD/.build/AppIcon.plist" --output-format human-readable-text >&2
/usr/libexec/PlistBuddy -c 'Merge .build/AppIcon.plist' "$plist"

# The privileged helper trusts the signed daemon's designated requirement.
daemon="$contents/Resources/tp-daemon"
install_signed "$rust_target/release/tp-daemon" "$daemon" dev.bespoke.teleport.daemon
requirement=$(codesign -d -r- "$daemon" 2>&1 | sed -En 's/^(# )?designated => //p')
[ -n "$requirement" ] || { echo "Missing daemon signing requirement" >&2; exit 1; }
codesign --verify "-R=$requirement" "$daemon"
TP_DAEMON_REQUIREMENT="$requirement" cargo build --release --locked -p tp-helperd
install_signed "$rust_target/release/tp-helperd" "$contents/MacOS/tp-helperd" dev.bespoke.teleport.helper

install_signed "$rust_target/release/tp" "$contents/MacOS/tp" dev.bespoke.teleport.cli

menu="$contents/MacOS/TeleportMenuBar"
install -m 755 "$swift_bin/TeleportMenuBar" "$menu.new"
mv -f "$menu.new" "$menu"
sign "$bundle"
if [ -n "${TP_SPARKLE_DIR:-}" ]; then
    ../scripts/check-sparkle.sh "$bundle"
else
    codesign --verify --deep --strict "$bundle"
fi
echo "$bundle"
