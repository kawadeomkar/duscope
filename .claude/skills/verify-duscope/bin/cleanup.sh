#!/bin/sh
# cleanup.sh ROOT: remove what a run made, by its run root, and keep its evidence.
#   1. Each process the drivers started and recorded in ROOT/pids/ that still runs, and whose
#      command line names the run root (so a reused pid is never hit), gets SIGTERM, then
#      SIGKILL. Nothing is stopped by its name.
#   2. The run root goes by rmtree.py: however deep, without following a link, never across a
#      mount.
#   3. It checks the root is gone and the evidence directory is still there, and prints a
#      `Cleaned: …; left: …` line.
# It removes nothing else: the build (cargo's target directory) stays for the next run.
set -eu

here=$(cd "$(dirname "$0")" && pwd -P)
[ $# -eq 1 ] || {
    echo "usage: cleanup.sh ROOT" >&2
    exit 2
}
if [ ! -e "$1" ]; then
    echo "cleanup.sh: $1 is already gone" >&2
    exit 0
fi
evidence=$("$here/env.sh" evidence "$1") || exit 2
root=$(cd "$1" && pwd -P)

stopped=0
if [ -d "$root/pids" ]; then
    for f in "$root"/pids/*; do
        [ -f "$f" ] || continue
        pid=${f##*/}
        case $pid in *[!0-9]* | '') continue ;; esac
        cmdline=$(ps -p "$pid" -o command= 2>/dev/null || true)
        case $cmdline in
            *"$root"*)
                kill -TERM "$pid" 2>/dev/null || true
                n=0
                while kill -0 "$pid" 2>/dev/null && [ $n -lt 30 ]; do
                    sleep 0.1
                    n=$((n + 1))
                done
                kill -KILL "$pid" 2>/dev/null || true
                stopped=$((stopped + 1))
                echo "cleanup.sh: stopped pid $pid ($(cat "$f"))" >&2
                ;;
        esac
    done
fi

py=/usr/bin/python3
[ -x "$py" ] || py=python3
"$py" -I "$here/rmtree.py" "$root" >&2
[ ! -e "$root" ] || {
    echo "cleanup.sh: $root is still there" >&2
    exit 1
}
[ -d "$evidence" ] || {
    echo "cleanup.sh: the evidence directory $evidence is gone" >&2
    exit 1
}
echo "Cleaned: run root $root ($stopped processes stopped); left: evidence $evidence ($(find "$evidence" -type f | wc -l | tr -d ' ') files)"
