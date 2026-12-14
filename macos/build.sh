#!/bin/sh
set -eu
cd "$(dirname "$0")"

[ "$#" -eq 0 ] || { echo "Usage: $0" >&2; exit 2; }

bundle="$PWD/.build/Teleport.app"
contents="$bundle/Contents"
identity=${CODE_SIGN_IDENTITY:--}

# Replace the executable's inode so a running process can finish normally.
install_signed() {
    install -m 755 "$1" "$2.new"
    codesign --force --options runtime --sign "$identity" --identifier "$3" "$2.new"
    mv -f "$2.new" "$2"
}

cargo build --release --locked -p tp-daemon -p tp-cli
rust_target=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract target_directory raw -o - -- -)
swift build -c release --product TeleportMenuBar
swift_bin=$(swift build -c release --show-bin-path)

mkdir -p "$contents/Resources" "$contents/MacOS" \
    "$contents/Library/LaunchAgents" "$contents/Library/LaunchDaemons"
cp LaunchAgents/*.plist "$contents/Library/LaunchAgents/"
cp LaunchDaemons/*.plist "$contents/Library/LaunchDaemons/"
cp ../LICENSE "$contents/Resources/LICENSE"
mkdir -p "$contents/Resources/LICENSES"
cp ../LICENSES/XrayTun-MIT.txt "$contents/Resources/LICENSES/"
cp ../THIRD-PARTY.md "$contents/Resources/"

package_id=$(cargo pkgid --locked -p tp-daemon)
version=${package_id##*#}
build_number=${BUILD_NUMBER:-$(git rev-list --count HEAD 2>/dev/null || echo 1)}
plist="$contents/Info.plist"
cp Info.plist "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$build_number" "$plist"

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
codesign --force --options runtime --sign "$identity" "$bundle"
codesign --verify --deep --strict "$bundle"
echo "$bundle"
