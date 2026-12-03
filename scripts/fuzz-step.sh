#!/usr/bin/env bash
# The shell of the fuzzing steps of nightly-fuzz.yml and of ci.yml's fuzz-smoke, which runs
# the step's script, $1.
#
# The runs' logs are public, and an input that fails a fuzz target may be a vulnerability
# (SECURITY.md). So what the script prints goes to fuzz/artifacts/$TARGET.log, beside the
# inputs libFuzzer keeps, and this prints one line: that the target passed, or how it failed.
# nightly-fuzz.yml's report job gets how it failed as the step's output named after the target.
set -euo pipefail

mkdir -p fuzz/artifacts
status=0
bash --noprofile --norc -eo pipefail "$1" > "fuzz/artifacts/$TARGET.log" 2>&1 || status=$?
if (( status == 0 )); then
  echo "$TARGET passed"
  exit 0
fi

# libFuzzer names the failing input after the kind of failure. It also keeps slow inputs
# (slow-unit-*), which are no failure.
kind="no input"
for input in "fuzz/artifacts/$TARGET"/*; do
  case ${input##*/} in
    crash-*) kind=crash ;;
    leak-*) kind=leak ;;
    timeout-*) kind=timeout ;;
    oom-*) kind="out of memory" ;;
  esac
done
echo "$TARGET failed: $kind"
echo "$TARGET=$kind" >> "$GITHUB_OUTPUT"
exit "$status"
