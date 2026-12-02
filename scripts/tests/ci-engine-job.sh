#!/usr/bin/env bash
# The engine's one test job still runs every command, and nothing in it is skipped or forgiven.
#
#   bash scripts/tests/ci-engine-job.sh [WORKFLOW]
#
# With no WORKFLOW it checks ci.yml, then breaks copies of it in one way at a time and requires each to be refused.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.." || exit 1
yml="${1:-.github/workflows/ci.yml}"
fails=0
fail() { echo "FAIL  $*" >&2; fails=$((fails + 1)); }

job="$(sed -n '/^  engine-tests:$/,/^  [a-z][a-z-]*:$/p' "$yml")"
grep -q '^  engine-hooks' "$yml" && fail "the hooks have a job of their own again"
grep -q 'continue-on-error' <<<"$job" && fail "a failure is forgiven"
[ "$(grep -c '^        id: ready$' <<<"$job")" -eq 1 ] || fail "no step says the job is ready"
first=1
while read -r command; do
    [ "$(grep -cxF "        run: $command" <<<"$job")" -eq 1 ] || fail "not run exactly once: $command"
    # A step after the first runs whatever happened to the ones before it.
    if [ "$first" -eq 0 ]; then
        grep -B1 -xF "        run: $command" <<<"$job" | grep -qxF \
            "        if: \${{ !cancelled() && steps.ready.outcome == 'success' }}" || fail "can be skipped: $command"
    fi
    first=0
done <<'COMMANDS'
cargo test -p captainsalvage --locked --lib --bins --tests
cargo test -p captainsalvage --locked --doc
cargo clippy -p captainsalvage --all-targets --locked --features test-hooks -- -D warnings
cargo test -p captainsalvage --locked --features test-hooks --test test_hooks
cargo test -p captainsalvage --locked --features test-hooks --lib
COMMANDS
verdict="$(sed -n '/^  ci:$/,$p' "$yml")"
grep -q '^    needs: .*engine-tests' <<<"$verdict" || fail "the verdict does not wait for the job"
grep -q 'engine-tests=\${{ needs.engine-tests.result }}' <<<"$verdict" || fail "the verdict does not judge the job"
[ "$fails" -eq 0 ] || exit 1
[ $# -eq 0 ] || exit 0

broken="$(mktemp)"
trap 'rm -f -- "$broken"' EXIT
tried=0
while IFS='|' read -r what edit; do
    sed "$edit" "$yml" >"$broken"
    cmp -s "$yml" "$broken" && { fail "this changed nothing: $what"; continue; }
    bash "${BASH_SOURCE[0]}" "$broken" >/dev/null 2>&1 && fail "accepted: $what"
    tried=$((tried + 1))
done <<'BREAKS'
the doc tests are gone|/run: cargo test .*--doc$/d
the hooks' own test is gone|/--test test_hooks$/d
the hooks' library tests are gone|/--features test-hooks --lib$/d
the hooks are not linted|/--features test-hooks -- -D warnings$/d
the engine is not tested|/--lib --bins --tests$/d
a step stops after a failure|s/!cancelled() && steps.ready/success() \&\& steps.ready/
a failure is forgiven|s/^        id: ready$/&\n        continue-on-error: true/
the verdict does not judge it|/'engine-tests=/d
BREAKS
[ "$fails" -eq 0 ] || exit 1
echo "the engine's job runs every command ($tried ways to break it are caught)"
