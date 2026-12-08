#!/usr/bin/env bash
# xraytun-next invariant checks
#
# Run these checks locally before committing and in CI. They catch sleeps used for synchronization,
# fallback paths, and fabricated data that could otherwise slip past a written policy.
#
# Usage: bash scripts/guard.sh          # Full output
#        bash scripts/guard.sh --quiet  # Print only the result
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
QUIET=0
[ "${1:-}" = "--quiet" ] && QUIET=1

violations=0
warnings=0

say() { [ "$QUIET" -eq 0 ] && printf '%s\n' "$*"; return 0; }
bad() { printf 'NOT OK  %s\n' "$*"; violations=$((violations + 1)); }
warn() { printf 'WARN    %s\n' "$*"; warnings=$((warnings + 1)); }
ok() { say "ok      $*"; }

# Strip comments and string literals before matching.
#
# Tests list forbidden names as data (e.g. ["retry","fallback"]). Matching those strings would
# cause false positives. Identifiers such as fn retry() and .retry() still match.
#
# Preserve newlines so grep -n reports the original line numbers.
strip_comments() {
  python3 - "$1" <<'PY'
import re, sys

src = open(sys.argv[1], encoding='utf-8', errors='replace').read()

# Tokenize in one pass. Successive substitutions can mistake the quotes and comma
# between adjacent strings for another string literal.
pattern = re.compile(
    r'''
      (?P<block> /\*.*?\*/ )
    | (?P<line> //[^\n]* )
    | (?P<raw>  r\#*"(?:\\.|[^"\\])*"\#* )
    | (?P<str>  "(?:\\.|[^"\\])*" )
    | (?P<chr>  '(?:\\.|[^'\\\n])*' )
    | (?P<tpl>  `(?:\\.|[^`\\])*` )
    ''',
    re.S | re.X,
)

# Preserve only the newlines. Later rules cannot reinterpret the removed text.
src = pattern.sub(lambda m: '\n' * m.group(0).count('\n'), src)
sys.stdout.write(src)
PY
}

