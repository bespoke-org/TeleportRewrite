set positional-arguments

[private]
default:
    @just --list --unsorted

# Show the version a build from this checkout would use.
[group('Development')]
version:
    #!/bin/sh
    set -eu
    . ./scripts/version.sh
    printf 'Teleport %s\nBuild: %s\nCommit: %s\nChannel: %s\n' "$version" "$build_number" "$commit" "$channel"

# Build and sign the app, daemon and helper.
[group('Development')]
build:
    ./macos/build.sh

# Build and verify a Finder disk image (requires uv).
[group('Development')]
dmg: build
    ./macos/dmg.sh

# Build and launch the development bundle.
[group('Development')]
run: build
    open macos/.build/Teleport.app

# Install a new copy in /Applications/Teleport.app.
[group('Installation')]
install:
    ./macos/install.sh install

# Replace an existing installation and restart its registered services.
[group('Installation')]
reinstall:
    ./macos/install.sh reinstall

# Remove Teleport and its services. Keep settings and destinations.
[group('Installation')]
uninstall:
    ./macos/install.sh uninstall

# Run a CLI command against the per-user daemon or TP_SOCKET.
[group('Diagnostics')]
cli +args:
    @for arg in "$@"; do \
            case "$arg" in --) break ;; --socket|--socket=*) unset TP_SOCKET; break ;; esac; \
        done; \
        if [ -n "${TP_SOCKET:-}" ]; then set -- --socket "$TP_SOCKET" "$@"; fi; \
        cargo run --locked --quiet -p tp-cli -- "$@"

# Read recent daemon log lines.
[group('Diagnostics')]
logs lines="100":
    @just cli daemon logs "$1"

# Run Rust, Swift and integration tests without Xray.
[group('Quality')]
test: test-rust test-swift test-integration

# Run the Rust workspace tests and open the HTML coverage report.
[group('Quality')]
coverage:
    cargo llvm-cov --workspace --locked --open

# Test configs and loopback traffic with the bundled Xray on macOS or a standalone Xray.
[group('Quality')]
test-xray:
    #!/bin/sh
    set -eu
    if [ "{{os()}}" = macos ] && [ -z "${TP_XRAY_BIN:-${XRAY_BIN:-}}" ]; then
        just build
        cargo test --locked -p tp-daemon --bin tp-daemon -- --include-ignored
        export TP_XRAY_BIN="$PWD/macos/.build/Teleport.app/Contents/MacOS/xray"
    fi
    cargo test --locked -p tp-xrayconf --test xray_accepts_generated_config -- --ignored
    cargo test --locked -p tp-daemon --lib session::doh -- --ignored
    # Both daemons select probe ports from the same loopback range.
    cargo test --locked -p tp-daemon --test e2e_real_xray -- --ignored --test-threads=1

# Format the Rust workspace and the macOS package.
[group('Quality')]
fmt:
    cargo fmt --all
    xcrun swift-format format --in-place --recursive macos/Package.swift macos/Sources macos/Tests

# Keep SwiftPM's build settings identical so tests reuse the lint build.
swift_flags := "--package-path macos -Xswiftc -warnings-as-errors"

# Check formatting and treat warnings in both languages as errors.
[group('Quality')]
lint:
    cargo fmt --all --check
    xcrun swift-format lint --strict --recursive macos/Package.swift macos/Sources macos/Tests
    cargo clippy --locked --workspace --all-targets -- -D warnings
    swift build {{swift_flags}} --build-tests

# Rust workspace, including offline integration tests.
[private]
test-rust:
    cargo test --workspace --locked

# Swift tests with the in-process test daemon.
[private]
test-swift:
    swift test {{swift_flags}} --skip DaemonIntegrationTests

# Exercise Swift against a real daemon with isolated state.
[private]
test-integration:
    cargo build --locked -p tp-daemon
    @. ./scripts/version.sh; target=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract target_directory raw -o - -- -); \
        TP_TEST_VERSION="$version" TP_TEST_DAEMON="$target/debug/tp-daemon" swift test {{swift_flags}} --filter DaemonIntegrationTests
