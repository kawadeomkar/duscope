#!/bin/sh
# cli.sh ROOT NAME -- BIN ARG...: run one duscope command line as a person or a script does,
# in the run's cleared environment (env.sh run), with stdin from /dev/null, and keep its proof
# in the run's evidence directory:
#   NAME.cmd.txt      the command line, the working directory and the exit status
#   NAME.stdout       what it wrote on stdout (the envelope, with --json)
#   NAME.stderr.txt   what it wrote on stderr (the lines for people, warnings, hints)
# Exits with the command's own status (clean's dry run answers 1, confirmation_required).
#
# The command line passes gate.py first, as every driver's does: it starts with the duscope
# binary (no `env NAME=VALUE` in front), every path argument lies inside the run root, and a
# clean that can act (--yes or --permanent) names only items strictly inside the run's tree
# (ROOT/work/tree) and runs only with a debug build (env.sh debug: only a debug build honours
# DUSCOPE_TEST_TRASH, the Trash guard). A refused command line never runs, and leaves no evidence.
set -eu

here=$(cd "$(dirname "$0")" && pwd -P)
die() {
    printf 'cli.sh: %s\n' "$*" >&2
    exit 2
}

[ $# -ge 4 ] && [ "$3" = -- ] || die "usage: cli.sh ROOT NAME -- BIN ARG..."
root=$1 name=$2
shift 3
case $name in
    *[!A-Za-z0-9._-]* | '') die "NAME: letters, digits, dot, dash, underscore" ;;
esac
evidence=$("$here/env.sh" evidence "$root") || exit 2
root=$("$here/env.sh" root "$root") || exit 2
py=/usr/bin/python3
[ -x "$py" ] || py=python3
"$py" -I "$here/gate.py" cli "$root" -- "$@" || exit 2

{
    printf 'command:'
    for arg in "$@"; do printf " '%s'" "$arg"; done
    printf '\ncwd: %s/work\n' "$root"
} >"$evidence/$name.cmd.txt"
status=0
"$here/env.sh" run "$root" "$@" </dev/null >"$evidence/$name.stdout" 2>"$evidence/$name.stderr.txt" || status=$?
printf 'exit: %s\n' "$status" >>"$evidence/$name.cmd.txt"
printf 'cli.sh: %s: exit %s; stdout %s bytes; evidence %s/%s.*\n' "$name" "$status" \
    "$(wc -c <"$evidence/$name.stdout" | tr -d ' ')" "$evidence" "$name"
exit "$status"
