#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

app=/Applications/Teleport.app
legacy_app=/Applications/TeleportRewrite.app
bundle_id=dev.bespoke.teleport.menubar
agent="gui/$(id -u)/dev.bespoke.teleport.menubar.agent"
helper=system/dev.bespoke.teleport.menubar.helper
old_id=dev.bespoke.teleport.rewrite.menubar
helper_dir="/Library/Application Support/Teleport"
helper_socket=/var/run/teleport-helper.sock
socket="$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock"
data_home=$(launchctl getenv XDG_DATA_HOME 2>/dev/null || true)
data_dir="${data_home:-$HOME/.local/share}/teleport"

fail() { echo "$*" >&2; exit 1; }

is_teleport() {
    [[ -d "$1" && ! -L "$1" ]] &&
        [[ $(plutil -extract CFBundleIdentifier raw "$1/Contents/Info.plist" 2>/dev/null) == "${2:-$bundle_id}" ]]
}

# Old launchd labels can still resolve to a removed bundle. Never start a
# second daemon on the same socket or replace a registered owner in place.
if is_teleport "$legacy_app" "$old_id" || is_teleport "$app" "$old_id"; then
    if is_teleport "$legacy_app" "$old_id"; then
        if is_teleport "$app" || is_teleport "$app" "$old_id"; then
            fail "Found two Teleport installations. Check $app and $legacy_app before continuing."
        fi
        app=$legacy_app
    fi
    [[ ${1:-} == uninstall ]] || fail "Disconnect and uninstall the previous Teleport before installing. Saved settings and destinations are kept."
    bundle_id=$old_id
    agent="gui/$(id -u)/dev.bespoke.teleport.daemon"
    helper=system/dev.bespoke.teleport.helper
elif launchctl print "gui/$(id -u)/dev.bespoke.teleport.daemon" >/dev/null 2>&1 ||
    launchctl print system/dev.bespoke.teleport.helper >/dev/null 2>&1; then
    fail "Previous Teleport services are still registered. Resolve the old installation before continuing."
fi
menu="$app/Contents/MacOS/TeleportMenuBar"

signing_team() {
    codesign -dv "$1" 2>&1 | sed -nE 's/^TeamIdentifier=([[:alnum:]]+)$/\1/p'
}

failed_to_launch() {
    [[ "$1" == *"job state = spawn failed"* && "$1" == *"last exit code = 78:"* &&
       "$1" != *"pid = "* ]]
}

# Read one snapshot of the installed team and both launchd jobs.
inspect_installation() {
    local job required
    [[ ! -e "$HOME/Library/Application Support/dev.bespoke.teleport.update.json" ]] ||
        fail "Finish the in-app update or reopen Teleport to restore services first."
    [[ -d "$app" && ! -L "$app" ]] || fail "No installed app. Use just install."
    is_teleport "$app" || fail "Unexpected app at $app"

    # A broken reinstall can leave an ad-hoc app on disk while launchd still requires
    # the original team. Check both jobs before selecting a development identity.
    team=$(signing_team "$app")
    agent_job=$(launchctl print "$agent" 2>/dev/null || true)
    helper_job=$(launchctl print "$helper" 2>/dev/null || true)
    for job in "$agent_job" "$helper_job"; do
        [[ -n "$job" ]] || continue
        [[ "$job" == *"parent bundle identifier = $bundle_id"$'\n'* ]] ||
            fail "Unexpected service owner. Check the registered Teleport services."
        required=$(sed -nE 's/.*"team-identifier" => "([^"]+)".*/\1/p' <<<"$job")
        [[ -n "$required" ]] || continue
        [[ -z "$team" || "$team" == "$required" ]] ||
            fail "The installed app and registered services require different signing teams."
        team=$required
    done
}

