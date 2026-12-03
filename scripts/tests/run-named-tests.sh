#!/usr/bin/env bash
# scripts/run-named-tests.sh fails when a named test is missing, ignored or failing, and passes when each passed.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.." || exit 1
fails=0
case_is() {
    local want=$1 what=$2 output=$3 status=$4 rc
    OUTPUT="$output" STATUS="$status" bash scripts/run-named-tests.sh one two -- \
        bash -c 'printf "%b" "$OUTPUT"; exit "$STATUS"' >/dev/null 2>&1
    rc=$?
    [ "$rc" -eq "$want" ] || { echo "FAIL  $what: exit $rc, want $want" >&2; fails=$((fails + 1)); }
}
case_is 0 "both passed" 'test one ... ok\ntest a::b::two ... ok\n' 0
case_is 1 "one is missing" 'test one ... ok\n' 0
case_is 1 "none ran" 'running 0 tests\n' 0
case_is 1 "one is ignored" 'test one ... ok\ntest two ... ignored\n' 0
case_is 1 "a longer name is not it" 'test one ... ok\ntest two_more ... ok\n' 0
case_is 101 "the command's own failure is kept" 'test one ... ok\ntest two ... FAILED\n' 101
case_is 7 "a failure after both passed is kept" 'test one ... ok\ntest two ... ok\n' 7
[ "$fails" -eq 0 ] || exit 1
echo "run-named-tests: all checks passed"
