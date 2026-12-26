#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
unset BUILD_NUMBER RELEASE_TAG
mkdir -p "$work/source/scripts" "$work/source/src"
cp Justfile "$work/source/"
cp scripts/version.sh "$work/source/scripts/"
cd "$work/source"
printf '[package]\nname = "tp-daemon"\nversion = "0.8.0"\nedition = "2021"\n' > Cargo.toml
touch src/lib.rs
cargo generate-lockfile --offline

reject() {
    if env "$@" just version >/dev/null 2>&1; then
        echo "Unexpected success: $* just version" >&2
        exit 1
    fi
}

# An archive has no checkout and must not pick up a parent repository.
export GIT_CONFIG_GLOBAL=/dev/null
git init -q "$work"
git -C "$work" -c user.name=Test -c user.email=test@example.invalid commit -qm parent --allow-empty
just version | grep -Fx 'Commit: unknown'
BUILD_NUMBER=123 just version | grep -Fx 'Build: 123'
reject BUILD_NUMBER=bad
reject RELEASE_TAG=v0.8.0

git init -q
git config user.name Test
git config user.email test@example.invalid
git add .
git commit -qm initial
git commit --allow-empty -qm second
git tag v0.8.0
just version | grep -Fx 'Channel: development'
RELEASE_TAG=v0.8.0 just version > "$work/actual"
diff -u "$work/actual" - <<EOF_EXPECTED
Teleport 0.8.0
Build: 2
Commit: $(git rev-parse --short=8 HEAD)
Channel: release
EOF_EXPECTED
reject RELEASE_TAG=v0.9.0
reject RELEASE_TAG=v0.8.0 BUILD_NUMBER=22
git config status.showUntrackedFiles no
touch dirty
reject RELEASE_TAG=v0.8.0

rm dirty
git clone -q --no-local --depth=1 . "$work/shallow"
git commit --allow-empty -qm third
reject RELEASE_TAG=v0.8.0

sed 's/0\.8\.0/0.8.1/' Cargo.toml > next.toml
mv next.toml Cargo.toml
cargo generate-lockfile --offline
git commit -qam patch
git tag v0.8.1
just version | grep -Fx 'Teleport 0.8.1'
reject RELEASE_TAG=v0.8.1

cd "$work/shallow"
just version | grep -Fx 'Build: 1'
reject RELEASE_TAG=v0.8.0
