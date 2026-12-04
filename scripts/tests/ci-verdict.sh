#!/usr/bin/env bash
# The CI job's verdict, what counts as documentation, and that ci.yml is wired to both.
#
#   bash scripts/tests/ci-verdict.sh
set -uo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root" || exit 1
sandbox="$(mktemp -d)"
trap 'rm -rf -- "$sandbox"' EXIT
fails=0
fail() { echo "FAIL  $*" >&2; fails=$((fails + 1)); }

# The jobs to judge: all of ci.yml's but the gates, `changes` and `ci` itself.
yml=.github/workflows/ci.yml
all="$(sed -n '/^jobs:/,$s/^  \([a-z][a-z-]*\):$/\1/p' "$yml")"
jobs="$(printf '%s\n' "$all" | grep -v -e '-gate$' -e '^changes$' -e '^ci$')"
[ "$(printf '%s\n' "$jobs" | wc -l)" -ge 4 ] || fail "ci.yml's jobs were not found"

# verdict WANT NAME CHANGES CODE [JOB RESULT | all RESULT]
verdict() {
    local want="$1" name="$2" changes="$3" code="$4" over="${5:-}" result="${6:-}" args=() job got=red
    for job in $jobs; do
        if [ "$over" = all ] || [ "$over" = "$job" ]; then args+=("$job=$result"); else args+=("$job=success"); fi
    done
    CHANGES="$changes" CODE="$code" bash scripts/ci-verdict.sh "${args[@]}" >/dev/null 2>&1 && got=green
    [ "$got" = "$want" ] || fail "$name: wanted $want, got $got"
}
verdict green "all green" success true
verdict green "documentation only" success false all skipped
for job in $jobs; do
    verdict red "$job failed" success true "$job" failure
    verdict red "$job cancelled" success true "$job" cancelled
    verdict red "$job skipped with code changed" success true "$job" skipped
    verdict red "$job failed, documentation only" success false "$job" failure
    verdict red "$job cancelled, documentation only" success false "$job" cancelled
    verdict red "$job has no result" success true "$job" ""
done
for changes in failure cancelled skipped ""; do
    verdict red "changes '$changes', every job skipped" "$changes" "" all skipped
    verdict red "changes '$changes' after saying false" "$changes" false all skipped
    verdict red "changes '$changes', every job green" "$changes" true
done
verdict red "changes said nothing" success "" all skipped
verdict red "changes said something else" success maybe all skipped
CHANGES=success CODE=false bash scripts/ci-verdict.sh >/dev/null 2>&1 && fail "no job at all was accepted"

