#!/bin/sh
# Exercise the real Sparkle tools without a Keychain, signing identity or live release.
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
scripts/sparkle-tools.sh "$work/tools"
tools=$work/tools/bin
pair=$(swift -e '
    import CryptoKit
    import Foundation
    let key = Curve25519.Signing.PrivateKey()
    print(key.rawRepresentation.base64EncodedString(), key.publicKey.rawRepresentation.base64EncodedString())
')
key=${pair% *}
app=$work/source/Teleport.app
plist=$app/Contents/Info.plist
mkdir -p "$app/Contents/MacOS" "$work/archives"
cp macos/Resources/Info.plist "$plist"
plutil -insert CFBundleVersion -string 234 "$plist"
plutil -insert CFBundleShortVersionString -string 0.8.0 "$plist"
TP_UPDATE_PUBLIC_KEY=${pair#* } TP_UPDATE_FEED_URL=https://example.invalid/appcast.xml scripts/configure-updates.sh "$plist"
echo 'int main(void) { return 0; }' | xcrun clang -arch arm64 -x c - -o "$app/Contents/MacOS/TeleportMenuBar"
codesign -fs - "$app"
base=$work/archives/Teleport-v0.8.0-arm64
hdiutil create -quiet -format UDZO -fs HFS+ -volname TeleportTest -srcfolder "$work/source" "$base.dmg"
codesign -fs - "$base.dmg"
echo '## Updates & fixes ]]> <item>' > "$base.md"
if TP_UPDATE_TEAM_ID=ABCDE12345 scripts/verify-update.sh "$base.dmg"; then exit 1; fi

generate() { scripts/appcast.sh "$tools" "$work/archives" "$work/site" v0.8.0; }
if openssl rand -base64 32 | generate; then exit 1; fi
test ! -e "$work/site"
printf '%s\n' "$key" | generate
feed=$work/site/appcast.xml
xpath() { xmllint --nonet --xpath "string($1)" "$feed"; }
test "$(xpath '//*[local-name()="bundleIdentifier"]')" = dev.bespoke.teleport.menubar
test "$(xpath '//*[local-name()="version"]')" = 234
test "$(xpath '//*[local-name()="minimumSystemVersion"]')" = 26.0
test "$(xpath '//*[local-name()="hardwareRequirements"]')" = arm64
test "$(xpath '//item/description')" = "$(cat "$base.md")"
test "$(xpath '//item/description/@*[local-name()="format"]')" = markdown
test "$(xpath '//enclosure/@length')" = "$(stat -f %z "$base.dmg")"
sig=$(xpath '//enclosure/@*[local-name()="edSignature"]')
verify() { printf '%s\n' "$key" | "$tools/sign_update" --ed-key-file - --verify "$@"; }
verify "$feed"
verify "$base.dmg" "$sig"
sed -i '' 's/Updates/UpdatEs/' "$feed"
if verify "$feed"; then exit 1; fi
printf 'X' >> "$base.dmg"
if verify "$base.dmg" "$sig"; then exit 1; fi
