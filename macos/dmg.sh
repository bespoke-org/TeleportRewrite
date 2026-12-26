#!/bin/sh
set -eu
cd "$(dirname "$0")"

command -v uvx >/dev/null || { echo 'Packaging a DMG requires uv (brew install uv).' >&2; exit 1; }
app=.build/Teleport.app
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
arch=$(lipo -archs "$app/Contents/MacOS/TeleportMenuBar")
output=${1:-"$PWD/.build/Teleport-$version-$arch.dmg"}

# Verify a private image before replacing the previous one, even if it is open in Finder.
stage=$(mktemp -d "$PWD/.build/dmg.XXXXXX")
image="$stage/Teleport.dmg"
volume="$stage/volume"
mounted=false
cleanup() {
    if [ "$mounted" = true ]; then diskutil eject "$volume" || exit 1; fi
    if [ -d "$volume" ]; then rmdir "$volume"; fi
    rm -f "$image"
    rmdir "$stage"
}
trap cleanup EXIT

uvx dmgbuild@2.0.0 -s DMG/settings.py Teleport "$image"
hdiutil verify "$image"
# macOS 26 requires an existing mount point.
mkdir "$volume"
diskutil image attach --readOnly --nobrowse --mountPoint "$volume" "$image"
mounted=true
codesign --verify --deep --strict "$volume/Teleport.app"
[ "$(readlink "$volume/Applications")" = /Applications ]
[ -s "$volume/.DS_Store" ] && [ -s "$volume/.background.tiff" ] || {
    echo 'Missing Finder layout or Retina background.' >&2
    exit 1
}
diskutil eject "$volume"
mounted=false
mv -f "$image" "$output"
echo "$output"
