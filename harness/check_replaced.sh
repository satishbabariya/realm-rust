#!/usr/bin/env bash
# check_replaced.sh — prove the hybrid really runs the Rust for every ported unit.
#
# Usage: check_replaced.sh <trace_runner> <link-map> <ported_units.txt> <rust-staticlib>
#
# Two checks, both aimed at the false-green failure mode this project keeps meeting:
#
#  1. For every unit in the manifest, the C++ object (<basename>.o) must NOT appear
#     as an extracted archive member in the linker map. If it does, the C++ is in
#     the binary alongside the Rust, which definition is used depends on link order,
#     and a green diff-test may be testing the C++.
#  2. realm_rs_units_ported() (printed by the hybrid runner on stderr) must equal
#     the number of manifest entries, so the manifest and the crate cannot drift.
set -euo pipefail

runner=$1 map=$2 manifest=$3 rustlib=$4

if [ ! -f "$rustlib" ] || [ ! -f "$manifest" ]; then
  exit 0
fi
if [ ! -f "$map" ]; then
  echo "NO LINK MAP at $map — cannot prove the C++ was replaced" >&2
  exit 1
fi

bad=0
n=0
while IFS= read -r line; do
  u=${line%%#*}
  u=$(echo "$u" | tr -d '[:space:]')
  [ -z "$u" ] && continue
  n=$((n + 1))
  obj="$(basename "$u").o"
  # GNU ld:  librealm.a(foo.cpp.o)    ld64:  librealm.a[12](foo.cpp.o)
  if grep -qF "($obj)" "$map"; then
    printf '  C++ STILL LINKED %s (%s extracted from an archive)\n' "$u" "$obj"
    bad=1
  else
    printf '  rust %s\n' "$u"
  fi
done <"$manifest"

# The runner prints the probe only once it is actually running a trace.
tmp=$(mktemp -d)
got=$("$runner" "$(dirname "$0")/traces/smoke.trace" "$tmp/probe.realm" 2>&1 >/dev/null \
      | sed -n 's/^harness: rust units ported = //p' || true)
rm -f "$tmp/probe.realm" "$tmp/probe.realm.lock"
rm -rf "$tmp/probe.realm.management"
rmdir "$tmp" 2>/dev/null || true
if [ "$got" != "$n" ]; then
  echo "PROBE MISMATCH — ported_units.txt lists $n units, realm_rs_units_ported() says '$got'"
  bad=1
fi
exit $bad
