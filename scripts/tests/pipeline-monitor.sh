#!/usr/bin/env bash
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
sandbox="$(mktemp -d)"
trap 'rm -rf "$sandbox"' EXIT
export HOME="$sandbox/home"
export PIPELINE_MONITOR_STATE="$sandbox/state"
export PIPELINE_MONITOR_PROJECTS_DIR="$sandbox/projects"
export PIPELINE_MONITOR_SETTLE=1
export MONITOR_FIXTURES="$sandbox"
export PATH="$sandbox/bin:$PATH"
mkdir -p "$sandbox/bin" "$HOME/.config/chore" "$HOME/.codex-work" "$PIPELINE_MONITOR_STATE"
printf '%s\n' '{"work":{"type":"codex","directory":"~/.codex-work"}}' > "$HOME/.config/chore/agent-profiles.json"

cat > "$sandbox/bin/git" <<'STUB'
#!/usr/bin/env bash
case "$3" in
    fetch) exit 0 ;;
    show)
        [ "${MONITOR_ROSTER_ERROR:-0}" = 0 ] || exit 1
        if [ "${MONITOR_STACK_SCENARIOS:-0}" = 1 ]; then
            printf '%s\n' 'CONSTELLATION_REPOSITORIES=(stacked:o/stacked pending:o/pending refused:o/refused moved:o/moved noclone:o/noclone queue-noclone:o/queue-noclone)'
        elif [ "${MONITOR_MERGE_SCENARIOS:-0}" = 1 ]; then
            printf '%s\n' 'CONSTELLATION_REPOSITORIES=(queue:o/queue denied:o/denied direct:o/direct protected:o/protected captainsalvage:antimatter-studios/captainsalvage)'
        else
            printf '%s\n' 'CONSTELLATION_REPOSITORIES=(error:o/error held:o/held conflict:o/conflict issue:o/issue healthy:o/healthy)'
        fi ;;
    rev-parse) exit 1 ;;
    *) exit 99 ;;
esac
STUB

cat > "$sandbox/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -eu
if [ "$1" = issue ]; then
    printf '%s\n' CLOSED
    exit
fi
if [ "$1 $2" = 'stack merge' ]; then
    test "$3 $4 $5" = '7 --yes --squash'
    project="${PWD##*/}"
    test "$PWD" = "$PIPELINE_MONITOR_PROJECTS_DIR/$project"
    printf '%s\n' "stack-merge $project" >> "$MONITOR_FIXTURES/mutations"
    case "$project" in
        stacked) printf '%s\n' 'Merged 1 pull request into trunk' ;;
        pending) printf '%s\n' 'Merge is still in progress. Check the pull requests on GitHub.' ;;
        refused) printf '%s\n' 'required status check "ci" is expected' >&2; exit 1 ;;
        *) exit 99 ;;
    esac
    exit
