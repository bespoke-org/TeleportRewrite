#!/bin/sh
# Build into a fresh private directory. Never execute scripts from a reused checkout.
set -eu
cd "$(dirname "$0")"
. ./version.sh
work=$1
mkdir "$work" "$work/source"
curl --proto '=https' -fsSL --retry 3 -o "$work/source.tar.gz" \
    "https://codeload.github.com/sparkle-project/Sparkle/tar.gz/$sparkle_revision"
printf '%s  %s\n' "$sparkle_source_sha" "$work/source.tar.gz" | shasum -a 256 -c -
tar -xzf "$work/source.tar.gz" -C "$work/source" --strip-components 1
patch -d "$work/source" -p1 -F0 <teleport.patch
cd "$work/source"
# Set this only on the framework. The installer and progress app remain executables.
cat >>Configurations/ConfigFrameworkRelease.xcconfig <<'SETTINGS'

MACH_O_TYPE = staticlib
STRIP_INSTALLED_PRODUCT = NO
SETTINGS
xcodebuild -quiet -project Sparkle.xcodeproj -scheme Sparkle -configuration Release \
    -destination "platform=macOS,arch=$(uname -m)" -derivedDataPath "$work/derived" -disableAutomaticPackageResolution \
    CONFIGURATION_BUILD_DIR="$work/products" ONLY_ACTIVE_ARCH=YES CODE_SIGN_IDENTITY=- ENABLE_HARDENED_RUNTIME=YES \
    SPARKLE_BUILD_PACKAGE_SUPPORT=0 SPARKLE_EMBED_DOWNLOADER_XPC_SERVICE=0 \
    SPARKLE_EMBED_INSTALLER_LAUNCHER_XPC_SERVICE=0 build
framework=$work/products/Sparkle.framework
ar -t "$framework/Sparkle" | grep -Fx SPUUpdater.o
test "$(plutil -extract CFBundleShortVersionString raw "$framework/Resources/Info.plist")" = "$sparkle_version"
