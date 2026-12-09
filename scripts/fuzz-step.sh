#!/usr/bin/env bash
# The shell of the fuzzing steps of nightly-fuzz.yml and of ci.yml's fuzz-smoke, which runs
# the step's script, $1.
#
# The runs' logs are public, and an input that fails a fuzz target may be a vulnerability
# (SECURITY.md). So what the script prints goes to fuzz/artifacts/$TARGET.log, beside the
# inputs libFuzzer keeps, and this prints one line: that the target passed, or how it failed.
# How it failed is also the step's output `kind`, for nightly-fuzz.yml's report job.
set -euo pipefail

# The target's directory is there, and in the bundle, whether libFuzzer keeps an input or not.
mkdir -p "fuzz/artifacts/$TARGET"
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
echo "kind=$kind" >> "$GITHUB_OUTPUT"
exit "$status"