fi
case "$2" in
    repos/o/*/pulls/7)
        project="${2#repos/o/}"; project="${project%/pulls/7}"
        case "$4" in
            .head.sha) if [ "$project" = moved ]; then echo newer-head; else echo checked-head; fi ;;
            .merged) if [ "$project" = stacked ]; then echo true; else echo false; fi ;;
            *) exit 99 ;;
        esac
        exit ;;
esac
if [ "$2 $3" = 'graphql -f' ] && [ "$6" = 'id=stack-7' ]; then
    printf '%s\n' enqueue-stack >> "$MONITOR_FIXTURES/mutations"
    printf '%s\n' 'gh: Pull request is part of a stack and cannot be enqueued on its own' >&2
    exit 1
fi
if [ "$2 $3" = 'graphql -f' ]; then
    case "$4" in *'expectedHeadOid: $head'*) ;; *) exit 99 ;; esac
    test "$5 $6 $7 $8" = '-f id=fixture-7 -f head=checked-head'
    printf '%s\n' enqueue >> "$MONITOR_FIXTURES/mutations"
    printf '%s\n' '{"data":{"enqueuePullRequest":{"mergeQueueEntry":{"id":"entry"}}}}'
    exit
fi
if [ "$2 $3" = '--method PUT' ]; then
    test "$5 $6 $7 $8" = '-f sha=checked-head -f merge_method=squash'
    printf '%s\n' "$4" >> "$MONITOR_FIXTURES/mutations"
    case "$4" in
        repos/o/denied/pulls/7/merge) printf '%s\n' 'head changed (HTTP 409)' >&2; exit 1 ;;
        repos/o/direct/pulls/7/merge) printf '%s\n' '{"merged":true}'; exit ;;
        repos/o/stacked/pulls/7/merge|repos/o/pending/pulls/7/merge|repos/o/refused/pulls/7/merge|\
        repos/o/moved/pulls/7/merge|repos/o/noclone/pulls/7/merge)
            printf '%s\n' 'gh: Merging stacked PRs via this endpoint is not supported. Use the asynchronous merge endpoint instead. (HTTP 405)' >&2
            exit 1 ;;
        *) exit 99 ;;
    esac
fi
test "$1 $2 $3" = 'api graphql --paginate'
project="${!#}"; project="${project#name=}"
printf '%s\n' "$project" >> "$MONITOR_FIXTURES/queries"
case "$project" in
    queue|denied|direct|protected|captainsalvage|stacked|pending|refused|moved|noclone|queue-noclone)
        jq -cn --arg project "$project" '
          {id:"fixture-7", number:7, title:"Fixture", url:"fixture/pr/7",
           headRefName:"change", headRefOid:"checked-head", baseRefName:"trunk",
           mergeable:"MERGEABLE", mergeStateStatus:"CLEAN", reviewDecision:null,
           isInMergeQueue:false, isMergeQueueEnabled:($project | IN("queue", "queue-noclone")), autoMergeRequest:null,
           isDraft:false, author:{login:"christhomas"}, additions:1, deletions:0, labels:{nodes:[]},
           commits:{nodes:[{commit:{oid:"checked-head",statusCheckRollup:{state:"SUCCESS",
             contexts:{nodes:[{__typename:"CheckRun",name:"ci",status:"COMPLETED",conclusion:"SUCCESS"}]}}}}]}} as $pr |
          ($pr | .id = "fixture-8" | .number = 8) as $next |
          (if $project == "queue" then [$pr,$next]
           elif $project == "captainsalvage" then [$pr, ($next | .headRefName = "release/v1.2.3")]
           elif $project == "protected" then [
             ($pr | .isInMergeQueue = true | .mergeable = "CONFLICTING"),
             ($pr | .autoMergeRequest = {enabledAt:"now"}),
             ($pr | .baseRefName = "stack-base"),
             ($pr | .isDraft = true),
             ($pr | .author.login = "external"),
             ($pr | .labels.nodes = [{name:"on-hold"}]),
             ($pr | .mergeStateStatus = "BEHIND"),
             ($pr | .reviewDecision = "REVIEW_REQUIRED"),
             ($pr | .headRefOid = "stale"),
             ($pr | .commits.nodes[0].commit.statusCheckRollup = null),
             ($pr | .commits.nodes[0].commit.statusCheckRollup.state = "PENDING"),
             ($pr | .commits.nodes[0].commit.statusCheckRollup.contexts.nodes[0].status = "IN_PROGRESS")
           ] | to_entries | map(.value + {number:(.key + 7)})
           elif $project == "queue-noclone" then [($pr | .id = "stack-7")]
           else [$pr] end) as $prs |
          {data:{repository:{defaultBranchRef:{name:"trunk"},pullRequests:{totalCount:($prs|length),nodes:$prs}}}}' ;;
    error) printf '%s\n' '{"data":{"repository":null},"errors":[{"message":"test permission error"}]}' ;;
    held|conflict|healthy)
        # Repositories other than Captain Salvage are asked for their issues even while a PR is open.
        case "$5" in *'issues(states: OPEN'*) printf '%s\n' '{"data":{"repository":{"issues":{"nodes":[]}}}}'; exit ;; esac
        status=CONFLICTING
        label='[]'
        case "$project" in
            held) label='[{"name":"on-hold"}]' ;;
            healthy) status=MERGEABLE ;;
        esac
        jq -cn --arg status "$status" --argjson labels "$label" '{data:{repository:{pullRequests:{totalCount:1,nodes:[{
            number:7, title:"Fixture PR", url:"fixture/pr/7", headRefName:"repair", baseRefName:"stack-base",
            mergeable:$status, author:{login:"christhomas"}, additions:1, deletions:0, labels:{nodes:$labels}, commits:{nodes:[{commit:{oid:"original-head"}}]}
        }]}}}}' ;;
    issue)
        case "$5" in
            *pullRequests*)
                if [ ! -f "$MONITOR_FIXTURES/retried" ]; then
                    : > "$MONITOR_FIXTURES/retried"
                    printf '%s\n' 'HTTP 503: unavailable' >&2
                    exit 1
                fi
                printf '%s\n' '{"data":{"repository":{"pullRequests":{"totalCount":0,"nodes":[]}}}}' ;;
            *)
                printf '%s\n' '{"data":{"repository":{"issues":{"nodes":[{"number":1,"labels":{"nodes":[]},"issueDependenciesSummary":{"blockedBy":1}}]}}}}'
                printf '%s\n' '{"data":{"repository":{"issues":{"nodes":[{"number":2,"title":"Repair","url":"fixture/issues/2","body":"blocked by #1","labels":{"nodes":[]}}]}}}}' ;;
        esac ;;
    *) exit 99 ;;
esac
STUB

cat > "$sandbox/bin/chore" <<'STUB'
#!/usr/bin/env bash
set -eu
if [ "$*" = 'global.ssh.github' ]; then exit 0; fi
test "$*" = 'global:agents:next --effort medium'
printf '%s\n' "$*" >> "$MONITOR_FIXTURES/selections"
printf '%s\n' '{"type":"codex","account":"codex-work","effort":"high","warning":"fixture account warning"}'
STUB

cat > "$sandbox/bin/codex" <<'STUB'
#!/usr/bin/env bash
set -eu
test "$CODEX_HOME" = "$HOME/.codex-work"
test "$PWD" = "$PIPELINE_MONITOR_PROJECTS_DIR/worktrees/${PWD##*/}"
case "$*" in *'model_reasoning_effort="high"'*) ;; *) exit 99 ;; esac
printf '%s\n' "${!#}" > "$MONITOR_FIXTURES/${PWD##*/}.prompt"
case "${PWD##*/}" in
    conflict) exit 4 ;;
    issue)
        sleep 2
        printf '%s\n' 'PIPELINE_RESULT: not a final report' >&2
        printf '%s\n' 'PIPELINE_RESULT: pushed PR #9 at fixture-head; validation passed' ;;
