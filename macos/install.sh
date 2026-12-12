#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Keep development installs separate from the original Teleport.app.
app=/Applications/TeleportRewrite.app
bundle_id=dev.bespoke.teleport.rewrite.menubar
agent="gui/$(id -u)/dev.bespoke.teleport.daemon"
helper=system/dev.bespoke.teleport.helper
helper_dir="/Library/Application Support/Teleport"
helper_socket=/var/run/teleport-helper.sock
socket="$(getconf DARWIN_USER_TEMP_DIR)dev.bespoke.teleport.sock"

fail() { echo "$*" >&2; exit 1; }

signing_team() {
    codesign -dv "$1" 2>&1 | sed -nE 's/^TeamIdentifier=([[:alnum:]]+)$/\1/p'
}

failed_to_launch() {
    [[ "$1" == *"job state = spawn failed"* && "$1" == *"last exit code = 78:"* &&
       "$1" != *"pid = "* ]]
}

renew_service() {
    local job=$1 option=$2 menu="$app/Contents/MacOS/TeleportMenuBar"
    "$menu" "$option" && return 0
    # macOS can remove the stale job but reject registration in the same process.
    # Retry once in a fresh process only if there is still no job to interrupt.
    sleep 1
    if launchctl print "$job" >/dev/null 2>&1; then return 1; fi
    echo "Retrying registration of $job…" >&2
    "$menu" "$option"
}

read_services() {
    local job required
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
    [[ ! -e "$data_dir/tun-session.json" && ! -e "$helper_dir/helper-session.json" ]] ||
        fail "Teleport has an outstanding tunnel cleanup. Resolve it before continuing."
}

check_disconnected() {
    local status data_home
    data_home=$(launchctl getenv XDG_DATA_HOME 2>/dev/null || true)
    data_dir="${data_home:-$HOME/.local/share}/teleport"
    [[ "$data_dir" == /* ]] || fail "The daemon's data directory must be an absolute path."
    if [[ -n "$agent_job" ]] && ! failed_to_launch "$agent_job"; then
        status=$(cargo run --locked --quiet -p tp-cli -- --socket "$socket" --json status)
        [[ $(plutil -extract stage raw -o - -- - <<<"$status") == disconnected ]] ||
            fail "Disconnect Teleport Rewrite first."
    fi
    # A failed launch cannot answer Status. Never remove the last means of recovery.
    if [[ $action == uninstall ]] || failed_to_launch "$agent_job" || failed_to_launch "$helper_job"; then
        check_recovery
    fi
}

stage_build() {
    local component
    if [[ -n "$team" ]]; then export CODE_SIGN_IDENTITY="${CODE_SIGN_IDENTITY:-Apple Development}"; fi
    ./macos/build.sh

    # Stage a complete, signed copy on the destination volume before touching the installed app.
    stage=$(mktemp -d /Applications/.TeleportRewrite.XXXXXXXX)
    trap 'if [[ -d "$stage/previous.app" && ! -e "$app" ]]; then mv "$stage/previous.app" "$app"; fi; trash "$stage"' EXIT
    ditto macos/.build/Teleport.app "$stage/new.app"
    codesign --verify --deep --strict "$stage/new.app"

    # A job that was failing before the build could now be serving an active connection.
    if [[ $action != install ]]; then read_services; fi
    if [[ -n "$team" ]]; then
        for component in "" /Contents/Resources/tp-daemon /Contents/MacOS/tp-helperd; do
            [[ $(signing_team "$stage/new.app$component") == "$team" ]] ||
                fail "Set CODE_SIGN_IDENTITY to a signing identity for team $team."
        done
    fi
}

unregister_services() (
    # Older menus launch the UI for unknown options. Run the updated command at
    # the registered path, restoring the original even if unregistering fails.
    if [[ -n "$stage" ]]; then
        mv "$app" "$stage/previous.app"
        trap 'if [[ -d "$app" ]]; then mv "$app" "$stage/new.app"; fi; mv "$stage/previous.app" "$app"' EXIT
        mv "$stage/new.app" "$app"
    fi
    "$app/Contents/MacOS/TeleportMenuBar" --unregister-services
)

uninstall() {
    local job dir sockets
    # The user could have connected while sudo or macOS was waiting for approval.
    read_services
    check_disconnected
    unregister_services
    for job in "$agent" "$helper"; do
        if launchctl print "$job" >/dev/null 2>&1; then fail "$job is still registered."; fi
    done
    check_recovery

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

    # Keep the signing choice with the app preferences for the next just install.
    defaults write "$bundle_id" InstallerSigningTeam -string "$team"
    trash -s "$app"
    echo "Removed Teleport Rewrite. Kept settings and destinations in $data_dir."
}

action=${1:-}
stage=
team=
case "$action" in
    install)
        [[ ! -e "$app" && ! -L "$app" ]] || fail "Already installed. Use just reinstall."
        if [[ -z "${CODE_SIGN_IDENTITY:-}" ]]; then
            team=$(defaults read "$bundle_id" InstallerSigningTeam 2>/dev/null || true)
        fi
        stage_build
        ;;
    reinstall|uninstall)
        if [[ "$action" == uninstall && ! -e "$app" && ! -L "$app" ]]; then
            echo "Teleport Rewrite is already uninstalled."
            exit 0
        fi
        [[ -d "$app" && ! -L "$app" ]] || fail "No installed app. Use just install."
        [[ $(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist") == "$bundle_id" ]] ||
            fail "Unexpected app at $app"
        read_services
        if [[ $action == reinstall ||
              $(plutil -extract TeleportSupportsUninstall raw "$app/Contents/Info.plist" 2>/dev/null) != true ]]; then
            stage_build
        fi
        check_disconnected
        if [[ -n "$helper_job" ]] && ! failed_to_launch "$helper_job"; then sudo -v; fi
        osascript -e "if application id \"$bundle_id\" is running then tell application id \"$bundle_id\" to quit"
        if [[ $action == uninstall ]]; then
            uninstall
            exit 0
        fi
        mv "$app" "$stage/previous.app"
        ;;
    *) fail "Usage: $0 install|reinstall|uninstall" ;;
esac

mv "$stage/new.app" "$app"
if [[ $action == reinstall ]]; then
    # A failed job can refer to a deleted registration. Kickstart reuses that record.
    if failed_to_launch "$helper_job"; then
        # The helper can be set up on demand. Its approval must not block the menu or agent.
        renew_service "$helper" --repair-helper ||
            echo "Network helper setup is incomplete. Retry in Teleport Settings → Permissions." >&2
    elif [[ -n "$helper_job" ]]; then
        sudo launchctl kickstart -k "$helper"
    fi
    if failed_to_launch "$agent_job"; then
        renew_service "$agent" --repair-agent ||
            echo "The menu will retry agent registration. Check Teleport Settings → Connection." >&2
    elif [[ -n "$agent_job" ]]; then
        launchctl kickstart -k "$agent"
    fi
fi
open "$app"
