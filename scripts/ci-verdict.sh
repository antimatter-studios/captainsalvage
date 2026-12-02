#!/usr/bin/env bash
# Whether ci.yml's CI job may pass.
#
#   CHANGES=RESULT CODE=true|false ci-verdict.sh JOB=RESULT...
#
# CHANGES is how the `changes` job ended, and CODE is what it said. Every job must have succeeded. A skipped
# job is accepted only when `changes` succeeded and said false: documentation alone was changed.
set -uo pipefail

bad=0
error() { echo "::error::$*"; bad=1; }

[ $# -gt 0 ] || error "no job was given to judge"
[ "${CHANGES:-}" = success ] || error "changes ended with ${CHANGES:-nothing}"
case "${CODE:-}" in
    true | false) ;;
    *) error "changes said '${CODE:-}', not true or false" ;;
esac
for pair in "$@"; do
    result="${pair#*=}"
    if [ "$result" = success ]; then continue; fi
    if [ "$result" = skipped ] && [ "${CHANGES:-}" = success ] && [ "${CODE:-}" = false ]; then continue; fi
    error "${pair%%=*} ended with ${result:-nothing}"
done
[ "$bad" = 0 ] || exit 1
if [ "$CODE" = false ]; then echo "only documentation changed"; else echo "all passed"; fi