esac
STUB

cat > "$sandbox/bin/ssh" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' 'fixture ssh'
STUB
chmod +x "$sandbox/bin/"*

check() {
    if ! grep -Fq -- "$1" "$2"; then
        printf 'FAIL: missing [%s] in %s\n' "$1" "$2" >&2
        cat "$2" >&2
        exit 1
    fi
    printf 'ok — %s\n' "$1"
}

status=0
/bin/bash "$REPO/scripts/pipeline-monitor" --dry-run > "$sandbox/dry" 2>&1 || status=$?
test "$status" = 1
test ! -e "$sandbox/selections"
test "$(grep -c '^issue$' "$sandbox/queries")" = 3
check 'could not list pull requests' "$sandbox/dry"
check 'test permission error' "$sandbox/dry"
check '1 on hold' "$sandbox/dry"
check 'would start a medium-effort worker for PR #7 (conflicts)' "$sandbox/dry"
check 'would start a medium-effort worker for issue #2' "$sandbox/dry"
check '5 of 5 repositories have an outcome' "$sandbox/dry"

status=0
/bin/bash "$REPO/scripts/pipeline-monitor" > "$sandbox/live" 2>&1 || status=$?
test "$status" = 1
test "$(wc -l < "$sandbox/selections" | tr -d ' ')" = 2
check 'fixture account warning' "$sandbox/live"
check 'worker exited within 1s' "$sandbox/live"
check 'worker started — issue #2, try 1 of 5, codex-work' "$sandbox/live"
check '1 worker(s) started, 2 dispatch(es) failed, 2 skipped' "$sandbox/live"
check 'branch repair into stack-base' "$sandbox/conflict.prompt"
check 'fast-forward it' "$sandbox/conflict.prompt"
check 'Being behind the base is not a blocker' "$sandbox/conflict.prompt"
check 'explicit verified remote SHA' "$sandbox/conflict.prompt"
check 'existing branch explicitly linked to this issue' "$sandbox/issue.prompt"
check "Open a non-draft pull request on top of the repository's one stack" "$sandbox/issue.prompt"

(
    flock -n 9
    /bin/bash "$REPO/scripts/pipeline-monitor" > "$sandbox/locked" 2>&1
) 9>"$PIPELINE_MONITOR_STATE/sweep.all.lock"
check 'another sweep holds the dispatch lock' "$sandbox/locked"

run="$(sed -n '2p' "$PIPELINE_MONITOR_STATE/issue.pid")"
for ((attempt=0; attempt<100; attempt++)); do
    if [ -f "$PIPELINE_MONITOR_STATE/$run/exit" ]; then break; fi
    sleep 0.05
done
test "$(cat "$PIPELINE_MONITOR_STATE/$run/exit")" = 0
printf '%s\n' 999999 > "$PIPELINE_MONITOR_STATE/legacy.pid"
printf '%s\n' 'tokens used' '12,034' 'PR: none | head SHA: none | outcome: blocked' > "$PIPELINE_MONITOR_STATE/legacy.log"
printf '%s\n' "$$" > "$PIPELINE_MONITOR_STATE/running.pid"
calls="$(wc -l < "$sandbox/queries")"
/bin/bash "$REPO/scripts/pipeline-monitor" --results > "$sandbox/results"
test "$(wc -l < "$sandbox/queries")" = "$calls"
check 'worker result — pushed PR #9 at fixture-head; validation passed (exit 0;' "$sandbox/results"
check 'no result — worker stopped without a report (exit 4;' "$sandbox/results"
check 'worker result — PR: none | head SHA: none | outcome: blocked (exit not recorded;' "$sandbox/results"
check 'worker running —' "$sandbox/results"
if grep -Fq 'not a final report' "$sandbox/results"; then exit 1; fi
test ! -e "$PIPELINE_MONITOR_STATE/$run/reported"
check 'End with a single plain-text line starting exactly with PIPELINE_RESULT:' "$sandbox/issue.prompt"

