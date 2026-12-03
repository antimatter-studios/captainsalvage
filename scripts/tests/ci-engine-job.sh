#!/usr/bin/env bash
# The engine's one job runs the tests and repository checks, including after an earlier check fails.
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
grep -Eq '^  engine-(hooks|lint)(-gate)?:$' "$yml" && fail "the engine sets up Rust in its own lint or hooks job again"
for action in dtolnay/rust-toolchain Swatinem/rust-cache; do
    [ "$(grep -cF "uses: $action@" <<<"$job")" -eq 1 ] || fail "expected one $action in the engine job"
done
grep -q 'continue-on-error' <<<"$job" && fail "a failure is forgiven"
[ "$(grep -c '^        id: ready$' <<<"$job")" -eq 1 ] || fail "no step says the job is ready"
first=1
while read -r command; do
    [ "$(grep -cxF "        run: $command" <<<"$job")" -eq 1 ] || fail "not run exactly once: $command"
    # A step after the first runs whatever happened to the ones before it.
    if [ "$first" -eq 0 ]; then
        grep -B1 -xF "        run: $command" <<<"$job" | grep -xF \
            "        if: \${{ !cancelled() && steps.ready.outcome == 'success' }}" >/dev/null || fail "can be skipped: $command"
    fi
    first=0
done <<'COMMANDS'
python3 scripts/ci-measured.py eatmydata cargo test -p captainsalvage --locked --lib --bins --tests -- --skip a_test_program_does_not_wait_for_the_disk --skip journaling_a_read_costs_microseconds_not_a_disk_flush
bash scripts/run-named-tests.sh a_test_program_does_not_wait_for_the_disk journaling_a_read_costs_microseconds_not_a_disk_flush -- cargo test -p captainsalvage --locked --lib --bins --tests
cargo test -p captainsalvage --locked --doc
cargo clippy -p captainsalvage --all-targets --locked --features test-hooks -- -D warnings
eatmydata cargo test -p captainsalvage --locked --features test-hooks --test test_hooks -- --skip a_test_program_does_not_wait_for_the_disk --skip journaling_a_read_costs_microseconds_not_a_disk_flush
eatmydata cargo test -p captainsalvage --locked --features test-hooks --lib -- --skip a_test_program_does_not_wait_for_the_disk --skip journaling_a_read_costs_microseconds_not_a_disk_flush
COMMANDS
while read -r command; do
    [ "$(grep -cxF "        run: $command" <<<"$job")" -eq 1 ] || fail "not run exactly once: $command"
    grep -B1 -xF "        run: $command" <<<"$job" | grep -xF \
        "        if: \${{ !cancelled() && steps.rust.outcome == 'success' }}" >/dev/null || fail "can be skipped: $command"
done <<'COMMANDS'
cargo fmt --all --check
cargo clippy -p captainsalvage --all-targets --locked -- -D warnings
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
the hooks' own test is gone|/--test test_hooks --/d
the hooks' library tests are gone|/--features test-hooks --lib --/d
the default engine is not linted|/run: cargo clippy .* --locked -- -D warnings$/d
the engine is not checked for formatting|/run: cargo fmt --all --check$/d
the hooks are not linted|/--features test-hooks -- -D warnings$/d
the engine is not tested|/eatmydata.*--lib --bins --tests/d
a step stops after a failure|s/!cancelled() && steps.ready/success() \&\& steps.ready/
a failure is forgiven|s/^        id: ready$/&\n        continue-on-error: true/
the disk's own tests are gone|/run-named-tests/d
the disk's own tests run under eatmydata|s/run: bash scripts.run-named-tests/run: eatmydata bash scripts\/run-named-tests/
the disk's own tests may be missing|s/bash scripts.run-named-tests.sh .* -- cargo/cargo/
the verdict does not judge it|/'engine-tests=/d
BREAKS
[ "$fails" -eq 0 ] || exit 1
echo "the engine's job runs every command ($tried ways to break it are caught)"
