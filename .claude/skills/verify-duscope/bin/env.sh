#!/bin/sh
# env.sh: the environment duscope's tests give every command (duscope-testkit's
# TestEnv), for a run of the verify-duscope skill.
#
#   env.sh new [EVIDENCE_DIR]   make a fresh run root in $TMPDIR: the test environment's
#                               directories and a small tree to scan (work/tree); print
#                               the root. Evidence goes to EVIDENCE_DIR, by default
#                               ROOT.evidence beside the root, which cleanup.sh keeps.
#   env.sh vars ROOT            print the run's variables, NAME=VALUE, one a line
#   env.sh run ROOT CMD [ARG...]
#                               run CMD in ROOT/work under exactly those variables,
#                               PATH and the pass-through names that are set (as
#                               TestEnv::apply does, with env_clear): nothing else of
#                               the caller's environment reaches CMD
#   env.sh evidence ROOT        print the run's evidence directory
#   env.sh root ROOT            print ROOT resolved when it is a run root: a directory
#                               verify-duscope.XXXXXX in env.sh's temporary directory (the one
#                               `new` uses under the same TMPDIR) whose marker file names it;
#                               else say why and exit 2. Every subcommand takes ROOT this way
#   env.sh debug ROOT BIN       exit 0 when BIN is a debug build, which honours the test
#                               variables (DUSCOPE_TEST_NOW, and DUSCOPE_TEST_TRASH, the
#                               Trash guard); else say so and exit 1. It scans the run's
#                               tree without saving: a debug build dates the scan at
#                               DUSCOPE_TEST_NOW, a release build at the real clock
#
# The variables and their layout are TestEnv::vars()'s; duscope/tests/verify_skill.rs
# holds them to it. DUSCOPE_TEST_NOW is read from the fixture manifest, as testkit reads
# it. POSIX sh: the test runs it on every CI runner.
set -eu

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/../../../.." && pwd -P)
manifest=$repo/tests/fixtures/mktree/manifest.toml
marker=.verify-duscope-run

die() {
    printf 'env.sh: %s\n' "$*" >&2
    exit 2
}

# The manifest's instant, RFC 3339 UTC: testkit's DUSCOPE_TEST_NOW.
instant() {
    [ -f "$manifest" ] || die "no fixture manifest at $manifest"
    now=$(sed -n 's/^instant = "\(.*\)"[[:space:]]*$/\1/p' "$manifest")
    case $now in
        [0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]T[0-2][0-9]:[0-5][0-9]:[0-6][0-9]Z) ;;
        *) die "the manifest's instant is not YYYY-MM-DDTHH:MM:SSZ: '$now'" ;;
    esac
    printf '%s\n' "$now"
}

# Whether directory $1 serves as a base: it resolves, and no .git lies at or above it
# (explain reports the nearest repository above a path; testkit's rule). Prints it resolved.
serves() {
    d=$(cd "$1" 2>/dev/null && pwd -P) || return 1
    at=$d
    while :; do
        [ ! -e "$at/.git" ] || return 1
        [ "$at" != / ] || break
        at=$(dirname "$at")
    done
    printf '%s\n' "$d"
}

# The directory run roots are made in, resolved: $TMPDIR, else the system's temporary
# directory (the account's on macOS). Says on stderr when it is not $TMPDIR.
base() {
    if [ -n "${TMPDIR:-}" ] && serves "$TMPDIR"; then
        return 0
    fi
    if [ "$(uname -s)" = Darwin ]; then
        system=$(getconf DARWIN_USER_TEMP_DIR)
    else
        system=/tmp
    fi
    if serves "$system"; then
        printf 'env.sh: TMPDIR (%s) lies in a git repository or is missing: using %s\n' \
            "${TMPDIR:-unset}" "$system" >&2
        return 0
    fi
    die "no temporary directory outside a git repository: set TMPDIR to one"
}

# A run root, resolved; refuses anything else: a directory named verify-duscope.XXXXXX
# whose parent is base() and whose marker names it, resolved. With no base() at all, it
# refuses.
root_of() {
    [ $# -ge 1 ] || die "no run root given"
    case $1 in /*) ;; *) die "the run root must be absolute: $1" ;; esac
    r=$(cd "$1" 2>/dev/null && pwd -P) || die "no run root at $1"
    case ${r##*/} in
        verify-duscope.??????*) ;;
        *) die "$r is not a run root: its name is not verify-duscope.XXXXXX" ;;
    esac
    [ -f "$r/$marker" ] || die "$r is not a run root (no $marker)"
    named=$(sed -n 's/^root=//p' "$r/$marker")
    [ "$named" = "$r" ] || die "$r is not a run root: its $marker names '$named'"
    b=$(base 2>/dev/null) && [ -n "$b" ] ||
        die "$r cannot be held to env.sh's temporary directory: there is none (TMPDIR and the system's are missing or in a git repository)"
    [ "${r%/*}" = "$b" ] ||
        die "$r is not a run root: it lies outside env.sh's temporary directory ($b; TMPDIR as env.sh new saw it)"
    printf '%s\n' "$r"
}

