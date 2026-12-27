#!/bin/sh
# Extract just the publishing tools from the same Sparkle release as the app.
set -eu
out=$1
. macos/Sparkle/version.sh
mkdir "$out"
cd "$out"
curl -fsSL --proto '=https' --retry 3 -o sparkle.tar.xz \
    "https://github.com/sparkle-project/Sparkle/releases/download/$sparkle_version/Sparkle-$sparkle_version.tar.xz"
printf '%s  sparkle.tar.xz\n' "$sparkle_tools_sha" | shasum -a 256 -c -
tar -xf sparkle.tar.xz ./bin/generate_appcast ./bin/sign_update