# What counts as documentation. Each case is a pull request's merge commit.
repo="$sandbox/repo"
g() { git -C "$repo" -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false -c core.hooksPath=/dev/null "$@"; }
git init -q "$repo"
mkdir -p "$repo/src" "$repo/docs"
echo code >"$repo/src/a.rs"
echo doc >"$repo/docs/a.md"
echo mit >"$repo/LICENSE"
g add -A && g commit -qm base
g branch -M base
# answer WANT NAME: run CHANGE (a shell function) on a branch, merge it, ask.
answer() {
    local want="$1" name="$2" change="$3" got
    g checkout -q -B base base
    g checkout -q -B pr base
    (cd "$repo" && "$change")
    g add -A
    g commit -q --allow-empty -m change
    g checkout -q --detach base
    g merge -q --no-ff -m merge pr
    got="$(cd "$repo" && bash "$root/scripts/ci-changes.sh" pull_request 2>/dev/null)"
    [ "$got" = "code=$want" ] || fail "$name: wanted code=$want, got $got"
}
docs() { echo x >>docs/a.md; mkdir -p media .github; echo x >media/a.png; echo x >>LICENSE; echo x >.github/b.md; }
mixed() { docs; echo x >>src/a.rs; }
odd() { printf x >$'docs/n\nm.md'; }
renamed() { mv src/a.rs src/a.md; }
removed() { rm src/a.rs; }
nested() { echo x >src/LICENSE; }
media_elsewhere() { mkdir -p src/media; echo x >src/media/a.png; }
upper() { echo x >docs/b.MD; }
answer false "documentation" docs
answer false "a name with a line break" odd
answer true "documentation and code" mixed
answer true "code renamed to .md" renamed
answer true "code removed" removed
answer true "a LICENSE below the root" nested
answer true "a media folder below the root" media_elsewhere
answer true "another extension" upper
answer true "nothing changed" true
answer false "documentation, before the cannot-tell cases" docs
tell() { (cd "$1" && bash "$root/scripts/ci-changes.sh" ${2:+"$2"} 2>/dev/null); }
[ "$(tell "$repo" push)" = code=true ] || fail "a push was called documentation"
[ "$(tell "$repo" '')" = code=true ] || fail "no event was called documentation"
g checkout -q pr
[ "$(tell "$repo" pull_request)" = code=true ] || fail "a checkout that is no merge commit was judged"
[ "$(tell "$sandbox" pull_request)" = code=true ] || fail "a folder that is no repository was judged"
git clone -q --depth 1 "file://$repo" "$sandbox/shallow"
[ "$(tell "$sandbox/shallow" pull_request)" = code=true ] || fail "a checkout without its parents was judged"

# The wiring. `job NAME` is that job's own lines, without comments.
# Drain piped input so a match cannot fail the writer under pipefail.
job() { awk -v j="  $1:" '/^  [a-z][a-z-]*:$/ { on = ($0 == j) } on' "$yml" | grep -v '^ *#'; }
awk '/^  pull_request:/ { on = 1; next } /^  [a-z]/ || /^[a-z]/ { on = 0 } on' "$yml" | grep paths >/dev/null &&
    fail "pull_request filters paths, so CI does not report on every pull request"
needs="$(job ci | sed -n 's/^    needs: \[\(.*\)\]$/\1/p' | tr -d ' ')"
gate_needs="$(job ci-gate | sed -n 's/^    needs: \[\(.*\)\]$/\1/p' | tr -d ' ')"
for name in $jobs changes; do
    case ",$needs," in *",$name,"*) ;; *) fail "ci does not wait for $name" ;; esac
    case ",$gate_needs," in *",$name,"*) ;; *) fail "ci-gate does not wait for $name" ;; esac
done
for name in $jobs; do
    job ci | grep -F "'$name=\${{ needs.$name.result }}'" >/dev/null || fail "ci does not judge $name"
    job "$name" | grep -x "    needs: $name-gate" >/dev/null || fail "$name does not wait for its gate alone"
    job "$name" | grep '^    if:' >/dev/null && fail "$name has a condition of its own"
    job "$name-gate" | grep -x '    needs: changes' >/dev/null || fail "$name-gate does not wait for changes"
    job "$name-gate" | grep -xF "    if: needs.changes.outputs.code != 'false'" >/dev/null || fail "$name-gate does not ask changes"
done
# ci and ci-gate run whatever the jobs before them did. The one condition allowed beside always() is the
# draft guard (owner, 2026-12-04): it is false only for a draft pull request, so it skips the whole run,
# never one leg of a ready one.
draft_guard="(github.event_name != 'pull_request' || !github.event.pull_request.draft)"
for name in ci ci-gate; do
    job "$name" | grep -xF -e '    if: always()' -e "    if: $draft_guard && always()" >/dev/null || fail "$name does not always run"
done
job ci | grep -F "CHANGES: \${{ needs.changes.result }}" >/dev/null || fail "ci does not judge changes"
job ci | grep -F "CODE: \${{ needs.changes.outputs.code }}" >/dev/null || fail "ci is not told what changes said"

[ "$fails" = 0 ] || exit 1
echo "ci-verdict: all checks passed"
