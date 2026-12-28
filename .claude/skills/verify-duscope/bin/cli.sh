#!/bin/sh
# cli.sh ROOT NAME -- BIN ARG...: run one duscope command line as a person or a script does,
# in the run's cleared environment (env.sh run), with stdin from /dev/null, and keep its proof
# in the run's evidence directory:
#   NAME.cmd.txt      the command line, the working directory and the exit status
#   NAME.stdout       what it wrote on stdout (the envelope, with --json)
#   NAME.stderr.txt   what it wrote on stderr (the lines for people, warnings, hints)
# Exits with the command's own status (clean's dry run answers 1, confirmation_required).
#
# A clean that can act (--yes or --permanent) runs only when the binary is a debug build
# (env.sh debug: only a debug build honours DUSCOPE_TEST_TRASH, the Trash guard) and every
# argument is one of: clean, --yes, --permanent, --json, --plain, --no-input, --skip-refused,
# -q, -v, --scan ID, --expect-bytes N, or an absolute path inside the run's tree
# (ROOT/work/tree). Anything else is refused before the command runs.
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
root=$(cd "$root" && pwd -P)
tree=$root/work/tree
bin=$1

# Does the command line clean, with --yes or --permanent?
cleans=no acts=no
for arg in "$@"; do
    case $arg in
        clean) cleans=yes ;;
        --yes | --permanent) acts=yes ;;
    esac
done
if [ "$cleans" = yes ] && [ "$acts" = yes ]; then
    "$here/env.sh" debug "$root" "$bin" >/dev/null || die "refused: clean --yes or --permanent needs a debug build"
    shift
    expect_value=no
    for arg in "$@"; do
        if [ "$expect_value" = yes ]; then
            expect_value=no
            continue
        fi
        case $arg in
            clean | --yes | --permanent | --json | --plain | --no-input | --skip-refused | -q | -v) ;;
            --scan | --expect-bytes) expect_value=yes ;;
            /*)
                dir=$(cd "$(dirname "$arg")" 2>/dev/null && pwd -P) ||
                    die "refused: $arg: its directory does not exist"
                resolved=$dir/$(basename "$arg")
                case $resolved in
                    "$tree"/*) ;;
                    *) die "refused: $arg is not inside the run's tree ($tree)" ;;
                esac
                ;;
            *) die "refused: clean --yes takes only the run tree's absolute paths and the flags listed in cli.sh; not '$arg'" ;;
        esac
    done
    set -- "$bin" "$@"
fi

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
