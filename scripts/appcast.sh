#!/bin/sh
# Absolute paths to the tools, verified release directory and new Pages directory.
set -eu
unset TP_UPDATE_PRIVATE_KEY
tools=$1
archives=$2
site=$3
tag=$4
prefix="https://github.com/bespoke-org/TeleportRewrite/releases/download/$tag/"
file="Teleport-$tag-arm64.dmg"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Keep Sparkle's archive cache private to this operation.
export CFFIXED_USER_HOME="$work"
feed=$work/appcast.xml
IFS= read -r key
test -n "$key"
# Sparkle treats '-' as a key file instead of stdin if it exists in the current directory.
cd "$work"
sparkle() {
    tool=$1
    shift
    printf '%s\n' "$key" | "$tools/$tool" --ed-key-file - "$@"
}
sparkle generate_appcast --maximum-deltas 0 --embed-release-notes \
    --download-url-prefix "$prefix" -o "$feed" "$archives"
sparkle sign_update --verify "$feed"

# generate_appcast can warn about a mismatched key but still write an unsigned enclosure.
xpath() { xmllint --nonet --xpath "$1" "$feed"; }
test "$(xpath 'count(/rss/channel/item)')" = 1
test "$(xpath 'string(/rss/channel/item/enclosure/@url)')" = "$prefix$file"
signature=$(xpath 'string(/rss/channel/item/enclosure/@*[local-name()="edSignature"])')
test -n "$signature"
sparkle sign_update --verify "$archives/$file" "$signature"
mkdir "$site"
mv "$feed" "$site/appcast.xml"
