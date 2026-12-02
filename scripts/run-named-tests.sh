#!/usr/bin/env bash
# Run the tests with these names, and fail when one of them did not run: cargo passes when a name matches nothing.
#
#   scripts/run-named-tests.sh NAME... -- COMMAND...
#
# The command gets the names as its test filters, after a `--`.
set -uo pipefail
names=()
while [ $# -gt 0 ] && [ "$1" != "--" ]; do names+=("$1"); shift; done
[ "${#names[@]}" -gt 0 ] && [ $# -gt 1 ] || { echo "usage: run-named-tests.sh NAME... -- COMMAND..." >&2; exit 2; }
shift
log="$(mktemp)"
trap 'rm -f -- "$log"' EXIT
"$@" -- "${names[@]}" 2>&1 | tee "$log"
rc=${PIPESTATUS[0]}
for name in "${names[@]}"; do
    grep -qE "^test ([A-Za-z0-9_]+::)*$name \.\.\. ok$" "$log" || { echo "FAIL  no test called $name passed" >&2; [ "$rc" -ne 0 ] || rc=1; }
done
exit "$rc"
