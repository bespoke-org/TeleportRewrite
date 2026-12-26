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

# Library validation requires the app and Sparkle to have the same signing team.
export TP_ENABLE_SPARKLE=0
if [ -n "${TP_UPDATE_FEED_URL:-}${TP_UPDATE_PUBLIC_KEY:-}" ]; then
    if [ -z "${TP_UPDATE_FEED_URL:-}" ] || [ -z "${TP_UPDATE_PUBLIC_KEY:-}" ]; then
        echo "Set both TP_UPDATE_FEED_URL and TP_UPDATE_PUBLIC_KEY to enable updates." >&2
        exit 1
    fi
    if [ "$identity" = - ]; then
        echo "Updates require a team CODE_SIGN_IDENTITY, not ad hoc signing." >&2
        exit 1
    fi
    TP_ENABLE_SPARKLE=1
    set -- -Xlinker -rpath -Xlinker @executable_path/../Frameworks
fi

signing_team=
sign() {
    target=$1
    shift
    codesign --force --options runtime --sign "$identity" "$@" "$target"
    if [ "$TP_ENABLE_SPARKLE" = 1 ]; then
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
stage=$(mktemp -d "$PWD/.build/package.XXXXXX")
trap 'rm -rf "$stage"' EXIT
plist="$stage/Info.plist"
cp Resources/Info.plist "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$build_number" "$plist"
plutil -insert TeleportBuildChannel -string "$channel" "$plist"
plutil -insert TeleportCommit -string "$commit" "$plist"
if [ "$TP_ENABLE_SPARKLE" = 1 ]; then
    ../scripts/configure-updates.sh "$plist"
fi

swift build -c release --product TeleportMenuBar "$@"
swift_bin=$(swift build -c release --show-bin-path)
if [ "$TP_ENABLE_SPARKLE" = 1 ]; then
    # Sign inside out on a private copy before touching the previous app.
    framework="$stage/Sparkle.framework"
    ditto "$swift_bin/Sparkle.framework" "$framework"
    current="$framework/Versions/Current"
    sign "$current/Autoupdate"
    sign "$current/Updater.app"
    sign "$current/XPCServices/Downloader.xpc"
    sign "$current/XPCServices/Installer.xpc"
    sign "$framework"
    codesign --verify --deep --strict "$framework"
    cp .build/artifacts/sparkle/Sparkle/LICENSE "$stage/Sparkle-LICENSE"
fi

cargo build --release --locked -p tp-daemon -p tp-cli
rust_target=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract target_directory raw -o - -- -)

arch=$(lipo -archs "$rust_target/release/tp-daemon")
archive=$(./fetch-xray.sh "$arch")

mkdir -p "$contents/Resources" "$contents/MacOS" \
    "$contents/Library/LaunchAgents" "$contents/Library/LaunchDaemons"
mv -f "$plist" "$contents/Info.plist"
plist="$contents/Info.plist"
rm -rf "$contents/Frameworks/Sparkle.framework"
rm -f "$contents/Resources/Sparkle-LICENSE"
if [ "$TP_ENABLE_SPARKLE" = 1 ]; then
    mkdir -p "$contents/Frameworks"
    mv "$framework" "$contents/Frameworks/"
    mv "$stage/Sparkle-LICENSE" "$contents/Resources/"
fi
rmdir "$stage"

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
codesign --verify --deep --strict "$bundle"
echo "$bundle"