# The variables, NAME=VALUE, in TestEnv::vars()'s order of names.
vars() {
    r=$1
    now=$(instant)
    printf '%s\n' \
        "COLUMNS=80" \
        "DUSCOPE_INDEX_DIR=$r/index" \
        "DUSCOPE_TEST_NOW=$now" \
        "DUSCOPE_TEST_TRASH=guard" \
        "HOME=$r/home" \
        "LC_ALL=C.UTF-8" \
        "LINES=24" \
        "TMPDIR=$r/tmp" \
        "TZ=UTC" \
        "XDG_CACHE_HOME=$r/xdg/cache" \
        "XDG_CONFIG_DIRS=$r/xdg/config-dirs" \
        "XDG_CONFIG_HOME=$r/xdg/config" \
        "XDG_DATA_DIRS=$r/xdg/data-dirs" \
        "XDG_DATA_HOME=$r/xdg/data" \
        "XDG_RUNTIME_DIR=$r/xdg/runtime" \
        "XDG_STATE_HOME=$r/xdg/state"
}

# A file of $2 KiB at $1.
file() {
    mkdir -p "$(dirname "$1")"
    dd if=/dev/zero of="$1" bs=1024 count="$2" 2>/dev/null
}

# The tree a run scans: a few kinds of file, a cache with its project, a hard link.
tree() {
    t=$1
    file "$t/data/big.bin" 256
    file "$t/data/clip.mp4" 128
    file "$t/src/main.rs" 64
    file "$t/notes.txt" 32
    file "$t/archive.tar.gz" 48
    file "$t/app/node_modules/left-pad/index.js" 16
    printf '{"name": "app", "dependencies": {"left-pad": "1.3.0"}}\n' >"$t/app/package.json"
    mkdir -p "$t/twice"
    ln "$t/data/big.bin" "$t/twice/big.again"
}

cmd=${1:-}
[ $# -eq 0 ] || shift
case $cmd in
new)
    [ $# -le 1 ] || die "usage: env.sh new [EVIDENCE_DIR]"
    b=$(base)
    root=$(mktemp -d "$b/verify-duscope.XXXXXX")
    root=$(cd "$root" && pwd -P)
    for d in home xdg/cache xdg/config xdg/data xdg/state xdg/runtime xdg/config-dirs \
        xdg/data-dirs index tmp work; do
        mkdir -p "$root/$d"
    done
    chmod 700 "$root/xdg/runtime" "$root/index"
    evidence=${1:-$root.evidence}
    mkdir -p "$evidence"
    evidence=$(cd "$evidence" && pwd -P)
    case $evidence/ in
        "$root"/*) die "the evidence directory must lie outside the run root" ;;
    esac
    instant >/dev/null
    printf 'root=%s\nevidence=%s\n' "$root" "$evidence" >"$root/$marker"
    tree "$root/work/tree"
    printf '%s\n' "$root"
    ;;
vars)
    [ $# -eq 1 ] || die "usage: env.sh vars ROOT"
    vars "$(root_of "$1")"
    ;;
root)
    [ $# -eq 1 ] || die "usage: env.sh root ROOT"
    root_of "$1"
    ;;
evidence)
    [ $# -eq 1 ] || die "usage: env.sh evidence ROOT"
    r=$(root_of "$1")
    sed -n 's/^evidence=//p' "$r/$marker"
    ;;
debug)
    [ $# -eq 2 ] || die "usage: env.sh debug ROOT BIN"
    r=$(root_of "$1")
    now=$(instant)
    out=$("$here/env.sh" run "$r" "$2" scan "$r/work/tree" --json 2>/dev/null) || true
    case $out in
        *"\"started_at\":\"$now\""*) printf 'env.sh: %s is a debug build: it dates a scan at DUSCOPE_TEST_NOW (%s)\n' "$2" "$now" ;;
        *)
            printf 'env.sh: %s is not a debug build (or did not scan): it ignores DUSCOPE_TEST_NOW (%s), and so the Trash guard\n' "$2" "$now" >&2
            exit 1
            ;;
    esac
    ;;
run)
    [ $# -ge 2 ] || die "usage: env.sh run ROOT CMD [ARG...]"
    r=$(root_of "$1")
    shift
    # Prepended in reverse: the pass-through names, then the run's variables, then PATH.
    for name in RUST_LIB_BACKTRACE RUST_BACKTRACE LLVM_PROFILE_FILE; do
        eval "isset=\${$name+x}"
        if [ -n "$isset" ]; then
            value=
            eval "value=\$$name"
            set -- "$name=$value" "$@"
        fi
    done
    tmp=$(vars "$r")
    # The values hold no newline: each line is one NAME=VALUE.
    n=$(printf '%s\n' "$tmp" | wc -l)
    i=$n
    while [ "$i" -ge 1 ]; do
        line=$(printf '%s\n' "$tmp" | sed -n "${i}p")
        set -- "$line" "$@"
        i=$((i - 1))
    done
    cd "$r/work"
    exec env -i "PATH=${PATH:-/usr/bin:/bin}" "$@"
    ;;
*)
    die "usage: env.sh new [EVIDENCE_DIR] | vars ROOT | root ROOT | evidence ROOT | debug ROOT BIN | run ROOT CMD [ARG...]"
    ;;
esac
