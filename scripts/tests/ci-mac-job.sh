#!/usr/bin/env bash
# ci.yml asks for one Mac, and that job runs every check the two Mac jobs ran, whatever happened to the one before.
#
#   bash scripts/tests/ci-mac-job.sh [WORKFLOW]
#
# With no WORKFLOW it checks ci.yml, then breaks copies of it in one way at a time and requires each to be refused.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.." || exit 1
yml="${1:-.github/workflows/ci.yml}"
fails=0
fail() { echo "FAIL  $*" >&2; fails=$((fails + 1)); }

[ "$(grep -c 'runner-gate pick macos' "$yml")" -eq 1 ] || fail "not exactly one job asks for a Mac"
# Match a Mac runner label without matching a gate expression.
grep -qE '^    runs-on: (macos|\[[^]]*macos)' "$yml" && fail "a job asks for a Mac without the gate"
job="$(sed -n '/^  app:$/,/^  [a-z][a-z-]*:$/p' "$yml")"
grep -q 'continue-on-error' <<<"$job" && fail "a failure is forgiven"
[ "$(grep -c '^        id: ready$' <<<"$job")" -eq 1 ] || fail "no step says the job is ready"
grep -q 'components: clippy, llvm-tools-preview$' <<<"$job" || fail "clippy or the coverage tools are not installed"
grep -q 'tool: cargo-llvm-cov@' <<<"$job" || fail "cargo-llvm-cov is not installed"
while IFS='|' read -r name command; do
    step="$(awk -v want="      - name: $name" '$0 == want { on = 1; print; next } on && /^      (- |#)/ { exit } on' <<<"$job")"
    [ -n "$step" ] || { fail "no step: $name"; continue; }
    grep -qF -- "$command" <<<"$step" || fail "'$name' does not run: $command"
    grep -qxF "        if: \${{ !cancelled() && steps.ready.outcome == 'success' }}" <<<"$step" || fail "can be skipped: $name"
done <<'CHECKS'
test the release tools|python3 scripts/test_release.py
test the release tools|python3 scripts/test_upload_build.py
test the release tools|bash scripts/test_changelog_fragment.sh
test the release tools|bash scripts/test_create_release.sh
test the release tools|bash scripts/test_tag_kind.sh
test the release tools|python3 scripts/test_run_window_tests.py
the Finder extension type checks|swiftc -typecheck -parse-as-library -application-extension macos/finder/Extension.swift
lint the app, and the engine on macOS|cargo clippy --workspace --all-targets --locked -- -D warnings
lint the app with the test hooks|cargo clippy -p captain-salvage --all-targets --locked --features test-hooks -- -D warnings
the normal app holds no test hook|scripts/check-test-hooks.sh absent target/debug/captain-salvage
the test-hooks app holds the test hooks|scripts/build-test-app.sh --debug
the test-hooks app holds the test hooks|scripts/check-test-hooks.sh present target/debug/captain-salvage
install ffmpeg, so the tests that need it run instead of being skipped|brew install ffmpeg
the coverage gate itself is tested|python3 scripts/test_coverage.py
coverage is not under the baseline|python3 scripts/coverage.py check
coverage is not under the baseline|SALVAGE_EMPTY_IMAGE:
coverage is not under the baseline|SALVAGE_NTFS_IMAGE:
the window tests|timeout-minutes:
the window tests|bash tests/window/make_arctest.sh
the window tests|python3 scripts/run-window-tests.py "target/debug/bundle/macos/Captain Salvage.app/Contents/MacOS/captain-salvage"
CHECKS
verdict="$(sed -n '/^  ci:$/,$p' "$yml")"
grep -q '^    needs: .*[ ,[]app[],]' <<<"$verdict" || fail "the verdict does not wait for the job"
grep -qF "app=\${{ needs.app.result }}" <<<"$verdict" || fail "the verdict does not judge the job"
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
coverage is not checked|/scripts\/coverage.py check/d
the coverage gate is not tested|/test_coverage.py/d
the app is not linted|/cargo clippy --workspace/d
the hooks build is not linted|/features test-hooks -- -D/d
the normal app is not checked|/check-test-hooks.sh absent/d
the hooks app is not checked|/check-test-hooks.sh present/d
the Finder extension is not checked|/swiftc -typecheck/d
the window tests are gone|/python3 scripts.run-window-tests.py/d
the window tests' runner is not tested|/test_run_window_tests.py/d
the window tests have no time limit|/timeout-minutes: 50/d
the window tests' images are not made|/SALVAGE_NTFS_IMAGE/d
a release test is gone|/test_tag_kind.sh/d
ffmpeg is not installed|/brew install ffmpeg/d
a check stops after a failure|s/!cancelled() && steps.ready/success() \&\& steps.ready/
a failure is forgiven|s/^        id: ready$/&\n        continue-on-error: true/
a second job asks for a Mac|s/runner-gate pick linux-x64$/runner-gate pick macos-arm64/
a job asks for a Mac by name|s/^    runs-on: antimatter-vps-gate/    runs-on: macos-15/
the coverage tools are not installed|s/clippy, llvm-tools-preview/clippy/
the verdict does not judge it|/'app=/d
BREAKS
[ "$fails" -eq 0 ] || exit 1
echo "one Mac job runs every check ($tried ways to break it are caught)"
