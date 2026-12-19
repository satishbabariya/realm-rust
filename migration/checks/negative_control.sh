#!/usr/bin/env bash
# negative_control.sh — prove the gate can see a specific mistake in a ported unit.
#
# Usage: negative_control.sh <rust-file> <python-literal-old> <python-literal-new>
#
# Applies one textual mutation to <rust-file>, runs `make diff-test`, restores the
# file (always, via trap), rebuilds the hybrid, and reports which traces FAILED.
# "caught" means at least one trace diverged. A control that is not caught is a
# coverage gap: write it down in JOURNAL.md, do not just delete the control.
set -euo pipefail

file=$1 old=$2 new=$3
root=$(cd "$(dirname "$0")/../.." && pwd)
backup=$(mktemp)
cp "$file" "$backup"
restore() {
  cp "$backup" "$file"
  rm -f "$backup"
  make -C "$root" hybrid >/dev/null 2>&1 || true
}
trap restore EXIT

python3 - "$file" "$old" "$new" <<'PY'
import sys
path, old, new = sys.argv[1:4]
s = open(path).read()
if s.count(old) != 1:
    sys.exit(f"mutation target must occur exactly once, found {s.count(old)}: {old!r}")
open(path, "w").write(s.replace(old, new))
PY

log=$(mktemp)
rc=0
make -C "$root" diff-test >"$log" 2>&1 || rc=$?
failed=$(sed -n 's/^  FAIL \(.*\)$/\1/p' "$log" | tr '\n' ' ')
if [ -n "$failed" ]; then
  echo "caught: $failed"
elif [ "$rc" -ne 0 ]; then
  # A crash or build failure stops diff-test before it prints FAIL. That still
  # counts as caught, but say so: it is a different signal from a byte diff.
  echo "caught (diff-test exited $rc without a FAIL line): $(grep -m1 -iE 'error|abort|signal|Error [0-9]' "$log" || tail -1 "$log")"
else
  echo "NOT CAUGHT"
fi
rm -f "$log"
