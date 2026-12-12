#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Keep development installs separate from the original Teleport.app.
app=/Applications/TeleportRewrite.app
bundle_id=dev.bespoke.teleport.rewrite.menubar
agent="gui/$(id -u)/dev.bespoke.teleport.daemon"
helper=system/dev.bespoke.teleport.helper

fail() { echo "$*" >&2; exit 1; }

case "${1:-}" in
    install) [[ ! -e "$app" && ! -L "$app" ]] || fail "Already installed. Use just reinstall." ;;
    reinstall)
        [[ -d "$app" && ! -L "$app" ]] || fail "No installed app. Use just install."
        [[ $(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist") == "$bundle_id" ]] ||
            fail "Unexpected app at $app"
        ;;
    *) fail "Usage: $0 install|reinstall" ;;
esac

# Stage a complete, signed copy on the destination volume before touching the installed app.
stage=$(mktemp -d /Applications/.TeleportRewrite.XXXXXXXX)
trap 'if [[ -d "$stage/previous.app" && ! -e "$app" ]]; then mv "$stage/previous.app" "$app"; fi; trash "$stage"' EXIT
ditto macos/.build/Teleport.app "$stage/new.app"
codesign --verify --deep --strict "$stage/new.app"

if [[ $1 == reinstall ]]; then
    # A newly installed app may still be waiting for background service approval.
    agent_job=$(launchctl print "$agent" 2>/dev/null || true)
    helper_job=$(launchctl print "$helper" 2>/dev/null || true)
    for job in "$agent_job" "$helper_job"; do
        [[ -z "$job" || "$job" == *"parent bundle identifier = $bundle_id"* ]] ||
            fail "Unexpected service owner. Check the registered Teleport services."
    done
    if [[ -n "$agent_job" ]]; then
        socket="$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock"
        status=$(cargo run --locked --quiet -p tp-cli -- --socket "$socket" --json status)
        [[ $(plutil -extract stage raw -o - -- - <<<"$status") == disconnected ]] ||
            fail "Disconnect Teleport Rewrite before reinstalling."
    fi
    if [[ -n "$helper_job" ]]; then sudo -v; fi
    osascript -e "if application id \"$bundle_id\" is running then tell application id \"$bundle_id\" to quit"
    mv "$app" "$stage/previous.app"
fi

mv "$stage/new.app" "$app"
if [[ $1 == reinstall ]]; then
    # The signed helper pins the daemon requirement. Load the matching pair together.
    if [[ -n "$helper_job" ]]; then sudo launchctl kickstart -k "$helper"; fi
    if [[ -n "$agent_job" ]]; then launchctl kickstart -k "$agent"; fi
fi
open "$app"
