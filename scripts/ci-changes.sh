#!/usr/bin/env bash
# Whether a pull request changes anything but documentation, for ci.yml's `changes` job.
#
#   ci-changes.sh EVENT    prints code=true or code=false
#
# It prints false only when EVENT is pull_request, the checkout is the merge commit GitHub makes for one,
# and every path that differs from the base is documentation: any *.md, anything in media/, or the LICENSE
# at the root. If it cannot tell, it says true, so everything runs.
set -uo pipefail

code() { echo "code=$1"; echo "ci-changes: $2" >&2; exit 0; }

[ "${1:-}" = pull_request ] || code true "${1:-no event} is not a pull request"
git rev-parse -q --verify 'HEAD^2' >/dev/null 2>&1 || code true "the checkout is not a pull request's merge commit"
list="$(mktemp)" || code true "no temporary file"
trap 'rm -f -- "$list"' EXIT
# Without renames: code moved to a name that looks like documentation is still code removed.
git diff --no-renames --name-only -z 'HEAD^1' HEAD >"$list" || code true "git could not list the changes"
[ -s "$list" ] || code true "nothing is listed as changed"
while IFS= read -r -d '' path; do
    case "$path" in
        *.md | media/* | LICENSE) ;;
        *) code true "$path is not documentation" ;;
    esac
done <"$list"
code false "only documentation changed"
