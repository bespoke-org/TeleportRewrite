set positional-arguments

default:
    @just --list

# Build and sign the app, daemon and helper.
build:
    ./macos/build.sh

# Launch the development bundle.
run: build
    open macos/.build/Teleport.app

# Install a new copy in /Applications/TeleportRewrite.app.
install:
    ./macos/install.sh install

# Replace an existing installation and restart its registered services.
reinstall:
    ./macos/install.sh reinstall

# Remove Teleport Rewrite and its services, keeping settings and destinations.
uninstall:
    ./macos/install.sh uninstall

# Run a CLI command against the per-user daemon or TP_SOCKET.
cli +args:
    @cargo run --locked --quiet -p tp-cli -- --socket "${TP_SOCKET:-$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock}" "$@"

# Read recent daemon log lines.
logs lines="100":
    @just cli tail-logs "$1"

# Run all checks that do not require Xray.
test: test-rust test-swift test-integration

# Rust workspace, including offline integration tests.
test-rust:
    cargo test --workspace --locked

# Swift tests with the in-process test daemon.
test-swift:
    swift test --package-path macos --skip DaemonIntegrationTests

# Exercise Swift against a real daemon with isolated state.
test-integration:
    cargo build --locked -p tp-daemon
    @target=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract target_directory raw -o - -- -); \
        TP_TEST_DAEMON="$target/debug/tp-daemon" swift test --package-path macos --filter DaemonIntegrationTests

# Validate generated configurations and transfer loopback traffic with real Xray.
test-xray:
    cargo test --locked -p tp-xrayconf --test xray_accepts_generated_config -- --ignored
    cargo test --locked -p tp-daemon --test e2e_real_xray -- --ignored

# Format the Rust workspace and the macOS package.
fmt: fmt-rust fmt-swift

# Format all Rust crates.
fmt-rust:
    cargo fmt --all

# Format Swift sources, tests and the package manifest.
fmt-swift:
    xcrun swift-format format --in-place --recursive macos/Package.swift macos/Sources macos/Tests

# Check formatting and treat warnings in both languages as errors.
lint:
    cargo fmt --all --check
    xcrun swift-format lint --strict --recursive macos/Package.swift macos/Sources macos/Tests
    cargo clippy --locked --workspace --all-targets -- -D warnings
    swift build --package-path macos --build-tests -Xswiftc -warnings-as-errors