status=0
MONITOR_ROSTER_ERROR=1 /bin/bash "$REPO/scripts/pipeline-monitor" > "$sandbox/collected" 2>&1 || status=$?
test "$status" = 2
check 'worker result — pushed PR #9' "$sandbox/collected"
check 'no result — worker stopped without a report (exit 4;' "$sandbox/collected"
test -e "$PIPELINE_MONITOR_STATE/$run/reported"
status=0
MONITOR_ROSTER_ERROR=1 /bin/bash "$REPO/scripts/pipeline-monitor" > "$sandbox/repeated" 2>&1 || status=$?
test "$status" = 2
if grep -Eq 'worker result —|no result —' "$sandbox/repeated"; then exit 1; fi
test "$(wc -l < "$sandbox/selections" | tr -d ' ')" = 2
printf '%s\n' 'ok — completed results are collected once without a GitHub lookup'

export MONITOR_MERGE_SCENARIOS=1
/bin/bash "$REPO/scripts/pipeline-monitor" --mode merge --dry-run > "$sandbox/merge-dry" 2>&1
test ! -e "$sandbox/mutations"
check 'would queue PR #7' "$sandbox/merge-dry"
check 'would squash-merge PR #7' "$sandbox/merge-dry"
check '2 queued or on auto-merge' "$sandbox/merge-dry"
check 'waiting on Captain Salvage release line' "$sandbox/merge-dry"
test "$(grep -c 'would .* PR #' "$sandbox/merge-dry")" = 3

status=0
/bin/bash "$REPO/scripts/pipeline-monitor" --mode merge > "$sandbox/merge-live" 2>&1 || status=$?
test "$status" = 1
check 'queued — PR #7' "$sandbox/merge-live"
check 'merge failed — could not squash-merge PR #7 (fixture/pr/7): head changed (HTTP 409)' "$sandbox/merge-live"
check 'merged — PR #7' "$sandbox/merge-live"
check '1 queued, 1 merged, 1 merge(s) failed' "$sandbox/merge-live"
test "$(cat "$sandbox/mutations")" = "$(printf '%s\n' enqueue repos/o/denied/pulls/7/merge repos/o/direct/pulls/7/merge)"
test "$(wc -l < "$sandbox/selections" | tr -d ' ')" = 2

# A stacked PR in a repository without a merge queue: GitHub refuses the merge endpoint, so the
# monitor merges it with `gh stack merge` from the local clone.
export MONITOR_STACK_SCENARIOS=1
mkdir -p "$PIPELINE_MONITOR_PROJECTS_DIR"/{stacked,pending,refused,moved}
rm "$sandbox/mutations"
status=0
/bin/bash "$REPO/scripts/pipeline-monitor" --mode merge > "$sandbox/stack-live" 2>&1 || status=$?
test "$status" = 1
check 'merged — PR #7 (fixture/pr/7) through the stack' "$sandbox/stack-live"
check 'queued — PR #7 (fixture/pr/7) through the stack; GitHub is still merging it' "$sandbox/stack-live"
check 'gh stack merge: required status check "ci" is expected' "$sandbox/stack-live"
check 'gh stack merge skipped: expected head checked-head, GitHub reports newer-head' "$sandbox/stack-live"
check "gh stack merge skipped: no local clone at $PIPELINE_MONITOR_PROJECTS_DIR/noclone (set PIPELINE_MONITOR_PROJECTS_DIR)" "$sandbox/stack-live"
check "gh stack merge skipped: no local clone at $PIPELINE_MONITOR_PROJECTS_DIR/queue-noclone (set PIPELINE_MONITOR_PROJECTS_DIR)" "$sandbox/stack-live"
check '1 queued, 1 merged, 4 merge(s) failed' "$sandbox/stack-live"
test "$(cat "$sandbox/mutations")" = "$(printf '%s\n' \
    repos/o/stacked/pulls/7/merge 'stack-merge stacked' \
    repos/o/pending/pulls/7/merge 'stack-merge pending' \
    repos/o/refused/pulls/7/merge 'stack-merge refused' \
    repos/o/moved/pulls/7/merge repos/o/noclone/pulls/7/merge enqueue-stack)"
printf '%s\n' 'ok — only checked heads with a local clone were merged through the stack'
