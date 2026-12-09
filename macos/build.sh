#!/bin/sh
set -eu

case "${1:-}" in
    ""|--open) ;;
    *) echo "Usage: $0 [--open]" >&2; exit 2 ;;
esac

cd "$(dirname "$0")"
swift build -c release --product TeleportMenuBar
bin_dir=$(swift build -c release --show-bin-path)
bundle="$PWD/.build/Teleport.app"
mkdir -p "$bundle/Contents/MacOS"
cp Info.plist "$bundle/Contents/Info.plist"
# Replace the executable's inode so an already running copy can finish normally.
install -m 755 "$bin_dir/TeleportMenuBar" "$bundle/Contents/MacOS/TeleportMenuBar.new"
mv -f "$bundle/Contents/MacOS/TeleportMenuBar.new" "$bundle/Contents/MacOS/TeleportMenuBar"
codesign --force --sign - "$bundle"
echo "$bundle"

if [ "${1:-}" = --open ]; then
    open "$bundle"
fi