scan_code() {
  local desc="$1" pattern="$2"
  shift 2
  local hits
  hits="$(for f in "$@"; do [ -f "$f" ] || continue; strip_comments "$f" | grep -nEi "$pattern" | sed "s|^|${f#$ROOT/}:|"; done)"
  if [ -n "$hits" ]; then
    bad "$desc"
    printf '%s\n' "$hits" | head -20 | sed 's/^/          /'
  else
    ok "$desc"
  fi
}

say "== xraytun-next guard =="

# I1: No timed waits
#
# Use a read loop for macOS Bash 3.2, which lacks mapfile. CI previously failed on macOS here.
CRATES=()
while IFS= read -r _f; do CRATES+=("$_f"); done < <(find "$ROOT/crates" -name '*.rs' -type f)
scan_code "I1: no sleep or polling (Rust)" \
  '\b(sleep|sleep_ms|usleep|nanosleep)\s*\(|\bpoll_interval\b|\bspin_loop\b' "${CRATES[@]}"
# I2: No automatic fallback
# Keep matching the original Chinese identifiers for "fall back", "last resort", and "downgrade".
legacy_fallback_terms="$(python3 -c 'print("\u56de\u843d|\u515c\u5e95|\u964d\u7ea7")')"
scan_code "I2: no fallback, retry or degradation (Rust)" \
  '\b(fn|let|mut)?\s*_?(fallback|fall_back|failover|backoff|retry|retries|retrying|reattempt)\b|'"$legacy_fallback_terms" "${CRATES[@]}"
# Unfinished code and skipped tests
if [ ${#CRATES[@]} -gt 0 ]; then
  hits="$(grep -nE 'todo!\(|unimplemented!\(|#\[ignore\]|TODO\(|FIXME' "${CRATES[@]}" 2>/dev/null | sed "s|$ROOT/||")"
  if [ -n "$hits" ]; then bad "Found todo!, unimplemented!, #[ignore] or FIXME"; printf '%s\n' "$hits" | head -20 | sed 's/^/          /'; else ok "No placeholders or skipped tests"; fi

  # An unwrap outside tests may panic. Warn so a reviewer can check legitimate cases such as poisoned locks.
  # Test modules conventionally start at the first #[cfg(test)] near the end of each file.
  # Report the locations as well as the count.
  n_unwrap="$(python3 - "${CRATES[@]}" <<'PY'
import re, sys
hits = []
for path in sys.argv[1:]:
    # Integration tests may unwrap: a panic fails the test.
    if '/tests/' in path:
        continue
    try:
        lines = open(path, encoding='utf-8', errors='replace').read().splitlines()
    except OSError:
        continue
    cut = len(lines)
    for i, ln in enumerate(lines):
        if re.match(r'\s*#\[cfg\(test\)\]', ln):
            cut = i
            break
    for i, ln in enumerate(lines[:cut], 1):
        if '.unwrap()' in ln:
            hits.append('%s:%d' % (path, i))
for h in hits[:20]:
    print(h)
print('COUNT=%d' % len(hits))
PY
)"
  n="$(printf '%s\n' "$n_unwrap" | sed -n 's/^COUNT=//p')"
  if [ "${n:-0}" -gt 0 ]; then
    warn "$n .unwrap() calls outside tests (check for unexpected panic paths)"
    printf '%s\n' "$n_unwrap" | grep -v '^COUNT=' | sed 's/^/          /'
  else
    ok "No .unwrap() calls outside tests"
  fi
fi

# I4: One-way dependencies
check_deps() {
  local crate="$1"; shift
  local allowed=" $* "
  local manifest="$ROOT/crates/$crate/Cargo.toml"
  [ -f "$manifest" ] || return 0
  # Check [dependencies] only. Tests can use arbitrary dev-dependencies.
  local deps
  # For xt-contract.workspace = true, read the crate name before the first dot.
  deps="$(awk '/^\[dependencies\]/{f=1;next} /^\[/{f=0} f && /^xt-[a-z-]+/{n=split($1,p,"."); if (n>0) print p[1]}' "$manifest")"
  local d
  for d in $deps; do
    case "$allowed" in
      *" $d "*) ;;
      *) bad "I4: $crate depends on $d, contrary to the layers in 00-CONTRACT-FREEZE.md section 2";;
    esac
  done
}
ALL="xt-contract xt-bus xt-state xt-settings xt-subs xt-xrayconf xt-ipc xt-nodes xt-stats xt-probe xt-datapath xt-helperproto"
check_deps xt-contract
check_deps xt-bus xt-contract
check_deps xt-state xt-contract
check_deps xt-settings xt-contract
check_deps xt-subs xt-contract
check_deps xt-xrayconf xt-contract
check_deps xt-ipc xt-contract
check_deps xt-nodes xt-contract xt-settings xt-subs xt-xrayconf
check_deps xt-stats xt-contract
check_deps xt-probe xt-contract xt-subs
check_deps xt-datapath xt-contract xt-bus xt-xrayconf
check_deps xt-daemon $ALL
check_deps xt-cli xt-contract xt-ipc
# macOS (S1/S2): helperd -> helperproto/macosnet -> contract. macosnet handles system calls only.
check_deps xt-helperproto xt-contract xt-ipc
check_deps xt-macosnet xt-contract
check_deps xt-helperd xt-contract xt-ipc xt-helperproto xt-macosnet
[ "$violations" -eq 0 ] && ok "I4: dependencies follow the layer table"

# Summary
say ""
say "Rust files: ${#CRATES[@]}"
say "Violations=$violations warnings=$warnings"
if [ "$violations" -gt 0 ]; then
  echo "GUARD FAILED"
  exit 1
fi
echo "GUARD PASSED"
