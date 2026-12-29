#!/bin/sh
# doctor.sh ROOT: is this run worth driving? Prints the duscope binary to drive on stdout, a
# report on stderr and in the run's evidence directory (doctor.txt); exits 1 at the first
# check that fails. It changes nothing but the build:
#   1. the checkout: `git rev-parse HEAD` and `git status --porcelain`, recorded (the binary's
#      --version is the crate's version alone, so the commit is recorded here, not read from it);
#   2. the build: `cargo build --locked -p duscope`, a no-op when it is fresh, with the cargo
#      that VERIFY_DUSCOPE_CARGO names (default `cargo`; a session that builds under a lock or
#      a wrapper names that command there);
#   3. the binary: in `cargo metadata`'s target_directory (never a hard-coded target/), under
#      debug/, its --version the workspace's version;
#   4. a debug build: it honours DUSCOPE_TEST_NOW, so it honours the Trash guard (env.sh debug);
#   5. the environment: under `env.sh run`, /usr/bin/env prints the run's variables, PATH and
#      the pass-through names that are set, and nothing else;
#   6. the run root: one env.sh root takes, owned by this user, mode 0700, and every directory
#      the variables name exists inside it; DUSCOPE_INDEX_DIR is the run's own.
set -eu

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/../../../.." && pwd -P)
[ $# -eq 1 ] || {
    echo "usage: doctor.sh ROOT" >&2
    exit 2
}
evidence=$("$here/env.sh" evidence "$1") || exit 2
root=$("$here/env.sh" root "$1") || exit 2
report=$evidence/doctor.txt
: >"$report"
say() {
    printf '%s\n' "$*" >>"$report"
    printf 'doctor: %s\n' "$*" >&2
}
fail() {
    say "FAIL: $*"
    exit 1
}
cargo=${VERIFY_DUSCOPE_CARGO:-cargo}

say "run root: $root"
say "at: $(date -u +%Y-%m-%dT%H:%M:%SZ) on $(uname -sm)"

# 1. The checkout.
if head=$(git -C "$repo" rev-parse HEAD 2>/dev/null); then
    say "HEAD: $head"
    dirty=$(git -C "$repo" status --porcelain)
    if [ -z "$dirty" ]; then
        say "git status: clean"
    else
        say "git status --porcelain:"
        printf '%s\n' "$dirty" | sed 's/^/    /' >>"$report"
        printf '%s\n' "$dirty" | sed 's/^/doctor:     /' >&2
    fi
else
    say "HEAD: $repo is not a git checkout"
fi

# 2. The build.
# shellcheck disable=SC2086 # VERIFY_DUSCOPE_CARGO may be a command with its arguments
if ! (cd "$repo" && $cargo build --locked -p duscope) >"$evidence/doctor.build.txt" 2>&1; then
    tail -20 "$evidence/doctor.build.txt" >&2
    fail "cargo build --locked -p duscope failed: $evidence/doctor.build.txt"
fi
say "build: $(tail -1 "$evidence/doctor.build.txt")"

# 3. The binary.
# shellcheck disable=SC2086
meta=$(cd "$repo" && $cargo metadata --format-version 1 --no-deps --locked) || fail "cargo metadata failed"
target=$(printf '%s' "$meta" | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -n "$target" ] || fail "no target_directory in cargo metadata"
case $target/ in
    "$repo"/*) say "target directory: $target" ;;
    *) say "target directory: $target, outside the tree: no other tree may build into it" ;;
esac
bin=$target/debug/duscope
[ -x "$bin" ] || fail "no binary at $bin"
want=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$repo/Cargo.toml" | head -1)
have=$("$bin" --version)
[ "$have" = "duscope $want" ] || fail "$bin --version says '$have', the workspace is $want"
say "binary: $bin ($have)"

# 4. A debug build.
"$here/env.sh" debug "$root" "$bin" >/dev/null 2>&1 ||
    fail "$bin ignores DUSCOPE_TEST_NOW: not a debug build, so the Trash guard would be off"
say "debug build: yes (a scan is dated DUSCOPE_TEST_NOW)"

# 5. The environment.
expected=$( ("$here/env.sh" vars "$root" | sed 's/=.*//'
    echo PATH
    for name in LLVM_PROFILE_FILE RUST_BACKTRACE RUST_LIB_BACKTRACE; do
        eval "isset=\${$name+x}"
        [ -z "$isset" ] || echo "$name"
    done) | LC_ALL=C sort)
seen=$("$here/env.sh" run "$root" /usr/bin/env | sed 's/=.*//' | LC_ALL=C sort)
if [ "$seen" != "$expected" ]; then
    say "environment: expected names:"
    printf '%s\n' "$expected" | sed 's/^/    /' >>"$report"
    say "environment: names seen by a command:"
    printf '%s\n' "$seen" | sed 's/^/    /' >>"$report"
    fail "the command's environment is not the run's (see $report)"
fi
say "environment: $(printf '%s' "$seen" | tr '\n' ' ')"

# 6. The run root and its directories.
# ls -ld, not stat: stat's options differ between BSD and GNU.
# shellcheck disable=SC2012
owner=$(ls -ld "$root" | awk '{print $1, $3}')
[ "$owner" = "drwx------ $(id -un)" ] || fail "the run root is '$owner', not drwx------ $(id -un)"
"$here/env.sh" vars "$root" | while IFS= read -r line; do
    name=${line%%=*} value=${line#*=}
    case $value in
        /*)
            case $value in "$root"/*) ;; *) fail "$name=$value lies outside the run root" ;; esac
            [ -d "$value" ] || fail "$name=$value is not a directory"
            ;;
    esac
done || exit 1
for d in index xdg/runtime; do
    # shellcheck disable=SC2012
    mode=$(ls -ld "$root/$d" | awk '{print $1}')
    [ "$mode" = drwx------ ] || fail "$root/$d is $mode, not drwx------"
done
say "directories: every one the variables name is inside the run root; index and runtime 0700"
say "index: $(find "$root/index" -type f | sed "s|^$root/index/||" | LC_ALL=C sort | tr '\n' ' ')"
say "ok"
printf '%s\n' "$bin"
