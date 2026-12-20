#!/bin/sh
set -eu
cd "$(dirname "$0")"

[ "$#" -eq 0 ] || { echo "Usage: $0" >&2; exit 2; }

bundle="$PWD/.build/Teleport.app"
contents="$bundle/Contents"
identity=${CODE_SIGN_IDENTITY:--}

# Replace the executable's inode so a running process can finish normally.
sign_staged() {
    codesign --force --options runtime --sign "$identity" --identifier "$2" "$1.new"
    mv -f "$1.new" "$1"
}

install_signed() {
    install -m 755 "$1" "$2.new"
    sign_staged "$2" "$3"
}

cargo build --release --locked -p tp-daemon -p tp-cli
rust_target=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract target_directory raw -o - -- -)
swift build -c release --product TeleportMenuBar
swift_bin=$(swift build -c release --show-bin-path)

arch=$(lipo -archs "$rust_target/release/tp-daemon")
case "$arch" in
    arm64) goarch=arm64 ;;
    x86_64) goarch=amd64 ;;
    *) echo "Unsupported daemon architecture: $arch" >&2; exit 1 ;;
esac
archive=$(./fetch-xray.sh)
xray_version=$(plutil -extract version raw xray-release.json)

mkdir -p "$contents/Resources" "$contents/MacOS" \
    "$contents/Library/LaunchAgents" "$contents/Library/LaunchDaemons"
xray="$contents/MacOS/xray"
work=$(mktemp -d "$PWD/.build/xray/build.XXXXXXXX")
trap 'rm -rf "$work"; rm -f "$xray.new"' EXIT
unzip -q "$archive" -d "$work"
source_dir="$work/Xray-core-${xray_version#v}"
patch -s -d "$source_dir" -p1 < xray-dns.patch
(
    cd "$source_dir"
    CGO_ENABLED=0 GOARCH="$goarch" GOWORK=off go build -mod=readonly -trimpath -buildvcs=false \
        -ldflags="-s -w -buildid= -X github.com/xtls/xray-core/core.build=teleport-dns1" \
        -o "$xray.new" ./main
)
lipo -verify_arch "$arch" "$xray.new"
sign_staged "$xray" dev.bespoke.teleport.xray
cp "$source_dir/LICENSE" "$contents/Resources/Xray-LICENSE"
cp "$source_dir/proxy/tun/udp_fullcone.go" xray-dns.patch "$contents/Resources/"

cp Resources/dev.bespoke.teleport.daemon.plist "$contents/Library/LaunchAgents/"
cp Resources/dev.bespoke.teleport.helper.plist "$contents/Library/LaunchDaemons/"
cp ../LICENSE ../THIRD-PARTY.md "$contents/Resources/"
cargo metadata --locked --format-version 1 --filter-platform "$(rustc --print host-tuple)" |
    swift Resources/RustNotices.swift > "$contents/Resources/Rust-Notices.txt"
printf '\n[Xray-core %s source](https://github.com/XTLS/Xray-core/tree/%s)\n' \
    "$xray_version" "$xray_version" >> "$contents/Resources/THIRD-PARTY.md"
cp -R Resources/Icons "$contents/Resources/"

# A local run can leave a Finder icon on the build output. Clear it before signing.
if [ -f "$bundle/$(printf 'Icon\r')" ]; then
    swift -e 'import AppKit; _ = NSWorkspace.shared.setIcon(nil, forFile: CommandLine.arguments[1], options: [])' "$bundle"
fi

package_id=$(cargo pkgid --locked -p tp-daemon)
version=${package_id##*#}
build_number=${BUILD_NUMBER:-$(git rev-list --count HEAD 2>/dev/null || echo 1)}
plist="$contents/Info.plist"
cp Resources/Info.plist "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$build_number" "$plist"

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
codesign --force --options runtime --sign "$identity" "$bundle"
codesign --verify --deep --strict "$bundle"
echo "$bundle"
