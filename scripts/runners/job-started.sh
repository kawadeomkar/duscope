#!/usr/bin/env bash
# The job-started hook of the self-hosted bench runners (docs/runners.md, "The job-started hook").
#
# A runner whose ACTIONS_RUNNER_HOOK_JOB_STARTED names this file runs it before each job it is
# given, with the job's GITHUB_* variables, and runs the job only if it exits 0. It accepts main's
# copy of nightly-bench.yml, started by its schedule or by a dispatch of main, and refuses every
# other job: a pull request's, a push's, another workflow's, and nightly-bench.yml from any other
# branch or tag. The workflow's own conditions say the same, but a branch's copy of a workflow is
# the branch's to edit; this file is the machine's, installed outside the checkout and the runner's
# directory. A variable the runner did not set refuses the job. It reads nothing but the variables
# and prints one line.
set -euo pipefail

readonly workflow=.github/workflows/nightly-bench.yml
readonly main=refs/heads/main

# A value as it is printed: one line of plain characters.
shown() {
  printf '%s' "$1" | LC_ALL=C tr -c 'A-Za-z0-9._/@+-' '?'
}

refuse() {
  echo "duscope job-started hook: refused: $1; the bench runners take main's nightly only (docs/runners.md)" >&2
  exit 1
}

for name in GITHUB_REPOSITORY GITHUB_EVENT_NAME GITHUB_REF GITHUB_WORKFLOW_REF; do
  [[ -n ${!name-} ]] || refuse "$name is not set"
done

case $GITHUB_EVENT_NAME in
  schedule | workflow_dispatch) ;;
  *) refuse "the event is $(shown "$GITHUB_EVENT_NAME"), not schedule or workflow_dispatch" ;;
esac
[[ $GITHUB_REF == "$main" ]] || refuse "the ref is $(shown "$GITHUB_REF"), not $main"
[[ $GITHUB_WORKFLOW_REF == "$GITHUB_REPOSITORY/$workflow@$main" ]] ||
  refuse "the workflow is $(shown "$GITHUB_WORKFLOW_REF"), not $workflow@$main"

echo "duscope job-started hook: accepted: $workflow@$main, $GITHUB_EVENT_NAME"
