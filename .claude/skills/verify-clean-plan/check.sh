#!/usr/bin/env bash
# Model-checks duscope's clean (Clean.tla beside this script) with TLC.
#
#   check.sh                      the safety configs (stops at the first failure)
#   check.sh wide permanent-wide  the configs named (the wide ones take minutes each)
#   check.sh --limits             each config in limits/ must fail as its header says: the
#                                 windows docs/limits.md and SECURITY.md state, shown by TLC,
#                                 each with its trace
#   check.sh --mutants            each mutant in mutants/ must still fail as its header says
#                                 (header lines: "# config:", "# expect:" regex, optional "# tlc:" flags)
#   check.sh --write-translation  translate the PlusCal and write it back into Clean.tla
#
# Needs a JDK (11 or later) and tla2tools.jar 1.7.4, at $DUSCOPE_TLA_JAR or in
# ${XDG_CACHE_HOME:-~/.cache}/duscope-formal/. TLC runs with 4 workers; DUSCOPE_TLC_WORKERS
# (a number, or auto for one per core) changes that. Writes only to a temporary directory,
# removed at the end, and keeps one file: a failing safety config's TLC output,
# $TMPDIR/duscope-tlc-<config>.out (and Clean.tla under --write-translation).
# Exit 0: every check passed.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
ver=1.7.4
# sha256 of https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
want_sha=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
jar=${DUSCOPE_TLA_JAR:-${XDG_CACHE_HOME:-$HOME/.cache}/duscope-formal/tla2tools-$ver.jar}
configs_all="fast unlisted mounts mounts-renamed permanent permanent-old permanent-name permanent-file fallback file macos macos-dir macos-permanent"

if [ ! -f "$jar" ]; then
    echo "check.sh: TLC is not installed. Fetch it once, then run this again:" >&2
    echo "  mkdir -p '$(dirname "$jar")' && gh release download v$ver -R tlaplus/tlaplus \\" >&2
    echo "    -p tla2tools.jar -O '$jar'" >&2
    echo "or, without gh:" >&2
    echo "  mkdir -p '$(dirname "$jar")' && curl -fsSL -o '$jar' \\" >&2
    echo "    https://github.com/tlaplus/tlaplus/releases/download/v$ver/tla2tools.jar" >&2
    exit 2
fi
if command -v sha256sum >/dev/null; then got_sha=$(sha256sum "$jar" | cut -d' ' -f1)
else got_sha=$(shasum -a 256 "$jar" | cut -d' ' -f1); fi
if [ "$got_sha" != "$want_sha" ]; then
    echo "check.sh: $jar has sha256 $got_sha, not $want_sha; remove it and fetch it again" >&2
    exit 2
fi
command -v java >/dev/null || { echo "check.sh: no java on PATH (TLC needs a JDK 11 or later)" >&2; exit 2; }

tmp=${TMPDIR:-/tmp}
tmp=${tmp%/}
work=$(mktemp -d "$tmp/duscope-tlc.XXXXXX")
trap 'rm -rf "$work"' EXIT

