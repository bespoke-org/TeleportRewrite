#!/bin/sh
# Extract just the publishing tools from the same Sparkle release as the app.
set -eu
out=$1
version=2.11.1
sha256=d1ab0b72bb04127d1bc3c530a65521a69399149c772d18937e4b5a18a73ade98
[ "$(jq -er '.pins[] | select(.identity == "sparkle") | .state.version' macos/Package.resolved)" = "$version" ]
mkdir "$out"
cd "$out"
curl -fsSL --proto '=https' --retry 3 -o sparkle.tar.xz \
    "https://github.com/sparkle-project/Sparkle/releases/download/$version/Sparkle-$version.tar.xz"
printf '%s  sparkle.tar.xz\n' "$sha256" | shasum -a 256 -c -
tar -xf sparkle.tar.xz ./bin/generate_appcast ./bin/sign_update
