#!/bin/sh
set -eu
cd "$(dirname "$0")"

version=v26.11.9
case "$1" in
    arm64)
        asset=Xray-macos-arm64-v8a.zip
        sha256=233f0c66681cd0726f81a6b2b6ed6a5710869e312047b522e46ed53035bebd26
        ;;
    x86_64)
        asset=Xray-macos-64.zip
        sha256=488963e676e06f5e48547f9dd38116aaca8de4234959b4272ae8f284e658dfd0
        ;;
    *) echo "Unsupported daemon architecture: $1" >&2; exit 1 ;;
esac

cache=".build/xray/$version"
mkdir -p "$cache"
archive="$cache/$asset"
verify() {
    printf '%s  %s\n' "$sha256" "$1" | shasum -a 256 -c - >&2
}

if [ -f "$archive" ]; then
    verify "$archive" || { echo "Remove $archive and rebuild." >&2; exit 1; }
else
    tmp=$(mktemp "$archive.XXXXXX")
    trap 'rm "$tmp"' EXIT
    curl -fsSL --retry 3 -o "$tmp" "https://github.com/XTLS/Xray-core/releases/download/$version/$asset"
    verify "$tmp"
    mv "$tmp" "$archive"
    trap - EXIT
fi
echo "$archive"