check_recovery() {
    [[ ! -e /var/run/teleport-kill-switch ]] || fail "Release the kill switch with tp disconnect before continuing."
    [[ "$data_dir" == /* ]] || fail "The daemon's data directory must be an absolute path."
    [[ ! -e "$data_dir/tun-session.json" && ! -e "$helper_dir/helper-session.json" ]] ||
        fail "Teleport has an outstanding tunnel cleanup. Resolve it before continuing."
}

check_disconnected() {
    local status
    if [[ -n "$agent_job" ]] && ! failed_to_launch "$agent_job"; then
        # During a protocol upgrade, query the installed daemon with its matching CLI.
        status=$(cargo run --locked --quiet --manifest-path "${TP_CLI_MANIFEST:-Cargo.toml}" \
            -p tp-cli -- --socket "$socket" --json status) ||
            fail "Could not verify the connection. For a protocol upgrade, see docs/macos.md."
        [[ $(plutil -extract stage raw -o - -- - <<<"$status") == disconnected ]] ||
            fail "Disconnect Teleport first."
    fi
    check_recovery
}

# Refresh both jobs after a build and before changing the installed app.
prepare_change() {
    inspect_installation
    check_disconnected
    if [[ -n "$helper_job" ]] && ! failed_to_launch "$helper_job"; then
        sudo -v
        # The user could have connected while sudo was waiting for a password.
        check_disconnected
    fi
    osascript -e "if application id \"$bundle_id\" is running then tell application id \"$bundle_id\" to quit"
    # macOS can also prompt before quitting the menu. Check again with the menu closed.
    inspect_installation
    check_disconnected
}

cleanup_stage() {
    if [[ -d "$stage/previous.app" && ! -e "$app" ]]; then
        mv "$stage/previous.app" "$app"
    fi
    trash "$stage"
}

stage_build() {
    local team=$1 component identity=${CODE_SIGN_IDENTITY:-}
    if [[ -n "$team" && -z "$identity" ]]; then identity="Apple Development"; fi
    CODE_SIGN_IDENTITY="$identity" ./macos/build.sh

    stage=$(mktemp -d /Applications/.Teleport.XXXXXXXX)
    trap cleanup_stage EXIT
    ditto macos/.build/Teleport.app "$stage/new.app"
    codesign --verify --deep --strict "$stage/new.app"
    [[ -n "$team" ]] || return 0
    for component in "" /Contents/Resources/tp-daemon /Contents/MacOS/tp-helperd /Contents/MacOS/tp /Contents/MacOS/xray; do
        [[ $(signing_team "$stage/new.app$component") == "$team" ]] ||
            fail "Set CODE_SIGN_IDENTITY to a signing identity for team $team."
    done
}

renew_service() {
    local job=$1 option=$2
    "$menu" "$option" && return 0
    # macOS can remove the stale job but reject registration in the same process.
    # Retry once in a fresh process only if there is still no job to interrupt.
    sleep 1
    if launchctl print "$job" >/dev/null 2>&1; then return 1; fi
    echo "Retrying registration of $job…" >&2
    "$menu" "$option"
}

clean_runtime_files() {
    local sockets dir
    # A standalone daemon may be using the same state directory or socket.
    sockets=$(netstat -an -f unix)
    [[ "$sockets" != *" $socket"* && "$sockets" != *" $helper_socket"* ]] ||
        fail "A Teleport socket is still in use."
    if [[ -d "$data_dir" ]]; then
        lockf -kn -t 0 "$data_dir" rm -f "$data_dir/xray.json"
    fi
    if [[ -S "$socket" && ! -L "$socket" ]]; then unlink "$socket"; fi
    if [[ -S "$helper_socket" && ! -L "$helper_socket" ]]; then sudo unlink "$helper_socket"; fi
    if [[ -d "$helper_dir" && ! -L "$helper_dir" && -z "$(ls -A "$helper_dir")" ]]; then
        sudo rmdir "$helper_dir"
    fi
    for dir in "$HOME/Library/Caches/$bundle_id" "$HOME/Library/Saved Application State/$bundle_id.savedState"; do
        if [[ -d "$dir" && ! -L "$dir" ]]; then trash -s "$dir"; fi
    done
}

check_install_path() {
    if is_teleport "$app"; then fail "Already installed at $app. Use just reinstall."; fi
    [[ ! -e "$app" && ! -L "$app" ]] || fail "Another app or file already exists at $app."
}

install_app() {
    local team=
    check_install_path
    if [[ -z "${CODE_SIGN_IDENTITY:-}" ]]; then
        team=$(defaults read "$bundle_id" InstallerSigningTeam 2>/dev/null || defaults read "$old_id" InstallerSigningTeam 2>/dev/null || true)
    fi
    stage_build "$team"
    check_install_path
    mv "$stage/new.app" "$app"
    open "$app"
}

reinstall_app() {
    local build_team result=0
    inspect_installation
    build_team=$team
    stage_build "$build_team"

    prepare_change
    [[ "$team" == "$build_team" ]] || fail "Signing team changed during the build. Retry just reinstall."
    mv "$app" "$stage/previous.app"
    mv "$stage/new.app" "$app"

    # A failed launch can refer to a stale registration that kickstart would reuse.
    if failed_to_launch "$helper_job"; then
        renew_service "$helper" --repair-helper ||
            echo "Network helper setup is incomplete. Open the Teleport menu and try connecting again." >&2
    elif [[ -n "$helper_job" ]]; then
        sudo launchctl kickstart -k "$helper" || result=1
    fi
    if failed_to_launch "$agent_job"; then
        renew_service "$agent" --repair-agent ||
            echo "Open the Teleport menu to retry background service setup." >&2
    elif [[ -n "$agent_job" ]]; then
        launchctl kickstart -k "$agent" || result=1
    fi
    open "$app"
    return "$result"
}

uninstall_app() {
    local job
    if [[ ! -e "$app" && ! -L "$app" ]]; then
        echo "Teleport is already uninstalled."
        return
    fi
    prepare_change
    if [[ -x "$app/Contents/MacOS/tp" && -L /usr/local/bin/tp ]]; then
        "$menu" --uninstall-cli
        # The user could have connected during the link authorization prompt.
        inspect_installation
        check_disconnected
    fi
    "$menu" --unregister-services
    for job in "$agent" "$helper"; do
        if launchctl print "$job" >/dev/null 2>&1; then fail "$job is still registered."; fi
    done
    check_recovery

    clean_runtime_files
    defaults write "$bundle_id" InstallerSigningTeam -string "$team"
    trash -s "$app"
    echo "Removed Teleport. Kept settings and destinations in $data_dir."
}

case "${1:-}" in
    install) install_app ;;
    reinstall) reinstall_app ;;
    uninstall) uninstall_app ;;
    *) fail "Usage: $0 install|reinstall|uninstall" ;;
esac
