#!/bin/sh
set -eu
cd "$(dirname "$0")"

version=$(plutil -extract version raw xray-release.json)
asset=Xray-core-${version#v}.zip
sha256=$(plutil -extract sha256 raw xray-release.json)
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
    curl -fsSL --retry 3 -o "$tmp" "https://codeload.github.com/XTLS/Xray-core/zip/refs/tags/$version"
    verify "$tmp"
    mv "$tmp" "$archive"
    trap - EXIT
fi
echo "$archive"
