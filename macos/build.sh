#!/bin/sh
set -eu

case "${1:-}" in
    ""|--open) ;;
    *) echo "Usage: $0 [--open]" >&2; exit 2 ;;
esac

cd "$(dirname "$0")"
cargo build --manifest-path ../Cargo.toml --release --locked -p tp-daemon
rust_target=$(cargo metadata --manifest-path ../Cargo.toml --locked --no-deps --format-version 1 | /usr/bin/plutil -extract target_directory raw -o - -- -)
swift build -c release --product TeleportMenuBar
bin_dir=$(swift build -c release --show-bin-path)
bundle="$PWD/.build/Teleport.app"
identity=${CODE_SIGN_IDENTITY:--}
mkdir -p "$bundle/Contents/Resources" "$bundle/Contents/MacOS" "$bundle/Contents/Library/LaunchAgents" "$bundle/Contents/Library/LaunchDaemons"
# tp-daemon inherits its version from the workspace. Stamp only the copy we sign.
package_id=$(cargo pkgid --locked -p tp-daemon)
version=${package_id##*#}
build_number=${BUILD_NUMBER:-$(git rev-list --count HEAD 2>/dev/null || echo 1)}
plist="$bundle/Contents/Info.plist"
cp Info.plist "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$build_number" "$plist"
cp LaunchAgents/*.plist "$bundle/Contents/Library/LaunchAgents/"
cp LaunchDaemons/*.plist "$bundle/Contents/Library/LaunchDaemons/"

# Replace each executable's inode so an already running process can finish normally.
install_signed() {
    install -m 755 "$1" "$2.new"
    codesign --force --options runtime --sign "$identity" --identifier "$3" "$2.new"
    mv -f "$2.new" "$2"
}

daemon="$bundle/Contents/Resources/tp-daemon"
install_signed "$rust_target/release/tp-daemon" "$daemon" dev.bespoke.teleport.daemon
# Pin the signed daemon's designated requirement in the privileged helper at build time.
requirement=$(codesign -d -r- "$daemon" 2>&1 | sed -En 's/^(# )?designated => //p')
[ -n "$requirement" ] || { echo "Missing daemon signing requirement" >&2; exit 1; }
codesign --verify "-R=$requirement" "$daemon"
TP_DAEMON_REQUIREMENT="$requirement" cargo build --manifest-path ../Cargo.toml --release --locked -p tp-helperd
install_signed "$rust_target/release/tp-helperd" "$bundle/Contents/MacOS/tp-helperd" dev.bespoke.teleport.helper
install -m 755 "$bin_dir/TeleportMenuBar" "$bundle/Contents/MacOS/TeleportMenuBar.new"
mv -f "$bundle/Contents/MacOS/TeleportMenuBar.new" "$bundle/Contents/MacOS/TeleportMenuBar"

codesign --force --options runtime --sign "$identity" "$bundle"
codesign --verify --deep --strict "$bundle"
echo "$bundle"

if [ "${1:-}" = --open ]; then
    open "$bundle"
fi