# Copies Clean.tla from $1 (default: beside this script) and the configs
# (limits/ too) into directory $2, and translates the PlusCal there.
translate() {
    local src=$1 dir=$2
    mkdir -p "$dir"
    cp "$src" "$dir/Clean.tla"
    cp "$here"/*.cfg "$dir"/
    cp "$here"/limits/*.cfg "$dir"/
    if ! (cd "$dir" && java -cp "$jar" pcal.trans -nocfg Clean.tla) >"$dir/pcal.log" 2>&1; then
        echo "check.sh: the PlusCal in Clean.tla does not translate:" >&2
        cat "$dir/pcal.log" >&2
        return 1
    fi
}

# Runs TLC on config $2 in directory $1, with any further arguments passed to
# TLC; prints the outcome; returns 0 only when TLC exits 0 and says it found no
# error, and otherwise TLC's status, or 1 where that is 0.
run_tlc() {
    local dir=$1 cfg=$2 status=0
    shift 2
    local started=$SECONDS
    (cd "$dir" && java -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers "${DUSCOPE_TLC_WORKERS:-4}" \
        "$@" -config "$cfg.cfg" -metadir "$dir/states-$cfg" -cleanup Clean.tla) \
        >"$dir/$cfg.out" 2>&1 || status=$?
    local states
    states=$(grep -Eo '[0-9,]+ distinct states found' "$dir/$cfg.out" | tail -1 || true)
    if [ "$status" -eq 0 ] && grep -q 'No error has been found' "$dir/$cfg.out"; then
        echo "PASS  $cfg  (${states:-? distinct states}, $((SECONDS - started)) s)"
        return 0
    fi
    echo "FAIL  $cfg  (TLC exit $status, $((SECONDS - started)) s)"
    [ "$status" -ne 0 ] || status=1
    return "$status"
}

if [ "${1:-}" = "--write-translation" ]; then
    translate "$here/Clean.tla" "$work/model"
    cp "$work/model/Clean.tla" "$here/Clean.tla"
    echo "wrote the translation into $here/Clean.tla"
    exit 0
fi

if [ "${1:-}" = "--mutants" ]; then
    survived=0
    for patch in "$here"/mutants/*.patch; do
        name=$(basename "$patch" .patch)
        expect=$(sed -n 's/^# expect: //p' "$patch")
        cfg=$(sed -n 's/^# config: //p' "$patch")
        read -r -a flags <<<"$(sed -n 's/^# tlc: //p' "$patch")"
        dir="$work/$name"
        cp "$here/Clean.tla" "$work/$name.tla"
        if ! patch -s "$work/$name.tla" <"$patch"; then
            echo "STALE     $name: the patch no longer applies to Clean.tla; remake it" >&2
            survived=1
            continue
        fi
        translate "$work/$name.tla" "$dir" || { survived=1; continue; }
        if run_tlc "$dir" "$cfg" ${flags[@]+"${flags[@]}"} >/dev/null; then
            echo "SURVIVED  $name: $cfg passed, but it should fail with: $expect"
            survived=1
        elif grep -Eq "$expect" "$dir/$cfg.out"; then
            echo "killed    $name: $(grep -E "$expect" "$dir/$cfg.out" | head -1)"
        else
            echo "WRONG     $name: failed, but not with: $expect" >&2
            grep -E '^Error' "$dir/$cfg.out" | head -3 >&2 || true
            survived=1
        fi
    done
    exit "$survived"
fi

if [ "${1:-}" = "--limits" ]; then
    missing=0
    translate "$here/Clean.tla" "$work/model"
    for cfg_file in "$here"/limits/*.cfg; do
        cfg=$(basename "$cfg_file" .cfg)
        expect=$(sed -n 's/^\\\* expect: //p' "$cfg_file")
        if run_tlc "$work/model" "$cfg" >/dev/null; then
            echo "MISSING   $cfg: passed, but the stated window should show: $expect"
            missing=1
        elif grep -Eq "$expect" "$work/model/$cfg.out"; then
            echo "shown     $cfg: $(grep -E "$expect" "$work/model/$cfg.out" | head -1)"
            awk -f "$here/trace.awk" "$work/model/$cfg.out" | grep -v '^Error:' | sed 's/^./    &/' || true
        else
            echo "WRONG     $cfg: failed, but not with: $expect" >&2
            grep -E '^Error' "$work/model/$cfg.out" | head -3 >&2 || true
            missing=1
        fi
    done
    exit "$missing"
fi

read -r -a cfgs <<<"${*:-$configs_all}"
translate "$here/Clean.tla" "$work/model"
if ! cmp -s "$work/model/Clean.tla" "$here/Clean.tla"; then
    echo "note: the translation in Clean.tla is stale; check.sh --write-translation updates it" >&2
fi
for cfg in "${cfgs[@]}"; do
    [ -f "$here/$cfg.cfg" ] || { echo "check.sh: no config $cfg.cfg" >&2; exit 2; }
done
# Stops at the first failing config: its trace is what to read next.
set -- "${cfgs[@]}"
while [ $# -gt 0 ]; do
    cfg=$1
    shift
    run_tlc "$work/model" "$cfg" && continue
    saved="$tmp/duscope-tlc-$cfg.out"
    cp "$work/model/$cfg.out" "$saved"
    if grep -q '^State 1:' "$saved"; then
        # The violated property, then the trace in one line per step.
        awk -f "$here/trace.awk" "$saved"
    elif grep -q '^Error:' "$saved"; then
        # No trace: an error in the model itself, shown as TLC wrote it.
        sed -n '/^Error:/,$p' "$saved" | grep -v '^Finished in\|^Starting\|^Progress' | head -40 || true
    else
        tail -30 "$saved"
    fi
    echo "the whole TLC output, every variable at every step, for /statechart: $saved"
    [ $# -eq 0 ] || echo "not run: $* (this failure comes first; name a config to run it alone)"
    exit 1
done
exit 0
