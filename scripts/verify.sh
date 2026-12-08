#!/usr/bin/env bash
# xraytun-next acceptance checks
#
# Keep the commands, exit codes and final results together so missing or failed steps are visible.
#
# Usage:
#   bash scripts/verify.sh          # All checks, including the real-Xray integration stage
#   bash scripts/verify.sh --fast   # Skip the separate end-to-end stage
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FAST=0
[ "${1:-}" = "--fast" ] && FAST=1

# Look up the toolchain and Xray using an environment override, a local development directory,
# then the system default. Avoid machine-specific absolute paths.
export RUSTUP_HOME="${RUSTUP_HOME:-$( [ -d "$ROOT/../.rustup" ] && echo "$ROOT/../.rustup" || echo "$HOME/.rustup" )}"
export CARGO_HOME="${CARGO_HOME:-$( [ -d "$ROOT/../.cargo" ] && echo "$ROOT/../.cargo" || echo "$HOME/.cargo" )}"
export PATH="$CARGO_HOME/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

resolve_xray() {
  if [ -n "${XT_XRAY_BIN:-}" ]; then printf '%s' "$XT_XRAY_BIN"; return; fi
  if [ -x "$ROOT/../.scratch/bin/xray" ]; then printf '%s' "$ROOT/../.scratch/bin/xray"; return; fi
  command -v xray 2>/dev/null || printf ''
}
export XT_XRAY_BIN="$(resolve_xray)"

declare -a NAMES=()
declare -a RESULTS=()
overall=0

run_stage() {
  local name="$1"; shift
  printf '\n=== %s ===\n$ %s\n' "$name" "$*"
  if "$@"; then
    NAMES+=("$name"); RESULTS+=("PASS")
  else
    local rc=$?
    NAMES+=("$name"); RESULTS+=("FAIL(rc=$rc)")
    overall=1
  fi
}

cd "$ROOT"

run_stage "guard (Rust)" bash scripts/guard.sh
run_stage "clippy (--workspace --all-targets -D warnings)" \
  cargo clippy --workspace --all-targets -- -D warnings
run_stage "cargo test (workspace)" cargo test --workspace

if [ "$FAST" -eq 0 ]; then
  if [ -x "$XT_XRAY_BIN" ]; then
    run_stage "E2E: real Xray process and data transfer (e2e_real_xray)" \
      cargo test -p xt-daemon --test e2e_real_xray -- --nocapture
  else
    NAMES+=("E2E: real Xray process and data transfer"); RESULTS+=("SKIP(missing $XT_XRAY_BIN)")
  fi

fi

printf '\n================ Acceptance summary ================\n'
for i in "${!NAMES[@]}"; do
  printf '%-10s %s\n' "${RESULTS[$i]}" "${NAMES[$i]}"
done
printf '==========================================\n'
if [ "$overall" -eq 0 ]; then
  echo "All checks passed"
else
  echo "Some checks failed"
fi
exit "$overall"
