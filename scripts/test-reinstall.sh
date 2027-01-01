#!/bin/bash
# Use only the installer functions under test. Never run its startup or touch /Applications.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d /private/tmp/teleport-reinstall.XXXXXXXX)
trap '/bin/rm -rf "$work"' EXIT
sed -n -e '/^reinstall_app() {/,/^}/p' -e '/^failed_to_launch() {/,/^}/p' \
    -e '/^job_snapshot() {/,/^}/p' -e '/^check_recovery() {/,/^}/p' macos/install.sh >"$work/functions"
PATH=/nonexistent
source "$work/functions"
unset TP_SOCKET
app=fixture.app menu=verify agent=agent helper=helper receipt=receipt stage=stage
fail() { echo "$*" >&2; exit 1; }
inspect_installation() { installation=original team=; }
stage_build() { :; }
prepare_change() { agent_job=running helper_job=$before; }
swift() { echo swap; }
sudo() { "$@"; }
launchctl() {
    if [[ $1 == print ]]; then return "$2"; fi
    echo "restart $3"
    return "$kickstart"
}
open() { echo open; }
verify() {
    echo "$1"
    ((++calls))
    if [[ $calls == 1 ]]; then return "$first"; fi
    return "$second"
}

data_dir=$work helper_dir=$work filter_record=$work/filter
check_recovery
: >"$data_dir/kill-switch.json"
if (check_recovery) 2>/dev/null; then exit 1; fi

missing=$(job_snapshot 113)
[[ -z $missing ]]
if (job_snapshot 1) 2>/dev/null; then exit 1; fi

check() {
    local before=$1 first=$2 kickstart=$3 expected=$4 calls=0 log result=0 second=${6:-0}
    log=$(reinstall_app 2>/dev/null) || result=$?
    [[ $result == "$expected" && $log == "$5" ]] || fail "Unexpected reinstall result: $result, $log"
}

both=$'swap\nrestart helper\nrestart agent\n--finish-reinstall-with-helper'
check running 0 0 0 "$both"$'\nopen'
# kickstart succeeds but the helper never responds. Do not open or report success.
check running 1 0 1 "$both"
check running 0 1 1 "$both"
check running 75 0 0 "$both"$'\n--finish-reinstall-with-helper\nopen'
check running 75 0 1 "$both"$'\n--finish-reinstall-with-helper' 75
check '' 0 0 0 $'swap\nrestart agent\n--finish-reinstall\nopen'
check $'job state = spawn failed\nlast exit code = 78: EX_CONFIG' 0 0 0 \
    $'swap\nrestart agent\n--finish-reinstall-with-helper\nopen'
TP_SOCKET=isolated check running 0 0 1 ''
